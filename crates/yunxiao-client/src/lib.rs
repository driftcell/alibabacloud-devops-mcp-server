mod platform;

use std::{borrow::Cow, fmt, time::Duration};

use http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION};
use reqwest::{Client, redirect::Policy};
use serde::de::DeserializeOwned;
use thiserror::Error;

pub use platform::{Organization, PlatformUser};

const CENTRAL_BASE_URL: &str = "https://openapi-rdc.aliyuncs.com";
const ORGANIZATIONS_PATH: &str = "/oapi/v1/platform/organizations";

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
    #[error("failed to build Yunxiao HTTP client")]
    Build(#[source] reqwest::Error),
    #[error("{path} request failed")]
    Request {
        path: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{path} returned HTTP {status}: {body}")]
    Upstream { path: String, status: StatusCode, body: String },
    #[error("failed to decode {path} response")]
    Decode {
        path: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("invalid pagination response from {ORGANIZATIONS_PATH}: {0}")]
    Pagination(&'static str),
    #[error("organization listing is only available in the central edition")]
    OrganizationsUnsupported,
}

#[derive(Clone)]
pub struct YunxiaoClient {
    http: Client,
}

impl YunxiaoClient {
    pub fn new() -> Result<Self, ClientError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(Policy::none())
            .user_agent(concat!("yunxiao-mcp-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(ClientError::Build)?;
        Ok(Self { http })
    }

    async fn get<T>(&self, context: &ApiContext, path: &str) -> Result<(T, HeaderMap), ClientError>
    where
        T: DeserializeOwned,
    {
        let url = format!("{}{path}", context.site.base_url());
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, context.authorization.clone())
            .send()
            .await
            .map_err(|source| ClientError::Request { path: path.to_owned(), source })?;

        let status = response.status();
        let headers = response.headers().clone();
        if !status.is_success() {
            let body = response
                .text()
                .await
                .unwrap_or_else(|error| format!("failed to read upstream error response: {error}"));
            return Err(ClientError::Upstream {
                path: path.to_owned(),
                status,
                body: truncate(&body, 2_048),
            });
        }

        response
            .json::<T>()
            .await
            .map(|data| (data, headers))
            .map_err(|source| ClientError::Decode { path: path.to_owned(), source })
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
}
