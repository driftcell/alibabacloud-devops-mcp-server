mod effort;
mod platform;
mod project;
mod rate_limit;
mod workitem;

use std::{borrow::Cow, fmt, time::Duration};

use http::{HeaderMap, HeaderValue, Method, StatusCode, header::AUTHORIZATION};
use reqwest::{Client, redirect::Policy};
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

pub use effort::EffortRecord;
pub use platform::{Organization, PlatformUser};
pub use project::{Project, ProjectCreator, ProjectPage, ProjectStatus, WorkItemCountScope};
pub use rate_limit::{PerUserRateLimiter, RequestGateConfig, RequestGateGuard};
pub use workitem::{
    CreatedWorkItemComment, ExternalRelationCategory, WorkItem, WorkItemAttachment,
    WorkItemComment, WorkItemCreator, WorkItemCustomField, WorkItemExternalRelation,
    WorkItemFieldConfig, WorkItemFieldOption, WorkItemFieldValue, WorkItemFile, WorkItemLabel,
    WorkItemNamedItem, WorkItemRelation, WorkItemRelationType, WorkItemStatus,
    WorkItemTestcaseRelation, WorkItemUser, WorkItemWorkflow, WorkItemWorkflowStatus,
};

const CENTRAL_BASE_URL: &str = "https://openapi-rdc.aliyuncs.com";
const ORGANIZATIONS_PATH: &str = "/oapi/v1/platform/organizations";
const MAX_ATTEMPTS: u8 = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApiSite {
    Central,
    Region { organization: String },
}

impl ApiSite {
    pub fn region(organization: impl Into<String>) -> Result<Self, ClientError> {
        let organization = organization.into();
        let valid = !organization.is_empty()
            && organization.len() <= 63
            && organization.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && organization.bytes().next().is_some_and(|byte| byte.is_ascii_alphanumeric())
            && organization.bytes().next_back().is_some_and(|byte| byte.is_ascii_alphanumeric());

        if !valid {
            return Err(ClientError::InvalidRegionOrganization);
        }

        Ok(Self::Region { organization })
    }

    pub fn base_url(&self) -> Cow<'_, str> {
        match self {
            Self::Central => Cow::Borrowed(CENTRAL_BASE_URL),
            Self::Region { organization } => {
                Cow::Owned(format!("https://{organization}.devops.aliyuncs.com"))
            }
        }
    }

    pub fn is_central(&self) -> bool {
        matches!(self, Self::Central)
    }

    pub fn mcp_url(&self) -> Cow<'_, str> {
        match self {
            Self::Central => Cow::Borrowed("https://openapi-rdc.aliyuncs.com/ai/mcp"),
            Self::Region { organization } => {
                Cow::Owned(format!("https://{organization}.devops.aliyuncs.com/ai/mcp"))
            }
        }
    }
}

#[derive(Clone)]
pub struct ApiContext {
    site: ApiSite,
    authorization: HeaderValue,
}

impl ApiContext {
    pub fn new(site: ApiSite, authorization: HeaderValue) -> Self {
        let mut authorization = authorization;
        authorization.set_sensitive(true);
        Self { site, authorization }
    }

    pub fn site(&self) -> &ApiSite {
        &self.site
    }

    pub fn authorization(&self) -> &HeaderValue {
        &self.authorization
    }
}

