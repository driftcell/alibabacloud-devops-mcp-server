mod effort;
mod platform;
mod project;
mod rate_limit;
mod workitem;

use std::{borrow::Cow, fmt, time::Duration};

use backon::{ExponentialBuilder, Retryable};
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
        self.send::<Value>(context, Method::PUT, path, Some(body), RequestKind::IdempotentWrite)
            .await
            .map(|_| ())
    }

    pub(crate) async fn post_value(
        &self,
        context: &ApiContext,
        path: &str,
        body: &Value,
    ) -> Result<Value, ClientError> {
        self.send::<Value>(context, Method::POST, path, Some(body), RequestKind::NonIdempotentWrite)
            .await
            .map(|(value, _)| value)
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
        let url = format!("{}{path}", context.site.base_url());
        let auth = context.authorization.clone();
        let raw_token = raw_bearer_token(&context.authorization);

        let attempt = || async {
            // Permit is acquired per attempt and dropped when this closure returns, so
            // backon backoff sleeps never hold in-flight concurrency permits.
            let permit = self.gate.acquire(context).await;
            let mut request = self.http.request(method.clone(), &url).header(AUTHORIZATION, &auth);
            if let Some(raw_token) = &raw_token {
                request = request.header("x-yunxiao-token", raw_token);
            }
            if let Some(body) = body {
                request = request.json(body);
            }

            let response =
                request.send().await.map_err(|source| AttemptError::transport(path, source))?;
            let status = response.status();
            let headers = response.headers().clone();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_else(|error| {
                    format!("failed to read upstream error response: {error}")
                });
                return Err(AttemptError::status(path, status, &headers, truncate(&body, 2_048)));
            }

            let bytes =
                response.bytes().await.map_err(|source| AttemptError::body(path, source))?;
            drop(permit);

            if kind == RequestKind::IdempotentWrite || bytes.iter().all(u8::is_ascii_whitespace) {
                return serde_json::from_value(Value::Null)
                    .map(|value| (value, headers))
                    .map_err(|source| AttemptError::decode(path, source));
            }
            serde_json::from_slice::<T>(&bytes)
                .map(|data| (data, headers))
                .map_err(|source| AttemptError::decode(path, source))
        };

        attempt
            .retry(retry_backoff())
            .when(|err: &AttemptError| should_retry(kind, err.signal))
            .adjust(|err: &AttemptError, candidate| adjusted_delay(err.retry_after, candidate))
            .notify(|err: &AttemptError, delay| {
                tracing::debug!(
                    path = %path,
                    delay_ms = delay.as_millis(),
                    retry_after_ms = err.retry_after.map(|d| d.as_millis()),
                    "retrying Yunxiao OpenAPI request"
                );
            })
            .await
            .map_err(AttemptError::into_client_error)
    }
}

const MAX_RETRY_AFTER_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_TIMES: usize = MAX_ATTEMPTS as usize - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    ReadOnly,
    IdempotentWrite,
    NonIdempotentWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetrySignal {
    Connect,
    Timeout,
    TransportOther,
    Status(StatusCode),
    BodyRetryable,
    BodyOther,
    Decode,
}

struct AttemptError {
    path: String,
    signal: RetrySignal,
    retry_after: Option<Duration>,
    detail: AttemptErrorDetail,
}

enum AttemptErrorDetail {
    Transport(reqwest::Error),
    Status(StatusCode, String),
    Body(reqwest::Error),
    Decode(serde_json::Error),
}

impl AttemptError {
    fn transport(path: &str, source: reqwest::Error) -> Self {
        let signal = if source.is_connect() {
            RetrySignal::Connect
        } else if source.is_timeout() {
            RetrySignal::Timeout
        } else {
            RetrySignal::TransportOther
        };
        Self {
            path: path.to_owned(),
            signal,
            retry_after: None,
            detail: AttemptErrorDetail::Transport(source),
        }
    }

    fn status(path: &str, status: StatusCode, headers: &HeaderMap, body: String) -> Self {
        Self {
            path: path.to_owned(),
            signal: RetrySignal::Status(status),
            retry_after: retry_after_from_headers(headers),
            detail: AttemptErrorDetail::Status(status, body),
        }
    }

    fn body(path: &str, source: reqwest::Error) -> Self {
        let signal = if source.is_timeout() || source.is_body() {
            RetrySignal::BodyRetryable
        } else {
            RetrySignal::BodyOther
        };
        Self {
            path: path.to_owned(),
            signal,
            retry_after: None,
            detail: AttemptErrorDetail::Body(source),
        }
    }

    fn decode(path: &str, source: serde_json::Error) -> Self {
        Self {
            path: path.to_owned(),
            signal: RetrySignal::Decode,
            retry_after: None,
            detail: AttemptErrorDetail::Decode(source),
        }
    }

    fn into_client_error(self) -> ClientError {
        match self.detail {
            AttemptErrorDetail::Transport(source) | AttemptErrorDetail::Body(source) => {
                ClientError::Request { path: self.path, source }
            }
            AttemptErrorDetail::Status(status, body) => {
                ClientError::Upstream { path: self.path, status, body }
            }
            AttemptErrorDetail::Decode(source) => ClientError::Decode { path: self.path, source },
        }
    }
}

fn retry_backoff() -> ExponentialBuilder {
    ExponentialBuilder::default()
        .with_min_delay(Duration::from_millis(100))
        .with_max_delay(Duration::from_secs(2))
        .with_max_times(MAX_RETRY_TIMES)
        .with_jitter()
}

