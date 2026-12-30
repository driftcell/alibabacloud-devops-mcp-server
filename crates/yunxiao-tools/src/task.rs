use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

use askama::Template;
use asyncband::rwlock::RwLock;
use futures::{StreamExt, TryStreamExt, stream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use yunxiao_client::{
    ApiContext, ClientError, ExternalRelationCategory, WorkItem, WorkItemFieldConfig,
    WorkItemFieldOption, WorkItemFile, WorkItemNamedItem, WorkItemRelationType, WorkItemStatus,
    WorkItemUser, WorkItemWorkflow, WorkItemWorkflowStatus, YunxiaoClient,
};

use crate::{MediaItem, RenderMarkdown, RichTextView, finalize_text, parse_rich_text};

const CONCURRENCY: usize = 4;
const MAX_MEDIA: usize = 20;
const MAX_RELATED_WORKITEMS: usize = 20;
const TYPE_CONFIG_TTL: Duration = Duration::from_secs(60);
const CAUSE_FIELD_NAME: &str = "问题原因";
const MAX_COMMENT_CHARS: usize = 20_000;
const MAX_TEXT_FIELD_BYTES: usize = 32 * 1024;

#[derive(Clone)]
pub struct TaskTools {
    client: YunxiaoClient,
    type_config_cache: Arc<RwLock<HashMap<String, CachedTypeConfig>>>,
}

struct CachedTypeConfig {
    workflow: WorkItemWorkflow,
    fields: Vec<WorkItemFieldConfig>,
    expires_at: Instant,
}

impl TaskTools {
    pub fn new(client: YunxiaoClient) -> Self {
        Self { client, type_config_cache: Arc::new(RwLock::new(HashMap::new())) }
    }

    async fn resolve_organization_id(
        &self,
        context: &ApiContext,
        organization_id: Option<String>,
    ) -> Result<Option<String>, TaskError> {
        if context.site().is_central() {
            match organization_id {
                Some(organization_id) => Ok(Some(organization_id)),
                None => Ok(Some(
                    self.client
                        .current_user(context)
                        .await?
                        .last_organization
                        .ok_or(TaskError::MissingOrganization)?,
                )),
            }
        } else {
            Ok(None)
        }
    }

    async fn load_type_config(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        work_item: &WorkItem,
    ) -> Result<(WorkItemWorkflow, Vec<WorkItemFieldConfig>), TaskError> {
        let project_id = work_item
            .space
            .as_ref()
            .and_then(|space| space.id.clone())
            .ok_or(TaskError::MissingWorkItemScope)?;
        let type_id = work_item
            .workitem_type
            .as_ref()
            .and_then(|kind| kind.id.clone())
            .ok_or(TaskError::MissingWorkItemScope)?;
        let cache_key = format!(
            "{}|{}|{project_id}|{type_id}",
            context.site().base_url(),
            organization_id.unwrap_or("")
        );
        {
            let cache = self.type_config_cache.read().await;
            if let Some(entry) = cache.get(&cache_key)
                && entry.expires_at > Instant::now()
            {
                return Ok((entry.workflow.clone(), entry.fields.clone()));
            }
        }

        let (workflow, fields) = tokio::try_join!(
            self.client.get_workitem_workflow(context, organization_id, &project_id, &type_id,),
            self.client.list_workitem_type_fields(context, organization_id, &project_id, &type_id,),
        )?;
        self.type_config_cache.write().await.insert(
            cache_key,
            CachedTypeConfig {
                workflow: workflow.clone(),
                fields: fields.clone(),
                expires_at: Instant::now() + TYPE_CONFIG_TTL,
            },
        );
        Ok((workflow, fields))
    }

    pub async fn get(
        &self,
        context: &ApiContext,
        args: TaskGetArgs,
    ) -> Result<TaskDetail, TaskError> {
        let organization_id = self.resolve_organization_id(context, args.organization_id).await?;

        let relations = async {
            if args.include_relations {
                self.load_relations(context, organization_id.as_deref(), &args.id).await
            } else {
                Ok(TaskRelations::default())
            }
        };
        let (work_item, comments, attachments, relations) = tokio::try_join!(
            async {
                self.client
                    .get_workitem(context, organization_id.as_deref(), &args.id)
                    .await
                    .map_err(TaskError::from)
            },
            async {
                self.client
                    .list_workitem_comments(context, organization_id.as_deref(), &args.id)
                    .await
                    .map_err(TaskError::from)
            },
            async {
                self.client
                    .list_workitem_attachments(context, organization_id.as_deref(), &args.id)
                    .await
                    .map_err(TaskError::from)
            },
            relations,
        )?;

        let mut description = parse_rich_text(
            work_item.description.as_deref(),
            work_item.format_type.as_deref(),
            "description",
        );
        let mut comments = comments
            .into_iter()
            .map(|comment| {
                let content = parse_rich_text(
                    comment.content.as_deref(),
                    comment.content_format.as_deref(),
                    &format!("comment-{}", comment.id),
                );
                CommentView {
                    id: comment.id,
                    parent_id: comment.parent_id,
                    top: comment.top,
                    user: comment.user.map(entity),
                    gmt_create: comment.gmt_create,
                    content,
                }
            })
            .collect::<Vec<_>>();
        let mut attachments = attachments
            .into_iter()
            .map(|attachment| AttachmentView {
                id: attachment.id.clone(),
                creator: attachment.creator.map(entity),
                gmt_create: attachment.gmt_create,
                media: MediaItem::from_attachment(
                    attachment.id,
                    attachment.file_id,
                    attachment.file_name,
                    attachment.size,
                    attachment.suffix,
                    attachment.url,
                ),
            })
            .collect::<Vec<_>>();

        self.hydrate_media(
            context,
            organization_id.as_deref(),
            &work_item.id,
            &mut description,
            &mut comments,
            &mut attachments,
        )
        .await?;
        description.text =
            finalize_text(&description.text, &description.media).map_err(TaskError::Media)?;
        for comment in &mut comments {
            comment.content.text = finalize_text(&comment.content.text, &comment.content.media)
                .map_err(TaskError::Media)?;
        }

        Ok(TaskDetail {
            task: TaskSummary::new(work_item),
            description,
            comments,
            attachments,
            relations,
        })
    }

    async fn hydrate_media(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        workitem_id: &str,
        description: &mut RichTextView,
        comments: &mut [CommentView],
        attachments: &mut [AttachmentView],
    ) -> Result<(), TaskError> {
        let file_ids = description
            .media
            .iter()
            .chain(comments.iter().flat_map(|comment| comment.content.media.iter()))
            .chain(attachments.iter().map(|attachment| &attachment.media))
            .filter_map(|media| media.file_id.clone())
            .collect::<BTreeSet<_>>();
        if file_ids.len() > MAX_MEDIA {
            return Err(TaskError::TooManyMedia);
        }

        let mut pending = Vec::new();
        for file_id in file_ids {
            pending.push(async move {
                self.client
                    .get_workitem_file(context, organization_id, workitem_id, &file_id)
                    .await
                    .map(|file| (file_id, file))
            });
        }
        let mut files = HashMap::new();
        let mut requests = stream::iter(pending).buffer_unordered(CONCURRENCY);
        while let Some((file_id, file)) = requests.try_next().await? {
            files.insert(file_id, file);
        }

        apply_files(&mut description.media, &files);
        for comment in comments {
            apply_files(&mut comment.content.media, &files);
        }
        for attachment in attachments {
            apply_files(std::slice::from_mut(&mut attachment.media), &files);
        }
        Ok(())
    }

    async fn load_relations(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        id: &str,
    ) -> Result<TaskRelations, TaskError> {
        let (
            parent,
            sub,
            associated,
            depend_on,
            depended_by,
            merge_requests,
            branches,
            commits,
            appstack,
            test_cases,
        ) = tokio::try_join!(
            self.client.list_workitem_relations(
                context,
                organization_id,
                id,
                WorkItemRelationType::Parent,
            ),
            self.client.list_workitem_relations(
                context,
                organization_id,
                id,
                WorkItemRelationType::Sub,
            ),
            self.client.list_workitem_relations(
                context,
                organization_id,
                id,
                WorkItemRelationType::Associated,
            ),
            self.client.list_workitem_relations(
                context,
                organization_id,
                id,
                WorkItemRelationType::DependOn,
            ),
            self.client.list_workitem_relations(
                context,
                organization_id,
                id,
                WorkItemRelationType::DependedBy,
            ),
            self.client.list_workitem_external_relations(
                context,
                organization_id,
                id,
                ExternalRelationCategory::MergeRequest,
            ),
            self.client.list_workitem_external_relations(
                context,
                organization_id,
                id,
                ExternalRelationCategory::Branch,
            ),
            self.client.list_workitem_external_relations(
                context,
                organization_id,
                id,
                ExternalRelationCategory::Commit,
            ),
            self.client.list_workitem_external_relations(
                context,
                organization_id,
                id,
                ExternalRelationCategory::AppStackChangeRequest,
            ),
            self.client.list_workitem_testcase_relations(context, organization_id, id),
        )?;

        let work_item_records = parent
            .into_iter()
            .chain(sub)
            .chain(associated)
            .chain(depend_on)
            .chain(depended_by)
            .collect::<Vec<_>>();
        let related_ids = work_item_records
            .iter()
            .filter(|relation| relation.resource_type.as_deref() == Some("WORKITEM"))
            .map(|relation| relation.resource_id.clone())
            .collect::<BTreeSet<_>>();
        if related_ids.len() > MAX_RELATED_WORKITEMS {
            return Err(TaskError::TooManyRelations);
        }

        let mut pending = Vec::new();
        for resource_id in related_ids {
            pending.push(async move {
                self.client
                    .get_workitem(context, organization_id, &resource_id)
                    .await
                    .map(|item| (resource_id.clone(), RelatedTask::new(item)))
            });
        }
        let mut resolved = HashMap::new();
        let mut requests = stream::iter(pending).buffer_unordered(CONCURRENCY);
        while let Some((resource_id, item)) = requests.try_next().await? {
            resolved.insert(resource_id, item);
        }

        Ok(TaskRelations {
            work_items: work_item_records
                .into_iter()
                .map(|relation| TaskWorkItemRelation {
                    resolved: resolved.get(&relation.resource_id).cloned(),
                    relation_type: relation.relation_type,
                    resource_type: relation.resource_type,
                    resource_id: relation.resource_id,
                })
                .collect(),
            external: merge_requests
                .into_iter()
                .chain(branches)
                .chain(commits)
                .chain(appstack)
                .map(|relation| TaskExternalRelation {
                    category: relation.category,
                    business_id: relation.business_id,
                    project_id: relation.project_id,
                    relation_record_id: relation.relation_record_id,
                })
                .collect(),
            test_cases: test_cases
                .into_iter()
                .map(|relation| TaskTestcaseRelation {
                    testcase_id: relation.testcase_id,
                    subject: relation.subject,
                    owner_name: relation.owner_name,
                    owner_identifier: relation.owner_identifier,
                    relation_record_id: relation.relation_record_id,
                })
                .collect(),
        })
    }
    pub async fn status_options(
        &self,
        context: &ApiContext,
        args: TaskStatusOptionsArgs,
    ) -> Result<TaskStatusOptions, TaskError> {
        let organization_id = self.resolve_organization_id(context, args.organization_id).await?;
        let work_item =
            self.client.get_workitem(context, organization_id.as_deref(), &args.id).await?;
        let (workflow, _) =
            self.load_type_config(context, organization_id.as_deref(), &work_item).await?;
        let current_id = work_item.status.as_ref().and_then(|status| status.id.as_deref());
        let default_id = workflow.default_status_id.as_deref();

        let statuses = workflow
            .statuses
            .iter()
            .map(|status| StatusOptionView {
                id: status.id.clone(),
                name: workflow_status_name(status).to_owned(),
                display_name: workflow_status_display_name(status).to_owned(),
                name_en: status.name_en.clone().filter(|name| !name.is_empty()),
                is_current: current_id == Some(status.id.as_str()),
                is_default: default_id == Some(status.id.as_str()),
            })
            .collect();

        Ok(TaskStatusOptions {
            work_item_id: work_item.id,
            serial_number: work_item.serial_number,
            subject: work_item.subject,
            workflow_name: workflow.name,
            current_status: status_view(work_item.status),
            default_status_id: workflow.default_status_id,
            statuses,
        })
    }

    pub async fn update_status(
        &self,
        context: &ApiContext,
        args: UpdateTaskStatusArgs,
    ) -> Result<UpdateTaskStatusResult, TaskError> {
        if args.status.trim().is_empty() {
            return Err(TaskError::InvalidInput("status must not be empty".into()));
        }
        let organization_id = self.resolve_organization_id(context, args.organization_id).await?;
        let work_item =
            self.client.get_workitem(context, organization_id.as_deref(), &args.id).await?;
        let (workflow, fields) =
            self.load_type_config(context, organization_id.as_deref(), &work_item).await?;
        let target = resolve_status_candidate(&workflow, args.status.trim())?;
        let body = build_status_update_body(
            &target.id,
            args.problem_cause.as_deref(),
            args.extra.as_ref(),
            &fields,
        )?;
        let written_field_ids: Vec<String> =
            body.keys().filter(|key| key.as_str() != "status").cloned().collect();

        self.client
            .update_workitem_fields(
                context,
                organization_id.as_deref(),
                &args.id,
                &Value::Object(body),
            )
            .await?;

        let updated =
            self.client.get_workitem(context, organization_id.as_deref(), &args.id).await?;
        let current_status = status_view(updated.status);
        let status_applied = current_status.as_ref().and_then(|status| status.id.as_deref())
            == Some(target.id.as_str());
        let written_fields = written_field_ids
            .into_iter()
            .map(|field_id| {
                let custom = updated.custom_field_values.as_ref().and_then(|values| {
                    values.iter().find(|item| item.field_id.as_deref() == Some(field_id.as_str()))
                });
                let value_preview = custom
                    .and_then(|item| item.values.as_ref())
                    .map(|values| {
                        values
                            .iter()
                            .map(|value| {
                                value
                                    .display_value
                                    .as_deref()
                                    .or(value.identifier.as_deref())
                                    .unwrap_or("")
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .map(|text| truncate_chars(&text, 300));
                WrittenFieldView {
                    field_id,
                    field_name: custom.and_then(|item| item.field_name.clone()),
                    value_preview,
                }
            })
            .collect();

        let target_display = workflow_status_display_name(target).to_owned();
        Ok(UpdateTaskStatusResult {
            work_item_id: updated.id,
            serial_number: updated.serial_number,
            previous_status: status_view(work_item.status),
            target_status: TaskStatus {
                id: Some(target.id.clone()),
                name: target.name.clone().or_else(|| Some(target_display.clone())),
                display_name: Some(target_display),
                name_en: target.name_en.clone(),
            },
            current_status,
            status_applied,
            written_fields,
        })
    }

    pub async fn add_comment(
        &self,
        context: &ApiContext,
        args: AddTaskCommentArgs,
    ) -> Result<AddTaskCommentResult, TaskError> {
        let content = args.content.trim();
        if content.is_empty() {
            return Err(TaskError::InvalidInput("comment content must not be empty".into()));
        }
        if content.chars().count() > MAX_COMMENT_CHARS {
            return Err(TaskError::InvalidInput(format!(
                "comment content exceeds {MAX_COMMENT_CHARS} characters"
            )));
        }
        let parent_id = match args.parent_id {
            Some(parent_id) if parent_id.trim().is_empty() => {
                return Err(TaskError::InvalidInput("parentId must not be blank".into()));
            }
            Some(parent_id) => Some(parent_id.trim().to_owned()),
            None => None,
        };
        let organization_id = self.resolve_organization_id(context, args.organization_id).await?;
        let format = args.format.unwrap_or_default();
        let mut body = serde_json::json!({
            "content": content,
            "formatType": format.as_str(),
        });
        if let Some(parent_id) = &parent_id {
            body["parentId"] = Value::String(parent_id.clone());
        }

        let created = self
            .client
            .create_workitem_comment(context, organization_id.as_deref(), &args.id, &body)
            .await
            .map_err(|error| TaskError::Comment(error.to_string()))?;

        Ok(AddTaskCommentResult {
            comment_id: created.id,
            work_item_id: args.id,
            format: format.as_str().to_owned(),
            content: content.to_owned(),
            parent_id,
        })
    }
}

fn apply_files(media: &mut [MediaItem], files: &HashMap<String, WorkItemFile>) {
    for item in media {
        if let Some(file) = item.file_id.as_ref().and_then(|id| files.get(id)) {
            item.apply_file(file);
        }
    }
}

const CONTROLLED_FIELD_IDS: [&str; 2] = ["101586", "101587"];

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum CommentFormat {
    #[default]
    Markdown,
    RichText,
}

impl CommentFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "MARKDOWN",
            Self::RichText => "RICHTEXT",
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusOptionsArgs {
    /// Work item internal ID or serial number, for example HHPX-1779.
    pub id: String,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusOptionView {
    pub id: String,
    pub name: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_en: Option<String>,
    pub is_current: bool,
    pub is_default: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusOptions {
    pub work_item_id: String,
    pub serial_number: Option<String>,
    pub subject: Option<String>,
    pub workflow_name: Option<String>,
    pub current_status: Option<TaskStatus>,
    pub default_status_id: Option<String>,
    pub statuses: Vec<StatusOptionView>,
}

impl RenderMarkdown for TaskStatusOptions {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        StatusOptionsTemplate { options: self }.render()
    }
}

#[derive(Template)]
#[template(path = "task/status_options.md")]
struct StatusOptionsTemplate<'a> {
    options: &'a TaskStatusOptions,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTaskStatusArgs {
    /// Work item internal ID or serial number, for example HHPX-1813.
    pub id: String,
    /// Target workflow status name (for example "产品测试") or status ID from task.status_options.
    pub status: String,
    /// Text for the persistent custom field named "问题原因", submitted together with the status in one PUT.
    #[serde(default)]
    pub problem_cause: Option<String>,
    /// Additional custom fields to write in the same PUT. Keys can be field IDs or exact field names;
    /// list values may be passed as option displayValue or value.
    #[serde(default)]
    pub extra: Option<BTreeMap<String, Value>>,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WrittenFieldView {
    pub field_id: String,
    pub field_name: Option<String>,
    pub value_preview: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTaskStatusResult {
    pub work_item_id: String,
    pub serial_number: Option<String>,
    pub previous_status: Option<TaskStatus>,
    pub target_status: TaskStatus,
    pub current_status: Option<TaskStatus>,
    pub status_applied: bool,
    pub written_fields: Vec<WrittenFieldView>,
}

impl RenderMarkdown for UpdateTaskStatusResult {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        UpdateStatusTemplate { result: self }.render()
    }
}

#[derive(Template)]
#[template(path = "task/update_status.md")]
struct UpdateStatusTemplate<'a> {
    result: &'a UpdateTaskStatusResult,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AddTaskCommentArgs {
    /// Work item internal ID or serial number, for example HHPX-1813.
    pub id: String,
    /// Comment body. Markdown lists, links, and line breaks are supported when format is MARKDOWN.
    pub content: String,
    /// Comment content format. Defaults to MARKDOWN.
    #[serde(default)]
    pub format: Option<CommentFormat>,
    /// Optional parent comment ID from task.get to reply to an existing comment.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AddTaskCommentResult {
    pub comment_id: String,
    pub work_item_id: String,
    pub format: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

impl RenderMarkdown for AddTaskCommentResult {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        AddCommentTemplate { result: self }.render()
    }
}

#[derive(Template)]
#[template(path = "task/add_comment.md")]
struct AddCommentTemplate<'a> {
    result: &'a AddTaskCommentResult,
}

fn workflow_status_name(status: &WorkItemWorkflowStatus) -> &str {
    status.name.as_deref().or(status.display_name.as_deref()).unwrap_or(status.id.as_str())
}

fn workflow_status_display_name(status: &WorkItemWorkflowStatus) -> &str {
    status.display_name.as_deref().or(status.name.as_deref()).unwrap_or(status.id.as_str())
}

fn status_view(status: Option<WorkItemStatus>) -> Option<TaskStatus> {
    status.map(|status| TaskStatus {
        id: status.id,
        name: status.name,
        display_name: status.display_name,
        name_en: status.name_en,
    })
}

fn status_candidates_text(workflow: &WorkItemWorkflow) -> String {
    workflow
        .statuses
        .iter()
        .map(|status| {
            let mut tags = Vec::new();
            if workflow.default_status_id.as_deref() == Some(status.id.as_str()) {
                tags.push("default");
            }
            format!(
                "- {} (id: `{id}`){}",
                workflow_status_display_name(status),
                if tags.is_empty() { String::new() } else { format!(" [{}]", tags.join(", ")) },
                id = status.id
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn resolve_status_candidate<'a>(
    workflow: &'a WorkItemWorkflow,
    query: &str,
) -> Result<&'a WorkItemWorkflowStatus, TaskError> {
    if let Some(exact_id) = workflow.statuses.iter().find(|s| s.id == query) {
        return Ok(exact_id);
    }

    let lower = query.to_lowercase();
    let exact_name: Vec<&WorkItemWorkflowStatus> = workflow
        .statuses
        .iter()
        .filter(|s| s.name.as_deref() == Some(query) || s.display_name.as_deref() == Some(query))
        .collect();
    let insensitive: Vec<&WorkItemWorkflowStatus> = workflow
        .statuses
        .iter()
        .filter(|s| {
            s.name.as_deref().is_some_and(|n| n.to_lowercase() == lower)
                || s.display_name.as_deref().is_some_and(|n| n.to_lowercase() == lower)
                || s.name_en.as_deref().is_some_and(|n| !n.is_empty() && n.to_lowercase() == lower)
        })
        .collect();

    let matches = if exact_name.is_empty() { insensitive } else { exact_name };
    let distinct_ids = matches.iter().map(|s| s.id.as_str()).collect::<BTreeSet<_>>();
    if distinct_ids.len() == 1
        && let Some(found) = matches.first()
    {
        return Ok(*found);
    }

    let reason = if distinct_ids.is_empty() {
        format!("status `{query}` does not match any status in this work item's workflow")
    } else {
        format!("status `{query}` is ambiguous and matches multiple status IDs")
    };
    Err(TaskError::InvalidInput(format!(
        "{reason}. Valid statuses for this workflow are:\n{}",
        status_candidates_text(workflow)
    )))
}

fn build_status_update_body(
    target_status_id: &str,
    problem_cause: Option<&str>,
    extra: Option<&BTreeMap<String, Value>>,
    fields: &[WorkItemFieldConfig],
) -> Result<Map<String, Value>, TaskError> {
    let mut body = Map::new();
    body.insert("status".into(), Value::String(target_status_id.to_owned()));
    let mut cause_field_id = None;

    if let Some(cause) = problem_cause {
        if cause.len() > MAX_TEXT_FIELD_BYTES {
            return Err(TaskError::InvalidInput(format!(
                "problemCause exceeds {MAX_TEXT_FIELD_BYTES} bytes"
            )));
        }
        let field = fields
            .iter()
            .find(|field| field.name.as_deref() == Some(CAUSE_FIELD_NAME))
            .ok_or_else(|| {
                TaskError::InvalidInput(format!(
                    "this work item type does not configure a custom field named \"{CAUSE_FIELD_NAME}\". Custom fields with string-like formats: {}",
                    available_fields_text(fields)
                ))
            })?;
        cause_field_id = Some(field.id.clone());
        body.insert(field.id.clone(), Value::String(cause.to_owned()));
    }

    if let Some(extra) = extra {
        if extra.len() > 30 {
            return Err(TaskError::InvalidInput("extra contains more than 30 fields".into()));
        }
        for (raw_key, raw_value) in extra {
            let key = raw_key.trim();
            let field = find_field(fields, key).ok_or_else(|| {
                TaskError::InvalidInput(format!(
                    "extra field `{key}` was not found on this work item type. Available custom fields: {}",
                    available_fields_text(fields)
                ))
            })?;
            if CONTROLLED_FIELD_IDS.contains(&field.id.as_str())
                || field.format.as_deref() == Some("auto")
            {
                return Err(TaskError::InvalidInput(format!(
                    "field `{}` ({}) is controlled or read-only (such as effort hours) and cannot be written via extra",
                    field.name.as_deref().unwrap_or(key),
                    field.id
                )));
            }
            if cause_field_id.as_deref() == Some(field.id.as_str()) {
                return Err(TaskError::InvalidInput(format!(
                    "extra field `{key}` duplicates problemCause for field `{}`",
                    field.id
                )));
            }
            if body.contains_key(&field.id) {
                return Err(TaskError::InvalidInput(format!(
                    "extra field `{key}` conflicts with another entry mapping to field `{}`",
                    field.id
                )));
            }
            let normalized = normalize_field_value(field, raw_value)?;
            body.insert(field.id.clone(), normalized);
        }
    }

    Ok(body)
}

fn find_field<'a>(fields: &'a [WorkItemFieldConfig], key: &str) -> Option<&'a WorkItemFieldConfig> {
    fields
        .iter()
        .find(|field| field.id == key)
        .or_else(|| fields.iter().find(|field| field.name.as_deref() == Some(key)))
}

fn available_fields_text(fields: &[WorkItemFieldConfig]) -> String {
    let items: Vec<String> = fields
        .iter()
        .filter(|field| {
            !CONTROLLED_FIELD_IDS.contains(&field.id.as_str())
                && field.format.as_deref() != Some("auto")
        })
        .take(40)
        .map(|field| {
            format!(
                "{} (`{}`, {})",
                field.name.as_deref().unwrap_or("unnamed"),
                field.id,
                field.format.as_deref().unwrap_or("unknown")
            )
        })
        .collect();
    if items.is_empty() { "(none)".into() } else { items.join("; ") }
}

fn normalize_field_value(field: &WorkItemFieldConfig, value: &Value) -> Result<Value, TaskError> {
    let label = field.name.as_deref().unwrap_or(field.id.as_str());
    match field.format.as_deref() {
        Some("list") => normalize_list_option(field, value),
        Some("multiList") => {
            let values = match value {
                Value::Array(items) => items.clone(),
                other => vec![other.clone()],
            };
            let normalized = values
                .iter()
                .map(|item| normalize_list_option(field, item))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(normalized))
        }
        Some("text") | Some("input") | Some("int") | Some("float") => {
            scalar_to_string(value).map(Value::String).ok_or_else(|| {
                TaskError::InvalidInput(format!("field `{label}` expects a string or scalar value"))
            })
        }
        _ => match value {
            Value::String(_) | Value::Number(_) | Value::Bool(_) => Ok(value.clone()),
            Value::Array(items) if items.iter().all(|item| scalar_to_string(item).is_some()) => {
                Ok(Value::Array(
                    items.iter().filter_map(scalar_to_string).map(Value::String).collect(),
                ))
            }
            _ => Err(TaskError::InvalidInput(format!(
                "field `{label}` expects a scalar or string-array value"
            ))),
        },
    }
}

fn normalize_list_option(field: &WorkItemFieldConfig, value: &Value) -> Result<Value, TaskError> {
    let label = field.name.as_deref().unwrap_or(field.id.as_str());
    let raw = scalar_to_string(value).ok_or_else(|| {
        TaskError::InvalidInput(format!("field `{label}` expects a string option value"))
    })?;
    if field.options.is_empty() {
        return Ok(Value::String(raw));
    }

    if let Some(option) = field.options.iter().find(|option| option_matches(option, &raw)) {
        return Ok(Value::String(option_submit_value(option).unwrap_or(raw)));
    }

    let choices = field
        .options
        .iter()
        .take(50)
        .map(|option| {
            option.display_value.clone().or_else(|| option_submit_value(option)).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(TaskError::InvalidInput(format!(
        "field `{label}` does not have option `{raw}`. Valid options: {choices}"
    )))
}

fn option_matches(option: &WorkItemFieldOption, raw: &str) -> bool {
    option.value.as_ref().and_then(scalar_to_string).as_deref() == Some(raw)
        || option.id.as_ref().and_then(scalar_to_string).as_deref() == Some(raw)
        || option.display_value.as_deref() == Some(raw)
        || option.value_en.as_deref() == Some(raw)
}

fn option_submit_value(option: &WorkItemFieldOption) -> Option<String> {
    option
        .value
        .as_ref()
        .and_then(scalar_to_string)
        .or_else(|| option.id.as_ref().and_then(scalar_to_string))
        .or_else(|| option.display_value.clone())
}

fn scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(boolean) => Some(boolean.to_string()),
        _ => None,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect::<String>() + "…"
}

#[derive(Debug, Error)]
pub enum TaskError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("organizationId is required when the current user has no last-used organization")]
    MissingOrganization,
    #[error("media error: {0}")]
    Media(String),
    #[error("the work item contains more than {MAX_MEDIA} media items")]
    TooManyMedia,
    #[error("the work item has more than {MAX_RELATED_WORKITEMS} distinct related work items")]
    TooManyRelations,
    #[error("work item response is missing project (space) or work item type information")]
    MissingWorkItemScope,
    #[error("{0}")]
    InvalidInput(String),
    #[error(
        "comment request failed and was not retried to avoid duplicate comments; call task.get to check whether it was already created: {0}"
    )]
    Comment(String),
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskGetArgs {
    /// Work item internal ID or serial number, for example HHPX-1779.
    pub id: String,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
    /// Include work item, external resource, and testcase relations. Defaults to true.
    #[serde(default = "default_true")]
    pub include_relations: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub task: TaskSummary,
    pub description: RichTextView,
    pub comments: Vec<CommentView>,
    pub attachments: Vec<AttachmentView>,
    pub relations: TaskRelations,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskSummary {
    pub id: String,
    pub serial_number: Option<String>,
    pub subject: Option<String>,
    pub status: Option<TaskStatus>,
    pub status_stage_id: Option<String>,
    pub logical_status: Option<String>,
    pub category_id: Option<String>,
    pub workitem_type: Option<EntityRef>,
    pub space: Option<EntityRef>,
    pub assigned_to: Option<EntityRef>,
    pub creator: Option<EntityRef>,
    pub modifier: Option<EntityRef>,
    pub sprint: Option<EntityRef>,
    pub labels: Vec<TaskLabel>,
    pub participants: Vec<EntityRef>,
    pub trackers: Vec<EntityRef>,
    pub verifier: Option<EntityRef>,
    pub versions: Vec<EntityRef>,
    pub parent_id: Option<String>,
    pub custom_fields: Vec<TaskCustomField>,
    pub gmt_create: Option<Value>,
    pub gmt_modified: Option<Value>,
    pub update_status_at: Option<Value>,
}

impl TaskSummary {
    fn new(item: WorkItem) -> Self {
        Self {
            id: item.id,
            serial_number: item.serial_number,
            subject: item.subject,
            status: item.status.map(|status| TaskStatus {
                id: status.id,
                name: status.name,
                display_name: status.display_name,
                name_en: status.name_en,
            }),
            status_stage_id: item.status_stage_id,
            logical_status: item.logical_status,
            category_id: item.category_id,
            workitem_type: item.workitem_type.map(named),
            space: item.space.map(named),
            assigned_to: item.assigned_to.map(entity),
            creator: item.creator.map(entity),
            modifier: item.modifier.map(entity),
            sprint: item.sprint.map(named),
            labels: item
                .labels
                .unwrap_or_default()
                .into_iter()
                .map(|label| TaskLabel { id: label.id, name: label.name, color: label.color })
                .collect(),
            participants: item.participants.unwrap_or_default().into_iter().map(entity).collect(),
            trackers: item.trackers.unwrap_or_default().into_iter().map(entity).collect(),
            verifier: item.verifier.map(entity),
            versions: item.versions.unwrap_or_default().into_iter().map(named).collect(),
            parent_id: item.parent_id,
            custom_fields: item
                .custom_field_values
                .unwrap_or_default()
                .into_iter()
                .map(|field| TaskCustomField {
                    field_id: field.field_id,
                    field_name: field.field_name,
                    field_format: field.field_format,
                    values: field
                        .values
                        .unwrap_or_default()
                        .into_iter()
                        .map(|value| TaskFieldValue {
                            display_value: value.display_value,
                            identifier: value.identifier,
                        })
                        .collect(),
                })
                .collect(),
            gmt_create: item.gmt_create,
            gmt_modified: item.gmt_modified,
            update_status_at: item.update_status_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    pub id: Option<String>,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub name_en: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EntityRef {
    pub id: Option<String>,
    pub name: Option<String>,
}

fn entity(user: WorkItemUser) -> EntityRef {
    EntityRef { id: user.id, name: user.name }
}

fn named(item: WorkItemNamedItem) -> EntityRef {
    EntityRef { id: item.id, name: item.name }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskLabel {
    pub id: Option<String>,
    pub name: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskCustomField {
    pub field_id: Option<String>,
    pub field_name: Option<String>,
    pub field_format: Option<String>,
    pub values: Vec<TaskFieldValue>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskFieldValue {
    pub display_value: Option<String>,
    pub identifier: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommentView {
    pub id: String,
    pub parent_id: Option<String>,
    pub top: Option<bool>,
    pub user: Option<EntityRef>,
    pub gmt_create: Option<Value>,
    pub content: RichTextView,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentView {
    pub id: String,
    pub creator: Option<EntityRef>,
    pub gmt_create: Option<Value>,
    pub media: MediaItem,
}

#[derive(Debug, Default, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskRelations {
    pub work_items: Vec<TaskWorkItemRelation>,
    pub external: Vec<TaskExternalRelation>,
    pub test_cases: Vec<TaskTestcaseRelation>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorkItemRelation {
    pub relation_type: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: String,
    pub resolved: Option<RelatedTask>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelatedTask {
    pub id: String,
    pub serial_number: Option<String>,
    pub subject: Option<String>,
    pub status: Option<TaskStatus>,
}

impl RelatedTask {
    fn new(item: WorkItem) -> Self {
        Self {
            id: item.id,
            serial_number: item.serial_number,
            subject: item.subject,
            status: item.status.map(|status| TaskStatus {
                id: status.id,
                name: status.name,
                display_name: status.display_name,
                name_en: status.name_en,
            }),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskExternalRelation {
    pub category: Option<String>,
    pub business_id: String,
    pub project_id: Option<String>,
    pub relation_record_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskTestcaseRelation {
    pub testcase_id: String,
    pub subject: Option<String>,
    pub owner_name: Option<String>,
    pub owner_identifier: Option<String>,
    pub relation_record_id: Option<String>,
}

impl RenderMarkdown for TaskDetail {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        TaskDetailTemplate { detail: self }.render()
    }
}

#[derive(Template)]
#[template(path = "task/get.md")]
struct TaskDetailTemplate<'a> {
    detail: &'a TaskDetail,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_workflow_status_by_id_name_and_name_en() {
        let workflow = sample_workflow();
        assert_eq!(
            resolve_status_candidate(&workflow, "9cfcb99b69cabce9181f7b80cd").unwrap().id,
            "9cfcb99b69cabce9181f7b80cd"
        );
        assert_eq!(
            resolve_status_candidate(&workflow, "产品测试").unwrap().id,
            "9cfcb99b69cabce9181f7b80cd"
        );
        assert_eq!(resolve_status_candidate(&workflow, "canceled").unwrap().id, "141230");
        let unknown = resolve_status_candidate(&workflow, "不存在的状态").unwrap_err().to_string();
        assert!(unknown.contains("产品测试") && unknown.contains("9cfcb99b69cabce9181f7b80cd"));
        assert!(resolve_status_candidate(&workflow, "同名").is_err());
    }

    #[test]
    fn status_update_body_combines_cause_and_extra_with_option_mapping() {
        let fields = sample_fields();
        let mut extra = BTreeMap::new();
        extra.insert("不修复理由".to_owned(), Value::String("无法重现".into()));
        extra.insert("seriousLevel".to_owned(), Value::String("一般".into()));

        let body = build_status_update_body(
            "9cfcb99b69cabce9181f7b80cd",
            Some("统计口径拆分错误导致"),
            Some(&extra),
            &fields,
        )
        .unwrap();
        assert_eq!(body.get("status"), Some(&Value::String("9cfcb99b69cabce9181f7b80cd".into())));
        assert_eq!(
            body.get("c0fb253be4b31d2596afc001bb"),
            Some(&Value::String("统计口径拆分错误导致".into()))
        );
        assert_eq!(body.get("6cca899b2bb52c17cda170efee"), Some(&Value::String("无法重现".into())));
        assert_eq!(body.get("seriousLevel"), Some(&Value::String("sev-3".into())));
    }

    #[test]
    fn status_update_body_rejects_conflicts_controlled_fields_and_bad_options() {
        let fields = sample_fields();
        let mut extra = BTreeMap::new();
        extra.insert("问题原因".to_owned(), Value::String("重复字段".into()));
        assert!(build_status_update_body("s1", Some("原因"), Some(&extra), &fields).is_err());

        extra.clear();
        extra.insert("101587".to_owned(), Value::String("2".into()));
        assert!(build_status_update_body("s1", None, Some(&extra), &fields).is_err());

        extra.clear();
        extra.insert("不修复理由".to_owned(), Value::String("不存在选项".into()));
        let err =
            build_status_update_body("s1", None, Some(&extra), &fields).unwrap_err().to_string();
        assert!(err.contains("无法重现") && err.contains("重复的缺陷"));
    }

    #[test]
    fn multi_list_values_map_each_option() {
        let mut field = WorkItemFieldConfig {
            id: "multi1".into(),
            name: Some("多选标签".into()),
            format: Some("multiList".into()),
            field_type: Some("CustomField".into()),
            options: vec![
                WorkItemFieldOption {
                    id: Some(Value::String("a-id".into())),
                    value: Some(Value::String("a-value".into())),
                    display_value: Some("甲".into()),
                    value_en: None,
                },
                WorkItemFieldOption {
                    id: None,
                    value: Some(Value::String("b-value".into())),
                    display_value: Some("乙".into()),
                    value_en: None,
                },
            ],
            required: None,
            show_when_create: None,
        };
        let normalized =
            normalize_field_value(&field, &serde_json::json!(["甲", "b-value"])).unwrap();
        assert_eq!(normalized, serde_json::json!(["a-value", "b-value"]));
        field.format = Some("text".into());
        assert!(normalize_field_value(&field, &serde_json::json!({"bad": 1})).is_err());
    }

    fn sample_workflow() -> WorkItemWorkflow {
        WorkItemWorkflow {
            default_status_id: Some("s-default".into()),
            id: Some("wf1".into()),
            name: Some("缺陷工作流".into()),
            statuses: vec![
                WorkItemWorkflowStatus {
                    id: "s-default".into(),
                    name: Some("产品bug".into()),
                    display_name: Some("产品bug".into()),
                    name_en: Some("Bug".into()),
                },
                WorkItemWorkflowStatus {
                    id: "9cfcb99b69cabce9181f7b80cd".into(),
                    name: Some("产品测试".into()),
                    display_name: Some("产品测试".into()),
                    name_en: Some("Testing".into()),
                },
                WorkItemWorkflowStatus {
                    id: "141230".into(),
                    name: Some("已取消".into()),
                    display_name: Some("已取消".into()),
                    name_en: Some("Canceled".into()),
                },
                WorkItemWorkflowStatus {
                    id: "dup-1".into(),
                    name: Some("同名".into()),
                    display_name: Some("同名".into()),
                    name_en: None,
                },
                WorkItemWorkflowStatus {
                    id: "dup-2".into(),
                    name: Some("同名".into()),
                    display_name: Some("同名".into()),
                    name_en: None,
                },
            ],
        }
    }

    fn sample_fields() -> Vec<WorkItemFieldConfig> {
        vec![
            WorkItemFieldConfig {
                id: "c0fb253be4b31d2596afc001bb".into(),
                name: Some("问题原因".into()),
                format: Some("text".into()),
                field_type: Some("CustomField".into()),
                options: vec![],
                required: Some(false),
                show_when_create: Some(true),
            },
            WorkItemFieldConfig {
                id: "6cca899b2bb52c17cda170efee".into(),
                name: Some("不修复理由".into()),
                format: Some("list".into()),
                field_type: Some("SystemCustomField".into()),
                options: vec![
                    WorkItemFieldOption {
                        id: Some(Value::String("重复的缺陷".into())),
                        value: Some(Value::String("重复的缺陷".into())),
                        display_value: Some("重复的缺陷".into()),
                        value_en: None,
                    },
                    WorkItemFieldOption {
                        id: Some(Value::String("无法重现".into())),
                        value: Some(Value::String("无法重现".into())),
                        display_value: Some("无法重现".into()),
                        value_en: None,
                    },
                ],
                required: Some(false),
                show_when_create: Some(true),
            },
            WorkItemFieldConfig {
                id: "seriousLevel".into(),
                name: Some("严重程度".into()),
                format: Some("list".into()),
                field_type: Some("SystemCustomField".into()),
                options: vec![WorkItemFieldOption {
                    id: Some(Value::String("sev-3".into())),
                    value: Some(Value::String("sev-3".into())),
                    display_value: Some("一般".into()),
                    value_en: None,
                }],
                required: Some(true),
                show_when_create: Some(true),
            },
            WorkItemFieldConfig {
                id: "101587".into(),
                name: Some("实际工时".into()),
                format: Some("float".into()),
                field_type: Some("SystemCustomField".into()),
                options: vec![],
                required: None,
                show_when_create: None,
            },
        ]
    }
}
