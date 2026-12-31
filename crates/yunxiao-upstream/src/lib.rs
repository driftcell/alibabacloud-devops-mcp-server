use std::{
    borrow::Cow,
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
use tokio::sync::{Mutex, watch};
use yunxiao_client::{ApiContext, PerUserRateLimiter, RequestGateConfig};

const PROTOCOL_VERSION: &str = "2025-06-18";
const CATALOG_TTL: Duration = Duration::from_secs(600);
const MAX_CATALOG_PAGES: usize = 20;
const MAX_RPC_RETRIES: usize = 2;
const MAX_RETRY_AFTER_DELAY: Duration = Duration::from_secs(2);
const CATALOG_RPC_TIMEOUT: Duration = Duration::from_secs(8);
const CATALOG_FETCH_TIMEOUT: Duration = Duration::from_secs(20);

type CatalogFetchResult = Result<Arc<Catalog>, Arc<UpstreamError>>;

#[derive(Clone)]
pub struct UpstreamService {
    http: Client,
    catalogs: Arc<RwLock<HashMap<String, Arc<Catalog>>>>,
    inflight: Arc<Mutex<HashMap<String, watch::Receiver<Option<CatalogFetchResult>>>>>,
    gate: PerUserRateLimiter,
    endpoint_override: Option<String>,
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
            inflight: Arc::new(Mutex::new(HashMap::new())),
            gate: PerUserRateLimiter::new(gate_config),
            endpoint_override: None,
        })
    }

    pub async fn catalog(&self, context: &ApiContext) -> Result<Arc<Catalog>, Arc<UpstreamError>> {
        let key = self.cache_key(context);
        let existing = self.catalogs.read().await.get(&key).cloned();
        if let Some(catalog) = &existing
            && catalog.fetched_at.elapsed() < CATALOG_TTL
        {
            return Ok(catalog.clone());
        }
        if let Some(stale) = existing {
            self.spawn_fetch(context.clone(), key).await;
            return Ok(stale);
        }

        let rx = self.spawn_fetch(context.clone(), key.clone()).await;
        match wait_fetch(rx).await {
            Ok(catalog) => Ok(catalog),
            Err(error) => {
                if let Some(stale) = self.catalogs.read().await.get(&key).cloned() {
                    tracing::warn!(error = %error, "serving stale upstream catalog after fetch failure");
                    Ok(stale)
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn spawn_fetch(
        &self,
        context: ApiContext,
        key: String,
    ) -> watch::Receiver<Option<CatalogFetchResult>> {
        let mut inflight = self.inflight.lock().await;
        if let Some(rx) = inflight.get(&key) {
            return rx.clone();
        }

        let (tx, rx) = watch::channel(None);
        inflight.insert(key.clone(), rx.clone());
        drop(inflight);

        let service = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let result: CatalogFetchResult =
                match tokio::time::timeout(CATALOG_FETCH_TIMEOUT, service.fetch_catalog(&context))
                    .await
                {
                    Ok(Ok(catalog)) => {
                        let catalog = Arc::new(catalog);
                        service.catalogs.write().await.insert(key.clone(), Arc::clone(&catalog));
                        tracing::info!(
                            elapsed_ms = started.elapsed().as_millis(),
                            tools = catalog.tools.len(),
                            "upstream catalog refreshed"
                        );
                        Ok(catalog)
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            elapsed_ms = started.elapsed().as_millis(),
                            error = ?error,
                            "upstream catalog fetch failed"
                        );
                        Err(Arc::new(error))
                    }
                    Err(_) => {
                        tracing::warn!(
                            elapsed_ms = started.elapsed().as_millis(),
                            timeout_secs = CATALOG_FETCH_TIMEOUT.as_secs(),
                            "upstream catalog fetch timed out"
                        );
                        Err(Arc::new(UpstreamError::CatalogTimeout))
                    }
                };
            // Remove before notifying so concurrent callers never attach to a finished slot.
            service.inflight.lock().await.remove(&key);
            let _ = tx.send(Some(result));
        });

        rx
    }

    pub async fn call_tool(
        &self,
        context: &ApiContext,
        name: &str,
        arguments: Value,
    ) -> Result<Value, Arc<UpstreamError>> {
        let catalog = self.catalog(context).await?;
        if !catalog.tools.iter().any(|tool| tool.name == name) {
            return Err(Arc::new(UpstreamError::UnknownTool(name.to_owned())));
        }
        let result = self
            .rpc(
                context,
                &catalog.connection,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await
            .map_err(Arc::new)?;
        unwrap_tool_result(result).map_err(Arc::new)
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
            .timeout(CATALOG_RPC_TIMEOUT)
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
            let mut builder = self.request(context, connection);
            if !is_tool_call {
                builder = builder.timeout(CATALOG_RPC_TIMEOUT);
            }
            let response = builder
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
                retryable: rpc_should_retry(is_tool_call, None, source.is_timeout()),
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

    #[cfg(test)]
    fn with_endpoint_override(mut self, url: String) -> Self {
        self.endpoint_override = Some(url);
        self
    }

    fn mcp_url<'a>(&'a self, context: &'a ApiContext) -> Cow<'a, str> {
        match &self.endpoint_override {
            Some(url) => Cow::Borrowed(url.as_str()),
            None => context.site().mcp_url(),
        }
    }

    fn cache_key(&self, context: &ApiContext) -> String {
        let digest = Sha256::digest(context.authorization().as_bytes());
        format!("{}:{}", self.mcp_url(context), hex(digest.to_vec()))
    }

    fn request(&self, context: &ApiContext, connection: &Connection) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(self.mcp_url(context).as_ref())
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
    #[error("upstream request failed: {0}")]
    Request(#[source] reqwest::Error),
    #[error("upstream catalog fetch timed out")]
    CatalogTimeout,
    #[error("upstream catalog fetch task dropped before completing")]
    CatalogAborted,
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

async fn wait_fetch(mut rx: watch::Receiver<Option<CatalogFetchResult>>) -> CatalogFetchResult {
    loop {
        let current = rx.borrow_and_update().clone();
        if let Some(result) = current {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err(Arc::new(UpstreamError::CatalogAborted));
        }
    }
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post,
    };
    use reqwest::header::HeaderValue;
    use serde_json::json;
    use yunxiao_client::ApiSite;

    use super::*;

    struct MockUpstream {
        init_calls: AtomicUsize,
        tools_calls: AtomicUsize,
        init_delay: Duration,
        tools_delay: Duration,
    }

    async fn start_mock(
        init_delay: Duration,
        tools_delay: Duration,
    ) -> (String, Arc<MockUpstream>) {
        let state = Arc::new(MockUpstream {
            init_calls: AtomicUsize::new(0),
            tools_calls: AtomicUsize::new(0),
            init_delay,
            tools_delay,
        });
        let app = Router::new().route("/mcp", post(mock_mcp)).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/mcp"), state)
    }

    async fn mock_mcp(
        State(state): State<Arc<MockUpstream>>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
        match method {
            "initialize" => {
                state.init_calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(state.init_delay).await;
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}}
                }))
                .into_response()
            }
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => {
                state.tools_calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(state.tools_delay).await;
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {"tools": [{
                        "name": "demo_tool",
                        "description": "demo",
                        "inputSchema": {"type": "object"}
                    }]}
                }))
                .into_response()
            }
            _ => StatusCode::BAD_REQUEST.into_response(),
        }
    }

    fn test_context() -> ApiContext {
        ApiContext::new(ApiSite::Central, HeaderValue::from_static("Bearer test-token-123"))
    }

    #[tokio::test]
    async fn concurrent_cold_callers_share_a_single_fetch() {
        let (url, mock) = start_mock(Duration::from_millis(80), Duration::from_millis(20)).await;
        let service = UpstreamService::new().unwrap().with_endpoint_override(url);
        let context = test_context();

        let mut set = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let service = service.clone();
            let context = context.clone();
            set.spawn(async move { service.catalog(&context).await });
        }
        while let Some(joined) = set.join_next().await {
            assert_eq!(joined.unwrap().expect("catalog").tools.len(), 1);
        }
        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.tools_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_caller_does_not_abort_detached_catalog_fetch() {
        let (url, mock) = start_mock(Duration::from_millis(20), Duration::from_millis(250)).await;
        let service = UpstreamService::new().unwrap().with_endpoint_override(url);
        let context = test_context();

        let cancelled =
            tokio::time::timeout(Duration::from_millis(50), service.catalog(&context)).await;
        assert!(cancelled.is_err(), "first caller should time out before fetch finishes");

        tokio::time::sleep(Duration::from_millis(500)).await;
        let started = Instant::now();
        let catalog = service.catalog(&context).await.expect("cached after background fetch");
        assert_eq!(catalog.tools.len(), 1);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stale_catalog_returns_immediately_and_refreshes_in_background() {
        let (url, mock) = start_mock(Duration::from_millis(20), Duration::from_millis(200)).await;
        let service = UpstreamService::new().unwrap().with_endpoint_override(url);
        let context = test_context();

        let first = service.catalog(&context).await.expect("initial catalog");
        assert_eq!(first.tools[0].name, "demo_tool");

        let stale = Arc::new(Catalog {
            version: "stale-version".into(),
            fetched_at: Instant::now() - CATALOG_TTL - Duration::from_secs(1),
            connection: first.connection.clone(),
            tools: first.tools.clone(),
        });
        service.catalogs.write().await.insert(service.cache_key(&context), stale.clone());

        let started = Instant::now();
        let cached = service.catalog(&context).await.expect("stale catalog");
        assert!(started.elapsed() < Duration::from_millis(80));
        assert!(Arc::ptr_eq(&cached, &stale));

        tokio::time::sleep(Duration::from_millis(400)).await;
        let refreshed = service.catalog(&context).await.expect("refreshed catalog");
        assert!(!Arc::ptr_eq(&refreshed, &stale));
        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failed_refresh_keeps_serving_stale_catalog() {
        let service = UpstreamService::new().unwrap();
        let broken = service.with_endpoint_override("http://127.0.0.1:1/mcp".into());
        let context = test_context();

        let stale = Arc::new(Catalog {
            version: "stale-version".into(),
            fetched_at: Instant::now() - CATALOG_TTL - Duration::from_secs(1),
            connection: Connection::default(),
            tools: Vec::new(),
        });
        broken.catalogs.write().await.insert(broken.cache_key(&context), stale.clone());

        let served = broken.catalog(&context).await.expect("stale fallback");
        assert!(Arc::ptr_eq(&served, &stale));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let served_again = broken.catalog(&context).await.expect("stale fallback again");
        assert!(Arc::ptr_eq(&served_again, &stale));
    }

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
