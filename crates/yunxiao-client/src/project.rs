use http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiContext, ClientError, YunxiaoClient, projex_path};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub custom_code: Option<String>,
    pub status: Option<ProjectStatus>,
    pub creator: Option<ProjectCreator>,
    pub logical_status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProjectStatus {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct ProjectCreator {
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub struct ProjectPage {
    pub projects: Vec<Project>,
    pub total: u64,
}

#[derive(Clone, Copy)]
pub enum WorkItemCountScope {
    Assigned,
    Created,
}

impl WorkItemCountScope {
    fn field_identifier(self) -> &'static str {
        match self {
            Self::Assigned => "assignedTo",
            Self::Created => "creator",
        }
    }
}

impl YunxiaoClient {
    pub async fn search_projects(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        name: Option<&str>,
        page: u32,
        per_page: u32,
    ) -> Result<ProjectPage, ClientError> {
        let path = projex_path(context, organization_id, "/projects:search")?;
        let conditions = name
            .map(|name| {
                serde_json::to_string(&json!({
                    "conditionGroups": [[{
                        "className": "string",
                        "fieldIdentifier": "name",
                        "format": "input",
                        "operator": "CONTAINS",
                        "toValue": null,
                        "value": [name],
                    }]]
                }))
                .map_err(|source| ClientError::Encode { path: path.clone(), source })
            })
            .transpose()?;
        let body = json!({
            "conditions": conditions,
            "orderBy": "gmtCreate",
            "page": page,
            "perPage": per_page,
            "sort": "desc",
        });
        let (projects, headers): (Vec<Project>, _) =
            self.post_read_only(context, &path, &body).await?;
        let total = required_total_header(&headers, &path)?;
        Ok(ProjectPage { projects, total })
    }

    pub async fn list_workitem_categories(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
    ) -> Result<Vec<String>, ClientError> {
        let path = projex_path(context, organization_id, "/workitemTypes")?;
        let (types, _): (Vec<WorkItemType>, _) = self.get(context, &path).await?;
        Ok(types
            .into_iter()
            .map(|item| item.category_id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    pub async fn count_workitems(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        project_id: &str,
        categories: &[String],
        user_id: &str,
        scope: WorkItemCountScope,
    ) -> Result<u64, ClientError> {
        let path = projex_path(context, organization_id, "/workitems:search")?;
        let conditions = serde_json::to_string(&json!({
            "conditionGroups": [[
                {
                    "className": "user",
                    "fieldIdentifier": scope.field_identifier(),
                    "format": "list",
                    "operator": "CONTAINS",
                    "toValue": null,
                    "value": [user_id],
                },
                {
                    "className": "string",
                    "fieldIdentifier": "logicalStatus",
                    "format": "list",
                    "operator": "CONTAINS",
                    "toValue": null,
                    "value": ["NORMAL"],
                }
            ]]
        }))
        .map_err(|source| ClientError::Encode { path: path.clone(), source })?;
        let body = json!({
            "category": categories.join(","),
            "spaceId": project_id,
            "spaceType": "Project",
            "conditions": conditions,
            "page": 1,
            "perPage": 0,
        });
        let (_, headers): (Vec<Value>, _) = self.post_read_only(context, &path, &body).await?;
        required_total_header(&headers, &path)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkItemType {
    category_id: String,
}

fn required_total_header(headers: &HeaderMap, path: &str) -> Result<u64, ClientError> {
    headers
        .get("x-total")
        .ok_or_else(|| ClientError::MissingHeader { path: path.to_owned(), name: "x-total" })?
        .to_str()
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| ClientError::InvalidHeader { path: path.to_owned(), name: "x-total" })
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    #[test]
    fn total_header_is_required_and_validated() {
        let mut headers = HeaderMap::new();
        assert!(required_total_header(&headers, "/projects:search").is_err());

        headers.insert("x-total", HeaderValue::from_static("invalid"));
        assert!(required_total_header(&headers, "/projects:search").is_err());

        headers.insert("x-total", HeaderValue::from_static("8"));
        assert_eq!(required_total_header(&headers, "/projects:search").unwrap(), 8);
    }

    #[test]
    fn project_response_only_deserializes_overview_fields() {
        let project: Project = serde_json::from_str(
            r#"{
                "id":"project-id",
                "name":"Project",
                "customCode":"DEMO",
                "status":{"id":"status-id","name":"Active"},
                "creator":{"id":"user-id","name":"Creator"},
                "logicalStatus":"NORMAL",
                "description":"not retained"
            }"#,
        )
        .expect("valid project");
        assert_eq!(project.id, "project-id");
        assert_eq!(project.custom_code.as_deref(), Some("DEMO"));
        assert_eq!(project.status.expect("status").name, "Active");
        assert_eq!(project.logical_status.as_deref(), Some("NORMAL"));
    }
}
