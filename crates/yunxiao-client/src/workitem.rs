use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::{ApiContext, ClientError, YunxiaoClient, projex_path};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItem {
    pub id: String,
    pub serial_number: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub format_type: Option<String>,
    pub status: Option<WorkItemStatus>,
    pub status_stage_id: Option<String>,
    pub logical_status: Option<String>,
    pub category_id: Option<String>,
    pub workitem_type: Option<WorkItemNamedItem>,
    pub space: Option<WorkItemNamedItem>,
    pub assigned_to: Option<WorkItemUser>,
    pub creator: Option<WorkItemUser>,
    pub modifier: Option<WorkItemUser>,
    pub sprint: Option<WorkItemNamedItem>,
    pub labels: Option<Vec<WorkItemLabel>>,
    pub participants: Option<Vec<WorkItemUser>>,
    pub trackers: Option<Vec<WorkItemUser>>,
    pub verifier: Option<WorkItemUser>,
    pub versions: Option<Vec<WorkItemNamedItem>>,
    pub parent_id: Option<String>,
    pub custom_field_values: Option<Vec<WorkItemCustomField>>,
    pub gmt_create: Option<Value>,
    pub gmt_modified: Option<Value>,
    pub update_status_at: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemStatus {
    pub id: Option<String>,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub name_en: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkItemNamedItem {
    pub id: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkItemUser {
    pub id: Option<String>,
    pub name: Option<String>,
}

pub type WorkItemCreator = WorkItemUser;

#[derive(Debug, Deserialize)]
pub struct WorkItemLabel {
    pub id: Option<String>,
    pub name: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemCustomField {
    pub field_id: Option<String>,
    pub field_name: Option<String>,
    pub field_format: Option<String>,
    pub values: Option<Vec<WorkItemFieldValue>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemFieldValue {
    pub display_value: Option<String>,
    pub identifier: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemComment {
    #[serde(deserialize_with = "string_or_number")]
    pub id: String,
    pub content: Option<String>,
    pub content_format: Option<String>,
    pub parent_id: Option<String>,
    pub top: Option<bool>,
    pub user: Option<WorkItemUser>,
    pub gmt_create: Option<Value>,
    pub gmt_modified: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemAttachment {
    #[serde(deserialize_with = "string_or_number")]
    pub id: String,
    pub file_id: Option<String>,
    pub file_name: Option<String>,
    pub size: Option<u64>,
    pub suffix: Option<String>,
    pub url: Option<String>,
    pub creator: Option<WorkItemUser>,
    pub gmt_create: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemFile {
    pub id: String,
    pub name: Option<String>,
    pub size: Option<u64>,
    pub suffix: Option<String>,
    pub url: Option<String>,
    pub embed_url: Option<String>,
}

#[derive(Clone, Copy)]
pub enum WorkItemRelationType {
    Parent,
    Sub,
    Associated,
    DependOn,
    DependedBy,
}

impl WorkItemRelationType {
    pub const ALL: [Self; 5] =
        [Self::Parent, Self::Sub, Self::Associated, Self::DependOn, Self::DependedBy];

    fn as_str(self) -> &'static str {
        match self {
            Self::Parent => "PARENT",
            Self::Sub => "SUB",
            Self::Associated => "ASSOCIATED",
            Self::DependOn => "DEPEND_ON",
            Self::DependedBy => "DEPENDED_BY",
        }
    }
}

#[derive(Clone, Copy)]
pub enum ExternalRelationCategory {
    MergeRequest,
    Branch,
    Commit,
    AppStackChangeRequest,
}

impl ExternalRelationCategory {
    pub const ALL: [Self; 4] =
        [Self::MergeRequest, Self::Branch, Self::Commit, Self::AppStackChangeRequest];

    fn as_str(self) -> &'static str {
        match self {
            Self::MergeRequest => "codeupMergeRequest",
            Self::Branch => "codeupBranch",
            Self::Commit => "codeupCommit",
            Self::AppStackChangeRequest => "ChangeRequest",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemRelation {
    pub relation_type: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemExternalRelation {
    pub category: Option<String>,
    pub business_id: String,
    pub project_id: Option<String>,
    pub relation_record_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemTestcaseRelation {
    pub testcase_id: String,
    pub subject: Option<String>,
    pub owner_name: Option<String>,
    pub owner_identifier: Option<String>,
    pub relation_record_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemWorkflowStatus {
    #[serde(deserialize_with = "string_or_number")]
    pub id: String,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub name_en: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemWorkflow {
    pub default_status_id: Option<String>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub statuses: Vec<WorkItemWorkflowStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemFieldOption {
    pub id: Option<Value>,
    pub value: Option<Value>,
    pub display_value: Option<String>,
    pub value_en: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemFieldConfig {
    #[serde(deserialize_with = "string_or_number")]
    pub id: String,
    pub name: Option<String>,
    pub format: Option<String>,
    #[serde(rename = "type")]
    pub field_type: Option<String>,
    #[serde(default)]
    pub options: Vec<WorkItemFieldOption>,
    pub required: Option<bool>,
    pub show_when_create: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CreatedWorkItemComment {
    pub id: String,
}

impl YunxiaoClient {
    pub async fn get_workitem_workflow(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        project_id: &str,
        workitem_type_id: &str,
    ) -> Result<WorkItemWorkflow, ClientError> {
        validate_path_id(project_id)?;
        validate_path_id(workitem_type_id)?;
        let path = projex_path(
            context,
            organization_id,
            &format!("/projects/{project_id}/workitemTypes/{workitem_type_id}/workflows"),
        )?;
        self.get(context, &path).await.map(|(workflow, _)| workflow)
    }

    pub async fn list_workitem_type_fields(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        project_id: &str,
        workitem_type_id: &str,
    ) -> Result<Vec<WorkItemFieldConfig>, ClientError> {
        validate_path_id(project_id)?;
        validate_path_id(workitem_type_id)?;
        let path = projex_path(
            context,
            organization_id,
            &format!("/projects/{project_id}/workitemTypes/{workitem_type_id}/fields"),
        )?;
        self.get(context, &path).await.map(|(fields, _)| fields)
    }

    pub async fn update_workitem_fields(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
        fields: &Value,
    ) -> Result<(), ClientError> {
        let path = workitem_path(context, organization_id, id, "")?;
        self.put_raw(context, &path, fields).await
    }

    pub async fn create_workitem_comment(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
        body: &Value,
    ) -> Result<CreatedWorkItemComment, ClientError> {
        let path = workitem_path(context, organization_id, id, "/comments")?;
        let value = self.post_value(context, &path, body).await?;
        let object = value.get("result").filter(|result| result.is_object()).unwrap_or(&value);
        let id = object.get("id").and_then(json_id_string).ok_or_else(|| {
            ClientError::InvalidResponse("create comment response is missing id".into())
        })?;
        Ok(CreatedWorkItemComment { id })
    }

    pub async fn get_workitem(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
    ) -> Result<WorkItem, ClientError> {
        let path = workitem_path(context, organization_id, id, "")?;
        self.get(context, &path).await.map(|(item, _)| item)
    }

    pub async fn list_workitem_comments(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
    ) -> Result<Vec<WorkItemComment>, ClientError> {
        let path = workitem_path(context, organization_id, id, "/comments")?;
        self.get(context, &path).await.map(|(items, _)| items)
    }

    pub async fn list_workitem_attachments(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
    ) -> Result<Vec<WorkItemAttachment>, ClientError> {
        let path = workitem_path(context, organization_id, id, "/attachments")?;
        self.get(context, &path).await.map(|(items, _)| items)
    }

    pub async fn get_workitem_file(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        workitem_id: &str,
        file_id: &str,
    ) -> Result<WorkItemFile, ClientError> {
        validate_path_id(file_id)?;
        let path =
            workitem_path(context, organization_id, workitem_id, &format!("/files/{file_id}"))?;
        self.get(context, &path).await.map(|(file, _)| file)
    }

    pub async fn list_workitem_relations(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
        relation_type: WorkItemRelationType,
    ) -> Result<Vec<WorkItemRelation>, ClientError> {
        let path = workitem_path(
            context,
            organization_id,
            id,
            &format!("/relationRecords?relationType={}", relation_type.as_str()),
        )?;
        self.get(context, &path).await.map(|(items, _)| items)
    }

    pub async fn list_workitem_external_relations(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
        category: ExternalRelationCategory,
    ) -> Result<Vec<WorkItemExternalRelation>, ClientError> {
        let path = workitem_path(
            context,
            organization_id,
            id,
            &format!("/extRelationRecords?category={}", category.as_str()),
        )?;
        self.get(context, &path).await.map(|(items, _)| items)
    }

    pub async fn list_workitem_testcase_relations(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
    ) -> Result<Vec<WorkItemTestcaseRelation>, ClientError> {
        let path = workitem_path(context, organization_id, id, "/testcaseRelationRecords")?;
        self.get(context, &path).await.map(|(items, _)| items)
    }
}

fn workitem_path(
    context: &ApiContext,
    organization_id: Option<&str>,
    id: &str,
    suffix: &str,
) -> Result<String, ClientError> {
    validate_path_id(id)?;
    projex_path(context, organization_id, &format!("/workitems/{id}{suffix}"))
}

fn validate_path_id(id: &str) -> Result<(), ClientError> {
    if id.is_empty()
        || id.len() > 128
        || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ClientError::InvalidWorkItemId);
    }
    Ok(())
}

fn string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrNumber {
        String(String),
        Number(u64),
    }

    Ok(match StringOrNumber::deserialize(deserializer)? {
        StringOrNumber::String(value) => value,
        StringOrNumber::Number(value) => value.to_string(),
    })
}

fn json_id_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_accept_string_and_numeric_ids() {
        let string_id: WorkItemComment = serde_json::from_str(r#"{"id":"comment-id"}"#).unwrap();
        let numeric_id: WorkItemComment = serde_json::from_str(r#"{"id":123}"#).unwrap();
        assert_eq!(string_id.id, "comment-id");
        assert_eq!(numeric_id.id, "123");
    }

    #[test]
    fn path_ids_reject_traversal() {
        assert!(validate_path_id("HHPX-1779").is_ok());
        assert!(validate_path_id("../user").is_err());
        assert!(validate_path_id("").is_err());
    }

    #[test]
    fn workflow_and_field_configs_deserialize_real_shapes() {
        let wf: WorkItemWorkflow = serde_json::from_value(serde_json::json!({
            "defaultStatusId": "72102e737c5d0800d9bd5d74ea",
            "id": "be25d2adb0f945aae8dcc8ba38",
            "name": "缺陷的默认工作流",
            "statuses": [
                {"id": "72102e737c5d0800d9bd5d74ea", "name": "产品bug", "displayName": "产品bug", "nameEn": ""},
                {"id": 141230, "name": "已取消", "displayName": "已取消", "nameEn": "Canceled"}
            ]
        })).unwrap();
        assert_eq!(wf.statuses.len(), 2);
        assert_eq!(wf.statuses[1].id, "141230");

        let fields: Vec<WorkItemFieldConfig> = serde_json::from_value(serde_json::json!([
            {
                "id": "c0fb253be4b31d2596afc001bb", "name": "问题原因", "format": "text",
                "type": "CustomField", "options": [], "required": false, "showWhenCreate": true
            },
            {
                "id": "6cca899b2bb52c17cda170efee", "name": "不修复理由", "format": "list",
                "type": "SystemCustomField",
                "options": [{"displayValue": "无法重现", "id": "无法重现", "value": "无法重现"}]
            }
        ]))
        .unwrap();
        assert_eq!(fields[0].format.as_deref(), Some("text"));
        assert_eq!(fields[1].options[0].value, Some(serde_json::json!("无法重现")));
    }
}
