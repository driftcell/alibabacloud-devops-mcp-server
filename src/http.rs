use axum::{
    extract::Request,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, WWW_AUTHENTICATE},
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use yunxiao_client::{ApiContext, ApiSite};

pub async fn require_bearer(mut request: Request, next: Next) -> Response {
    let Some(authorization) = bearer_header(request.headers()) else {
        let mut response =
            (StatusCode::UNAUTHORIZED, "expected Authorization: Bearer <token>").into_response();
        response.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    };

    let site = match site_from_path(request.uri().path()) {
        Ok(site) => site,
        Err(status) => return (status, "invalid Yunxiao MCP route").into_response(),
    };
    request.extensions_mut().insert(ApiContext::new(site, authorization));
    next.run(request).await
}

fn bearer_header(headers: &HeaderMap) -> Option<HeaderValue> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }

    let value_str = value.to_str().ok()?;
    let (scheme, token) = value_str.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return None;
    }

    let mut value = value.clone();
    value.set_sensitive(true);
    Some(value)
}

fn site_from_path(path: &str) -> Result<ApiSite, StatusCode> {
    if path == "/mcp" {
        return Ok(ApiSite::Central);
    }

    let organization = path
        .strip_prefix('/')
        .and_then(|path| path.strip_suffix("/mcp"))
        .filter(|organization| !organization.is_empty() && !organization.contains('/'))
        .ok_or(StatusCode::NOT_FOUND)?;
    ApiSite::region(organization).map_err(|_| StatusCode::BAD_REQUEST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_header_preserves_the_original_value() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer token-with_symbols.123"));
        let authorization = bearer_header(&headers).expect("valid bearer");
        assert_eq!(authorization, "Bearer token-with_symbols.123");
        assert!(authorization.is_sensitive());
    }

    #[test]
    fn bearer_header_rejects_missing_or_invalid_values() {
        assert!(bearer_header(&HeaderMap::new()).is_none());
        for value in ["token", "Basic abc", "Bearer ", "Bearer two tokens"] {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
            assert!(bearer_header(&headers).is_none(), "{value}");
        }
    }

    #[test]
    fn route_selects_central_or_region_site() {
        assert_eq!(site_from_path("/mcp").unwrap(), ApiSite::Central);
        assert_eq!(
            site_from_path("/example-org/mcp").unwrap(),
            ApiSite::region("example-org").unwrap()
        );
        assert!(site_from_path("/example.org/mcp").is_err());
        assert!(site_from_path("/nested/example/mcp").is_err());
    }
}
