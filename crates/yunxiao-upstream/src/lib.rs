use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use asyncband::rwlock::RwLock;
use backon::{ExponentialBuilder, Retryable};
use reqwest::{Client, StatusCode, header::HeaderMap, redirect::Policy};
use rmcp::model::ToolAnnotations;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use yunxiao_client::{ApiContext, PerUserRateLimiter, RequestGateConfig};

const PROTOCOL_VERSION: &str = "2025-06-18";
const CATALOG_TTL: Duration = Duration::from_secs(600);
const MAX_CATALOG_PAGES: usize = 20;
const MAX_RPC_RETRIES: usize = 2;
const MAX_RETRY_AFTER_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct UpstreamService {
    http: Client,
    catalogs: Arc<RwLock<HashMap<String, Arc<Catalog>>>>,
    gate: PerUserRateLimiter,
}

impl UpstreamService {
    pub fn new() -> Result<Self, UpstreamError> {
        Self::with_gate_config(RequestGateConfig {
            max_concurrent: 8,
            requests_per_second: 15.0,
            burst: 10,
        })
    }

    pub fn with_gate_config(gate_config: RequestGateConfig) -> Result<Self, UpstreamError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .redirect(Policy::none())
            .user_agent(concat!("yunxiao-mcp-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(UpstreamError::Build)?;
        Ok(Self {
            http,
            catalogs: Arc::new(RwLock::new(HashMap::new())),
            gate: PerUserRateLimiter::new(gate_config),
        })
    }

    pub async fn catalog(&self, context: &ApiContext) -> Result<Arc<Catalog>, UpstreamError> {
        let key = cache_key(context);
        {
            let catalogs = self.catalogs.read().await;
            if let Some(catalog) = catalogs.get(&key)
                && catalog.fetched_at.elapsed() < CATALOG_TTL
            {
                return Ok(catalog.clone());
            }
        }

        let catalog = Arc::new(self.fetch_catalog(context).await?);
        self.catalogs.write().await.insert(key, catalog.clone());
        Ok(catalog)
    }

    pub async fn call_tool(
        &self,
        context: &ApiContext,
        name: &str,
        arguments: Value,
    ) -> Result<Value, UpstreamError> {
        let catalog = self.catalog(context).await?;
        if !catalog.tools.iter().any(|tool| tool.name == name) {
            return Err(UpstreamError::UnknownTool(name.to_owned()));
        }
        let result = self
            .rpc(
                context,
                &catalog.connection,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await?;
        unwrap_tool_result(result)
    }

    async fn fetch_catalog(&self, context: &ApiContext) -> Result<Catalog, UpstreamError> {
        let initialize = self
            .rpc(
                context,
                &Connection::default(),
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "yunxiao-mcp-server", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
            .await?;
        let protocol_version = initialize
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(PROTOCOL_VERSION)
            .to_owned();
        let connection = Connection {
            protocol_version,
            session_id: initialize.get("sessionId").and_then(Value::as_str).map(str::to_owned),
        };
        self.notify_initialized(context, &connection).await?;

        let mut tools = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_CATALOG_PAGES {
            let result = self
                .rpc(
                    context,
                    &connection,
                    "tools/list",
                    cursor.as_ref().map_or_else(|| json!({}), |cursor| json!({"cursor": cursor})),
                )
                .await?;
            let page_tools = result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or(UpstreamError::InvalidResponse("tools/list is missing tools"))?;
            tools.extend(
                page_tools.iter().map(ToolMeta::from_value).collect::<Result<Vec<_>, _>>()?,
            );
            cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        if cursor.is_some() {
            return Err(UpstreamError::InvalidResponse("tools/list exceeded page limit"));
        }
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        tools.dedup_by(|left, right| left.name == right.name);
        let version =
            Sha256::digest(serde_json::to_vec(&tools).map_err(UpstreamError::Serialize)?).to_vec();
        Ok(Catalog { version: hex(version), fetched_at: Instant::now(), connection, tools })
    }

    async fn notify_initialized(
        &self,
        context: &ApiContext,
        connection: &Connection,
    ) -> Result<(), UpstreamError> {
        let permit = self.gate.acquire(context).await;
        let response = self
            .request(context, connection)
            .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .send()
            .await
            .map_err(UpstreamError::Request)?;
        drop(permit);
        if !response.status().is_success() && response.status() != StatusCode::ACCEPTED {
            return Err(UpstreamError::Http(response.status()));
        }
        Ok(())
    }

    async fn rpc(
        &self,
        context: &ApiContext,
        connection: &Connection,
        method: &str,
        params: Value,
    ) -> Result<Value, UpstreamError> {
        let is_tool_call = method == "tools/call";
        let attempt = || async {
            // Permit is held only for one HTTP attempt and dropped on closure return,
            // before backon sleeps for the next retry.
            let permit = self.gate.acquire(context).await;
            let response = self
                .request(context, connection)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": method,
                    "params": params,
                }))
                .send()
                .await
                .map_err(|source| {
                    let transport_retryable = source.is_connect() || source.is_timeout();
                    RpcAttemptError {
                        retryable: rpc_should_retry(is_tool_call, None, transport_retryable),
                        retry_after: None,
                        error: UpstreamError::Request(source),
                    }
                })?;

            let status = response.status();
            if !status.is_success() {
                return Err(RpcAttemptError {
                    retryable: rpc_should_retry(is_tool_call, Some(status), false),
                    retry_after: retry_after_delay(response.headers()),
                    error: UpstreamError::Http(status),
                });
            }
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let body = response.text().await.map_err(|source| RpcAttemptError {
                retryable: rpc_should_retry(is_tool_call, None, false),
                retry_after: None,
                error: UpstreamError::Request(source),
            })?;
            drop(permit);
            Ok((content_type, body))
        };

        let (content_type, body) = attempt
            .retry(rpc_backoff())
            .when(|err: &RpcAttemptError| err.retryable)
            .adjust(|err: &RpcAttemptError, candidate| {
                candidate.map(|delay| err.retry_after.unwrap_or(delay))
            })
            .await
            .map_err(|err| err.error)?;
        let value = if content_type.contains("text/event-stream") {
            parse_sse(&body)?
        } else {
            serde_json::from_str(&body).map_err(UpstreamError::Decode)?
        };
        if let Some(error) = value.get("error") {
            return Err(UpstreamError::Rpc(error.to_string()));
        }
        value
            .get("result")
            .cloned()
            .ok_or(UpstreamError::InvalidResponse("JSON-RPC response is missing result"))
    }

    fn request(&self, context: &ApiContext, connection: &Connection) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(context.site().mcp_url().as_ref())
            .header("authorization", context.authorization().clone())
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        if !connection.protocol_version.is_empty() {
            request = request.header("mcp-protocol-version", &connection.protocol_version);
        }
        if let Some(session_id) = &connection.session_id {
            request = request.header("mcp-session-id", session_id);
        }
        request
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolMeta {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
}

impl ToolMeta {
    fn from_value(value: &Value) -> Result<Self, UpstreamError> {
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .ok_or(UpstreamError::InvalidResponse("tool is missing name"))?;
        let input_schema = value
            .get("inputSchema")
            .cloned()
            .ok_or(UpstreamError::InvalidResponse("tool is missing inputSchema"))?;
        Ok(Self {
            name: name.to_owned(),
            description: value
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            input_schema,
            annotations: value
                .get("annotations")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok()),
        })
    }
}

#[derive(Debug)]
pub struct Catalog {
    pub version: String,
    pub fetched_at: Instant,
    pub tools: Vec<ToolMeta>,
    pub connection: Connection,
}

#[derive(Clone, Debug, Default)]
pub struct Connection {
    protocol_version: String,
    session_id: Option<String>,
}

#[derive(Debug, Error)]
pub enum UpstreamError {
    #[error("failed to build upstream HTTP client")]
    Build(#[source] reqwest::Error),
    #[error("upstream request failed")]
    Request(#[source] reqwest::Error),
    #[error("upstream returned HTTP {0}")]
    Http(StatusCode),
    #[error("upstream returned an invalid response: {0}")]
    InvalidResponse(&'static str),
    #[error("upstream JSON decoding failed")]
    Decode(#[source] serde_json::Error),
    #[error("failed to serialize catalog")]
    Serialize(#[source] serde_json::Error),
    #[error("upstream JSON-RPC error: {0}")]
    Rpc(String),
    #[error("unknown upstream tool: {0}")]
    UnknownTool(String),
    #[error("upstream tool failed: {0}")]
    Tool(String),
}

fn cache_key(context: &ApiContext) -> String {
    let digest = Sha256::digest(context.authorization().as_bytes());
    format!("{}:{}", context.site().mcp_url(), hex(digest.to_vec()))
}

fn hex(bytes: Vec<u8>) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct RpcAttemptError {
    retryable: bool,
    retry_after: Option<Duration>,
    error: UpstreamError,
}

fn rpc_backoff() -> ExponentialBuilder {
    ExponentialBuilder::default()
        .with_min_delay(Duration::from_millis(100))
        .with_max_delay(Duration::from_secs(2))
        .with_max_times(MAX_RPC_RETRIES)
        .with_jitter()
}

fn rpc_should_retry(
    is_tool_call: bool,
    status: Option<StatusCode>,
    transport_retryable: bool,
) -> bool {
    if is_tool_call {
        // tools/call may invoke non-idempotent upstream tools; never re-send on timeout/5xx.
        return matches!(status, Some(s) if s == StatusCode::TOO_MANY_REQUESTS);
    }
    match status {
        Some(status) => status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error(),
        None => transport_retryable,
    }
}

fn retry_after_delay(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers.get("retry-after")?.to_str().ok()?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER_DELAY))
}

fn parse_sse(body: &str) -> Result<Value, UpstreamError> {
    let mut last = None;
    for line in body.lines().filter(|line| line.starts_with("data:")) {
        let data = line.trim_start_matches("data:").trim();
        if data == "[DONE]" {
            continue;
        }
        last = Some(serde_json::from_str(data).map_err(UpstreamError::Decode)?);
    }
    last.ok_or(UpstreamError::InvalidResponse("SSE response contains no data"))
}

fn unwrap_tool_result(result: Value) -> Result<Value, UpstreamError> {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(UpstreamError::Tool(tool_text(&result)));
    }
    if let Some(structured) = result.get("structuredContent") {
        return Ok(structured.clone());
    }
    if let Some(content) = result.get("content").and_then(Value::as_array)
        && content.len() == 1
        && let Some(text) = content[0].get("text").and_then(Value::as_str)
    {
        return Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned())));
    }
    Ok(result)
}

