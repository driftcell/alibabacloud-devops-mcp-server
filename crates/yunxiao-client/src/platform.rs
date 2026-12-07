use http::HeaderMap;
use serde::Deserialize;

use crate::{ApiContext, ClientError, ORGANIZATIONS_PATH, YunxiaoClient};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformUser {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub last_organization: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
}

impl YunxiaoClient {
    pub async fn current_user(&self, context: &ApiContext) -> Result<PlatformUser, ClientError> {
        self.get(context, "/oapi/v1/platform/user").await.map(|(user, _)| user)
    }

    pub async fn list_organizations(
        &self,
        context: &ApiContext,
    ) -> Result<Vec<Organization>, ClientError> {
        if !context.site().is_central() {
            return Err(ClientError::OrganizationsUnsupported);
        }

        let mut organizations = Vec::new();
        let mut page = 1_u32;

        loop {
            let path = format!("{ORGANIZATIONS_PATH}?page={page}&perPage=100");
            let (mut page_items, headers): (Vec<Organization>, _) =
                self.get(context, &path).await?;
            organizations.append(&mut page_items);

            let current_page = optional_page_header(&headers, "x-page")?.unwrap_or(page);
            let total_pages = optional_page_header(&headers, "x-total-pages")?;
            let next_page = match optional_page_header(&headers, "x-next-page")? {
                Some(next_page) => Some(next_page),
                None if total_pages.is_some_and(|total| current_page < total) => {
                    Some(current_page.saturating_add(1))
                }
                None => None,
            };

            let Some(next_page) = next_page else {
                break;
            };
            if next_page <= page {
                return Err(ClientError::Pagination("next page does not advance"));
            }
            page = next_page;
        }

        Ok(organizations)
    }
}

fn optional_page_header(
    headers: &HeaderMap,
    name: &'static str,
) -> Result<Option<u32>, ClientError> {
    let Some(value) = headers.get(name) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| ClientError::Pagination("page header is not valid ASCII"))?
        .trim();
    if value.is_empty() || value.eq_ignore_ascii_case("null") || value == "0" {
        return Ok(None);
    }
    value
        .parse::<u32>()
        .map(Some)
        .map_err(|_| ClientError::Pagination("page header is not an unsigned integer"))
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    #[test]
    fn user_response_ignores_unneeded_fields() {
        let user: PlatformUser = serde_json::from_str(
            r#"{"id":"user-id","name":"Example","lastOrganization":"org-id","email":"hidden@example.com"}"#,
        )
        .expect("valid user");
        assert_eq!(user.id, "user-id");
        assert_eq!(user.name, "Example");
        assert_eq!(user.last_organization.as_deref(), Some("org-id"));
    }

    #[test]
    fn pagination_headers_support_empty_and_numeric_values() {
        let mut headers = HeaderMap::new();
        headers.insert("x-next-page", HeaderValue::from_static(""));
        assert_eq!(optional_page_header(&headers, "x-next-page").unwrap(), None);

        headers.insert("x-next-page", HeaderValue::from_static("2"));
        assert_eq!(optional_page_header(&headers, "x-next-page").unwrap(), Some(2));
    }

    #[test]
    fn pagination_headers_reject_invalid_values() {
        let mut headers = HeaderMap::new();
        headers.insert("x-next-page", HeaderValue::from_static("next"));
        assert!(optional_page_header(&headers, "x-next-page").is_err());
    }
}