fn should_retry(kind: RequestKind, signal: RetrySignal) -> bool {
    match kind {
        RequestKind::ReadOnly => match signal {
            RetrySignal::Connect | RetrySignal::Timeout | RetrySignal::BodyRetryable => true,
            RetrySignal::Status(status) => retryable_status(status),
            RetrySignal::Decode => true,
            RetrySignal::TransportOther | RetrySignal::BodyOther => false,
        },
        RequestKind::IdempotentWrite => match signal {
            RetrySignal::Connect | RetrySignal::Timeout | RetrySignal::BodyRetryable => true,
            RetrySignal::Status(status) => retryable_status(status),
            RetrySignal::TransportOther | RetrySignal::BodyOther | RetrySignal::Decode => false,
        },
        RequestKind::NonIdempotentWrite => matches!(
            signal,
            RetrySignal::Status(status) if status == StatusCode::TOO_MANY_REQUESTS
        ),
    }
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

fn retry_after_from_headers(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers.get("retry-after")?.to_str().ok()?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER_DELAY))
}

fn adjusted_delay(retry_after: Option<Duration>, candidate: Option<Duration>) -> Option<Duration> {
    candidate.map(|default_delay| retry_after.unwrap_or(default_delay))
}

fn raw_bearer_token(header: &HeaderValue) -> Option<String> {
    let value = header.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty())
        .then(|| token.trim().to_owned())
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
    use std::sync::Arc;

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
    fn retry_after_is_capped_and_preserves_backoff_exhaustion() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("30"));
        assert_eq!(retry_after_from_headers(&headers), Some(Duration::from_secs(2)));
        assert_eq!(
            adjusted_delay(Some(Duration::from_secs(2)), Some(Duration::from_millis(200))),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            adjusted_delay(Some(Duration::from_millis(500)), Some(Duration::from_millis(200))),
            Some(Duration::from_millis(500))
        );
        assert_eq!(adjusted_delay(Some(Duration::from_secs(1)), None), None);
        assert_eq!(
            adjusted_delay(None, Some(Duration::from_millis(100))),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn retry_policy_matches_request_kind_for_all_signals() {
        let signals = [
            (RetrySignal::Connect, true, true, false),
            (RetrySignal::Timeout, true, true, false),
            (RetrySignal::TransportOther, false, false, false),
            (RetrySignal::Status(StatusCode::TOO_MANY_REQUESTS), true, true, true),
            (RetrySignal::Status(StatusCode::BAD_GATEWAY), true, true, false),
            (RetrySignal::Status(StatusCode::BAD_REQUEST), false, false, false),
            (RetrySignal::BodyRetryable, true, true, false),
            (RetrySignal::BodyOther, false, false, false),
            (RetrySignal::Decode, true, false, false),
        ];
        for (signal, read_only, idempotent, non_idempotent) in signals {
            assert_eq!(should_retry(RequestKind::ReadOnly, signal), read_only, "{signal:?}");
            assert_eq!(
                should_retry(RequestKind::IdempotentWrite, signal),
                idempotent,
                "{signal:?}"
            );
            assert_eq!(
                should_retry(RequestKind::NonIdempotentWrite, signal),
                non_idempotent,
                "{signal:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn backon_caps_attempts_at_max_and_honors_retry_after_sleep() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attempts = Arc::new(AtomicUsize::new(0));
        let seen_times = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let start = tokio::time::Instant::now();

        let f = {
            let attempt_counter = Arc::clone(&attempts);
            let times_log = Arc::clone(&seen_times);
            move || {
                let attempts = Arc::clone(&attempt_counter);
                let seen_times = Arc::clone(&times_log);
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    seen_times.lock().await.push(tokio::time::Instant::now());
                    if attempts.load(Ordering::SeqCst) == 1 {
                        Err(AttemptError {
                            path: "/test".into(),
                            signal: RetrySignal::Status(StatusCode::TOO_MANY_REQUESTS),
                            retry_after: Some(Duration::from_secs(1)),
                            detail: AttemptErrorDetail::Status(
                                StatusCode::TOO_MANY_REQUESTS,
                                "limited".into(),
                            ),
                        })
                    } else {
                        Err(AttemptError {
                            path: "/test".into(),
                            signal: RetrySignal::Status(StatusCode::BAD_GATEWAY),
                            retry_after: None,
                            detail: AttemptErrorDetail::Status(
                                StatusCode::BAD_GATEWAY,
                                "bad".into(),
                            ),
                        })
                    }
                }
            }
        };

        let result: Result<(), AttemptError> = f
            .retry(retry_backoff())
            .when(|err: &AttemptError| should_retry(RequestKind::ReadOnly, err.signal))
            .adjust(|err: &AttemptError, candidate| adjusted_delay(err.retry_after, candidate))
            .await;

        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), MAX_ATTEMPTS as usize);
        let times = seen_times.lock().await;
        assert_eq!(times.len(), MAX_ATTEMPTS as usize);
        assert_eq!(times[1].saturating_duration_since(start), Duration::from_secs(1));
    }

    #[test]
    fn raw_bearer_token_strips_scheme_prefix() {
        let header = HeaderValue::from_static("Bearer pt-test_token.123");
        assert_eq!(raw_bearer_token(&header).as_deref(), Some("pt-test_token.123"));
        let basic = HeaderValue::from_static("Basic abc");
        assert_eq!(raw_bearer_token(&basic), None);
    }
}