impl fmt::Debug for ApiContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApiContext")
            .field("site", &self.site)
            .field("authorization", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("invalid Region organization in request path")]
    InvalidRegionOrganization,
    #[error("organizationId is required for the central edition")]
    MissingOrganizationId,
    #[error("organizationId must be a 24-character hexadecimal string")]
    InvalidOrganizationId,
    #[error("work item or file id contains invalid characters")]
    InvalidWorkItemId,
    #[error("failed to build Yunxiao HTTP client")]
    Build(#[source] reqwest::Error),
    #[error("failed to serialize {path} request")]
    Encode {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path} request failed")]
    Request {
        path: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{path} returned HTTP {status}: {body}")]
    Upstream { path: String, status: StatusCode, body: String },
    #[error("failed to decode {path} response: {source}")]
    Decode {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid pagination response from {ORGANIZATIONS_PATH}: {0}")]
    Pagination(&'static str),
    #[error("{path} response is missing the {name} header")]
    MissingHeader { path: String, name: &'static str },
    #[error("{path} response contains an invalid {name} header")]
    InvalidHeader { path: String, name: &'static str },
    #[error("organization listing is only available in the central edition")]
    OrganizationsUnsupported,
    #[error("unexpected upstream response: {0}")]
    InvalidResponse(String),
}

#[derive(Clone)]
pub struct YunxiaoClient {
    http: Client,
    gate: PerUserRateLimiter,
}

impl YunxiaoClient {
    pub fn new() -> Result<Self, ClientError> {
        Self::with_gate_config(RequestGateConfig::from_env())
    }

    pub fn with_gate_config(gate_config: RequestGateConfig) -> Result<Self, ClientError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(Policy::none())
            .user_agent(concat!("yunxiao-mcp-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(ClientError::Build)?;
        Ok(Self { http, gate: PerUserRateLimiter::new(gate_config) })
    }

    async fn get<T>(&self, context: &ApiContext, path: &str) -> Result<(T, HeaderMap), ClientError>
    where
        T: DeserializeOwned,
    {
        self.send(context, Method::GET, path, None, RequestKind::ReadOnly).await
    }

    async fn post_read_only<T>(
        &self,
        context: &ApiContext,
        path: &str,
        body: &Value,
    ) -> Result<(T, HeaderMap), ClientError>
    where
        T: DeserializeOwned,
    {
        self.send(context, Method::POST, path, Some(body), RequestKind::ReadOnly).await
    }

    pub(crate) async fn put_raw(
        &self,
        context: &ApiContext,
        path: &str,
        body: &Value,
    ) -> Result<(), ClientError> {
        self.send_bytes(context, Method::PUT, path, Some(body), RequestKind::IdempotentWrite)
            .await
            .map(|_| ())
    }

    pub(crate) async fn post_value(
        &self,
        context: &ApiContext,
        path: &str,
        body: &Value,
    ) -> Result<Value, ClientError> {
        let (bytes, _) = self
            .send_bytes(context, Method::POST, path, Some(body), RequestKind::NonIdempotentWrite)
            .await?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|source| ClientError::Decode { path: path.to_owned(), source })
    }

    async fn send<T>(
        &self,
        context: &ApiContext,
        method: Method,
        path: &str,
        body: Option<&Value>,
        kind: RequestKind,
    ) -> Result<(T, HeaderMap), ClientError>
    where
        T: DeserializeOwned,
    {
        let (bytes, headers) = self.send_bytes(context, method, path, body, kind).await?;
        serde_json::from_slice::<T>(&bytes)
            .map(|data| (data, headers))
            .map_err(|source| ClientError::Decode { path: path.to_owned(), source })
    }

    async fn send_bytes(
        &self,
        context: &ApiContext,
        method: Method,
        path: &str,
        body: Option<&Value>,
        kind: RequestKind,
    ) -> Result<(Vec<u8>, HeaderMap), ClientError> {
        let url = format!("{}{path}", context.site.base_url());
        let mut attempt = 1_u8;

        loop {
            let permit = self.gate.acquire(context).await;
            let mut request = self
                .http
                .request(method.clone(), &url)
                .header(AUTHORIZATION, context.authorization.clone());
            if let Some(raw_token) = raw_bearer_token(&context.authorization) {
                request = request.header("x-yunxiao-token", raw_token);
            }
            if let Some(body) = body {
                request = request.json(body);
            }

            let response = match request.send().await {
                Ok(response) => response,
                Err(source) => {
                    drop(permit);
                    if kind != RequestKind::NonIdempotentWrite
                        && attempt < MAX_ATTEMPTS
                        && retryable_error(&source)
                    {
                        tokio::time::sleep(retry_delay(attempt, None)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(ClientError::Request { path: path.to_owned(), source });
                }
            };

            let status = response.status();
            let headers = response.headers().clone();
            let retry_status = match kind {
                RequestKind::ReadOnly | RequestKind::IdempotentWrite => retryable_status(status),
                RequestKind::NonIdempotentWrite => status == StatusCode::TOO_MANY_REQUESTS,
            };
            if attempt < MAX_ATTEMPTS && retry_status {
                drop(response);
                drop(permit);
                tokio::time::sleep(retry_delay(attempt, Some(&headers))).await;
                attempt += 1;
                continue;
            }

            if !status.is_success() {
                let body = response.text().await.unwrap_or_else(|error| {
                    format!("failed to read upstream error response: {error}")
                });
                return Err(ClientError::Upstream {
                    path: path.to_owned(),
                    status,
                    body: truncate(&body, 2_048),
                });
            }

            let bytes = match response.bytes().await {
                Ok(bytes) => bytes,
                Err(source)
                    if kind != RequestKind::NonIdempotentWrite
                        && attempt < MAX_ATTEMPTS
                        && (source.is_timeout() || source.is_body()) =>
                {
                    drop(permit);
                    tokio::time::sleep(retry_delay(attempt, None)).await;
                    attempt += 1;
                    continue;
                }
                Err(source) => return Err(ClientError::Request { path: path.to_owned(), source }),
            };
            drop(permit);
            return Ok((bytes.to_vec(), headers));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    ReadOnly,
    IdempotentWrite,
    NonIdempotentWrite,
}

fn raw_bearer_token(header: &HeaderValue) -> Option<String> {
    let value = header.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty())
        .then(|| token.trim().to_owned())
}

fn retryable_error(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_timeout()
}

fn retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

fn retry_delay(attempt: u8, headers: Option<&HeaderMap>) -> Duration {
    const MAX_DELAY: Duration = Duration::from_secs(2);

    if let Some(seconds) = headers
        .and_then(|headers| headers.get("retry-after"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(seconds).min(MAX_DELAY);
    }

    Duration::from_millis(100 * 2_u64.pow(u32::from(attempt.saturating_sub(1))))
}

pub(crate) fn projex_path(
    context: &ApiContext,
    organization_id: Option<&str>,
    path: &str,
) -> Result<String, ClientError> {
    match context.site() {
        ApiSite::Central => {
            let organization_id = organization_id.ok_or(ClientError::MissingOrganizationId)?;
            if organization_id.len() != 24
                || !organization_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(ClientError::InvalidOrganizationId);
            }
            Ok(format!("/oapi/v1/projex/organizations/{organization_id}{path}"))
        }
        ApiSite::Region { .. } => Ok(format!("/oapi/v1/projex{path}")),
    }
}

fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }

    let mut boundary = max_bytes;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    format!("{}…", &value[..boundary])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn central_site_uses_official_base_url() {
        assert_eq!(ApiSite::Central.base_url(), CENTRAL_BASE_URL);
    }

    #[test]
    fn region_site_accepts_a_single_dns_label() {
        let site = ApiSite::region("example-org").expect("valid organization");
        assert_eq!(site.base_url(), "https://example-org.devops.aliyuncs.com");
    }

    #[test]
    fn region_site_rejects_unsafe_hosts() {
        for organization in ["", "example.org", "-example", "example-", "a/b", "a_b"] {
            assert!(ApiSite::region(organization).is_err(), "{organization}");
        }
    }

    #[test]
    fn api_context_does_not_expose_authorization_in_debug_output() {
        let context =
            ApiContext::new(ApiSite::Central, HeaderValue::from_static("Bearer secret-token"));
        let debug = format!("{context:?}");
        assert!(!debug.contains("secret-token"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn projex_paths_support_both_editions() {
        let central = ApiContext::new(ApiSite::Central, HeaderValue::from_static("Bearer secret"));
        assert_eq!(
            projex_path(&central, Some("685cac170efe727709626f5b"), "/projects:search").unwrap(),
            "/oapi/v1/projex/organizations/685cac170efe727709626f5b/projects:search"
        );

        let region = ApiContext::new(
            ApiSite::region("example-org").unwrap(),
            HeaderValue::from_static("Bearer secret"),
        );
        assert_eq!(
            projex_path(&region, None, "/projects:search").unwrap(),
            "/oapi/v1/projex/projects:search"
        );
    }

    #[test]
    fn retries_only_transient_statuses() {
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(retryable_status(status));
        }
        for status in [
            StatusCode::OK,
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::NOT_IMPLEMENTED,
        ] {
            assert!(!retryable_status(status));
        }
    }

    #[test]
    fn retry_after_is_capped() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("30"));
        assert_eq!(retry_delay(1, Some(&headers)), Duration::from_secs(2));
        assert_eq!(retry_delay(2, None), Duration::from_millis(200));
    }

    #[test]
    fn raw_bearer_token_strips_scheme_prefix() {
        let header = HeaderValue::from_static("Bearer pt-test_token.123");
        assert_eq!(raw_bearer_token(&header).as_deref(), Some("pt-test_token.123"));
        let basic = HeaderValue::from_static("Basic abc");
        assert_eq!(raw_bearer_token(&basic), None);
    }
}
