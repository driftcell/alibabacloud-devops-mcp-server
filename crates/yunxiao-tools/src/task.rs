use std::collections::{BTreeSet, HashMap};

use askama::Template;
use futures::{StreamExt, TryStreamExt, stream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use yunxiao_client::{
    ApiContext, ClientError, ExternalRelationCategory, OssClient, OssError, WorkItem, WorkItemFile,
    WorkItemNamedItem, WorkItemRelationType, WorkItemUser, YunxiaoClient,
};

use crate::{ImageMode, MediaItem, RenderMarkdown, RichTextView, finalize_text, parse_rich_text};

const CONCURRENCY: usize = 4;
const MAX_MEDIA: usize = 20;
const MAX_DOWNLOAD_BYTES: usize = 20 * 1024 * 1024;
const MAX_RELATED_WORKITEMS: usize = 20;

#[derive(Clone)]
pub struct TaskTools {
    client: YunxiaoClient,
    oss: OssClient,
}

impl TaskTools {
    pub fn new(client: YunxiaoClient) -> Result<Self, TaskError> {
        Ok(Self { client, oss: OssClient::new().map_err(OssError::Request)? })
    }

    pub async fn get(
        &self,
        context: &ApiContext,
        args: TaskGetArgs,
    ) -> Result<TaskDetail, TaskError> {
        let organization_id = if context.site().is_central() {
            match args.organization_id {
                Some(organization_id) => Some(organization_id),
                None => Some(
                    self.client
                        .current_user(context)
                        .await?
                        .last_organization
                        .ok_or(TaskError::MissingOrganization)?,
                ),
            }
        } else {
            None
        };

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
        description.text = finalize_text(&description.text, &description.media, args.image_mode)
            .map_err(TaskError::Media)?;
        for comment in &mut comments {
            comment.content.text =
                finalize_text(&comment.content.text, &comment.content.media, args.image_mode)
                    .map_err(TaskError::Media)?;
        }

        if args.image_mode == ImageMode::Mcp {
            self.download_media(&mut description.media).await?;
            for comment in &mut comments {
                self.download_media(&mut comment.content.media).await?;
            }
            for attachment in &mut attachments {
                if attachment.media.is_image {
                    self.download_media(std::slice::from_mut(&mut attachment.media)).await?;
                }
            }
        }

        Ok(TaskDetail {
            task: TaskSummary::new(work_item),
            image_mode: args.image_mode,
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

    async fn download_media(&self, media: &mut [MediaItem]) -> Result<(), TaskError> {
        if media.len() > MAX_MEDIA {
            return Err(TaskError::TooManyMedia);
        }
        let mut pending = Vec::new();
        for (index, item) in media.iter().enumerate().filter(|(_, item)| item.is_image) {
            let url = item
                .url
                .clone()
                .ok_or_else(|| TaskError::Media(format!("{} has no OSS URL", item.marker)))?;
            pending.push(
                async move { self.oss.download_image(&url).await.map(|image| (index, image)) },
            );
        }

        let mut total_bytes = 0_usize;
        let mut requests = stream::iter(pending).buffer_unordered(CONCURRENCY);
        while let Some((index, image)) = requests.try_next().await? {
            total_bytes = total_bytes.saturating_add(image.bytes.len());
            if total_bytes > MAX_DOWNLOAD_BYTES {
                return Err(TaskError::TooManyDownloadBytes);
            }
            media[index].downloaded = Some(image);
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
}

fn apply_files(media: &mut [MediaItem], files: &HashMap<String, WorkItemFile>) {
    for item in media {
        if let Some(file) = item.file_id.as_ref().and_then(|id| files.get(id)) {
            item.apply_file(file);
        }
    }
}

#[derive(Debug, Error)]
pub enum TaskError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Oss(#[from] OssError),
    #[error("organizationId is required when the current user has no last-used organization")]
    MissingOrganization,
    #[error("media error: {0}")]
    Media(String),
    #[error("the work item contains more than {MAX_MEDIA} media items")]
    TooManyMedia,
    #[error("downloaded images exceed the 20 MiB total limit")]
    TooManyDownloadBytes,
    #[error("the work item has more than {MAX_RELATED_WORKITEMS} distinct related work items")]
    TooManyRelations,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskGetArgs {
    /// Work item internal ID or serial number, for example HHPX-1779.
    pub id: String,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
    /// `url` embeds pre-signed OSS URLs; `mcp` downloads images and returns MCP image content.
    #[serde(default)]
    pub image_mode: ImageMode,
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
    pub image_mode: ImageMode,
    pub description: RichTextView,
    pub comments: Vec<CommentView>,
    pub attachments: Vec<AttachmentView>,
    pub relations: TaskRelations,
}

impl TaskDetail {
    pub fn media_mut(&mut self) -> impl Iterator<Item = &mut MediaItem> {
        let comments = &mut self.comments;
        let attachments = &mut self.attachments;
        self.description
            .media
            .iter_mut()
            .chain(comments.iter_mut().flat_map(|comment| comment.content.media.iter_mut()))
            .chain(attachments.iter_mut().map(|attachment| &mut attachment.media))
    }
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
        TaskDetailTemplate { detail: self, mcp: self.image_mode == ImageMode::Mcp }.render()
    }
}

#[derive(Template)]
#[template(path = "task/get.md")]
struct TaskDetailTemplate<'a> {
    detail: &'a TaskDetail,
    mcp: bool,
}