fn tool_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|content| {
            content
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "upstream tool returned isError".into())
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn unwraps_structured_and_json_text_results() {
        let structured = unwrap_tool_result(json!({"structuredContent": {"ok": true}})).unwrap();
        assert_eq!(structured, json!({"ok": true}));
        let text =
            unwrap_tool_result(json!({"content": [{"type": "text", "text": "[1,2]"}]})).unwrap();
        assert_eq!(text, json!([1, 2]));
    }

    #[test]
    fn parses_sse_json_rpc_messages() {
        let value = parse_sse(
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n",
        )
        .unwrap();
        assert_eq!(value["result"]["ok"], true);
    }

    #[test]
    fn retry_after_is_capped_and_tool_calls_only_retry_on_429() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("5"));
        assert_eq!(retry_after_delay(&headers), Some(Duration::from_secs(2)));

        assert!(rpc_should_retry(false, Some(StatusCode::BAD_GATEWAY), false));
        assert!(rpc_should_retry(false, None, true));
        assert!(!rpc_should_retry(false, Some(StatusCode::BAD_REQUEST), false));

        assert!(rpc_should_retry(true, Some(StatusCode::TOO_MANY_REQUESTS), false));
        assert!(!rpc_should_retry(true, Some(StatusCode::BAD_GATEWAY), false));
        assert!(!rpc_should_retry(true, None, true));
    }
}
