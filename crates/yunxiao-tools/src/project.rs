use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use askama::Template;
use asyncband::rwlock::RwLock;
use futures::{StreamExt, TryStreamExt, stream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use yunxiao_client::{ApiContext, ApiSite, ClientError, WorkItemCountScope, YunxiaoClient};

use crate::{Pagination, RenderMarkdown, ResponseFormat, UserSummary};

const MAX_CONCURRENT_PROJECT_STATS: usize = 4;
const CATEGORY_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct ProjectTools {
    client: YunxiaoClient,
    category_cache: Arc<RwLock<HashMap<String, CachedCategories>>>,
}

impl ProjectTools {
    pub fn new(client: YunxiaoClient) -> Self {
        Self { client, category_cache: Arc::new(RwLock::new(HashMap::new())) }
    }

    pub async fn overview(
        &self,
        context: &ApiContext,
        args: ProjectOverviewArgs,
    ) -> Result<ProjectOverview, ProjectError> {
        args.validate()?;
        let detailed = args.format.is_detailed();
        let needs_user =
            detailed || (context.site().is_central() && args.organization_id.is_none());
        let current_user =
            if needs_user { Some(self.client.current_user(context).await?) } else { None };
        let organization_id = if context.site().is_central() {
            args.organization_id
                .as_deref()
                .or(current_user.as_ref().and_then(|user| user.last_organization.as_deref()))
                .map(str::to_owned)
        } else {
            None
        };
        if context.site().is_central() && organization_id.is_none() {
            return Err(ProjectError::MissingOrganization);
        }

        let (project_page, categories) = if detailed {
            let (project_page, categories) = tokio::try_join!(
                async {
                    self.client
                        .search_projects(
                            context,
                            organization_id.as_deref(),
                            args.name.as_deref(),
                            args.pagination.page,
                            args.pagination.per_page,
                        )
                        .await
                        .map_err(ProjectError::from)
                },
                self.categories(context, organization_id.as_deref()),
            )?;
            (project_page, categories)
        } else {
            (
                self.client
                    .search_projects(
                        context,
                        organization_id.as_deref(),
                        args.name.as_deref(),
                        args.pagination.page,
                        args.pagination.per_page,
                    )
                    .await?,
                Vec::new(),
            )
        };

        let mut project_stats = Vec::new();
        project_stats.resize_with(project_page.projects.len(), || None);
        if detailed && !project_page.projects.is_empty() {
            let user = current_user.as_ref().ok_or(ProjectError::MissingOrganization)?;
            let mut pending = Vec::with_capacity(project_page.projects.len());
            for (index, project) in project_page.projects.iter().enumerate() {
                let organization_id = organization_id.clone();
                let categories = categories.clone();
                let project_id = project.id.clone();
                let user_id = user.id.clone();
                pending.push(async move {
                    let (assigned, created) = tokio::try_join!(
                        self.client.count_workitems(
                            context,
                            organization_id.as_deref(),
                            &project_id,
                            &categories,
                            &user_id,
                            WorkItemCountScope::Assigned,
                        ),
                        self.client.count_workitems(
                            context,
                            organization_id.as_deref(),
                            &project_id,
                            &categories,
                            &user_id,
                            WorkItemCountScope::Created,
                        )
                    )?;
                    Ok::<_, ClientError>((
                        index,
                        ProjectStats { assigned_work_items: assigned, created_work_items: created },
                    ))
                });
            }
            let mut requests = stream::iter(pending).buffer_unordered(MAX_CONCURRENT_PROJECT_STATS);

            while let Some((index, stats)) = requests.try_next().await? {
                project_stats[index] = Some(stats);
            }
        }

        let projects = project_page
            .projects
            .into_iter()
            .zip(project_stats)
            .map(|(project, stats)| ProjectSummary {
                id: project.id,
                name: project.name,
                custom_code: project.custom_code,
                status: project
                    .status
                    .map(|status| StatusSummary { id: status.id, name: status.name }),
                creator: if detailed {
                    project
                        .creator
                        .map(|creator| UserSummary { id: creator.id, name: creator.name })
                } else {
                    None
                },
                logical_status: if detailed { project.logical_status } else { None },
                stats,
            })
            .collect();

        Ok(ProjectOverview {
            format: args.format,
            pagination: PageInfo::new(
                args.pagination.page,
                args.pagination.per_page,
                project_page.total,
            ),
            current_user: if detailed {
                current_user.map(|user| UserSummary { id: user.id, name: user.name })
            } else {
                None
            },
            projects,
        })
    }

    async fn categories(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
    ) -> Result<Vec<String>, ProjectError> {
        let key = category_cache_key(context.site(), organization_id)?;
        {
            let cache = self.category_cache.read().await;
            if let Some(entry) = cache.get(&key)
                && entry.expires_at > Instant::now()
            {
                return Ok(entry.categories.clone());
            }
        }

        let categories = self.client.list_workitem_categories(context, organization_id).await?;
        if categories.is_empty() {
            return Err(ProjectError::NoWorkItemCategories);
        }

        self.category_cache.write().await.insert(
            key,
            CachedCategories {
                categories: categories.clone(),
                expires_at: Instant::now() + CATEGORY_CACHE_TTL,
            },
        );
        Ok(categories)
    }
}

fn category_cache_key(
    site: &ApiSite,
    organization_id: Option<&str>,
) -> Result<String, ProjectError> {
    match site {
        ApiSite::Central => {
            Ok(format!("central:{}", organization_id.ok_or(ProjectError::MissingOrganization)?))
        }
        ApiSite::Region { organization } => Ok(format!("region:{organization}")),
    }
}

struct CachedCategories {
    categories: Vec<String>,
    expires_at: Instant,
}

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("pagination.page must be at least 1")]
    InvalidPage,
    #[error("pagination.perPage must be between 1 and 200")]
    InvalidPageSize,
    #[error("detailed format supports at most 10 projects per page")]
    DetailedPageSize,
    #[error("organizationId is required when the current user has no last-used organization")]
    MissingOrganization,
    #[error("the organization has no discoverable work item categories")]
    NoWorkItemCategories,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOverviewArgs {
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    /// Ignored for Region editions.
    #[serde(default)]
    pub organization_id: Option<String>,

    /// Optional project name substring. This does not search the project custom code.
    #[serde(default)]
    pub name: Option<String>,

    /// Page window. Defaults to page 1 with 10 projects per page.
    #[serde(default, flatten)]
    pub pagination: Pagination,

    /// `concise` returns only the project list; `detailed` adds current-user statistics.
    #[serde(default)]
    pub format: ResponseFormat,
}

impl ProjectOverviewArgs {
    fn validate(&self) -> Result<(), ProjectError> {
        if self.pagination.page == 0 {
            return Err(ProjectError::InvalidPage);
        }
        if self.pagination.per_page == 0 || self.pagination.per_page > 200 {
            return Err(ProjectError::InvalidPageSize);
        }
        if self.format.is_detailed() && self.pagination.per_page > 10 {
            return Err(ProjectError::DetailedPageSize);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOverview {
    pub format: ResponseFormat,
    pub pagination: PageInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_user: Option<UserSummary>,
    pub projects: Vec<ProjectSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    /// 1-based page number used for this result.
    pub page: u32,
    /// Requested page size.
    pub per_page: u32,
    /// Total matching projects across all pages.
    pub total: u64,
    /// Computed from total and perPage, with a minimum of 1.
    pub total_pages: u64,
    pub has_next: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page: Option<u32>,
}

impl PageInfo {
    fn new(page: u32, per_page: u32, total: u64) -> Self {
        let total_pages = total.div_ceil(u64::from(per_page)).max(1);
        let has_next = u64::from(page) < total_pages;
        Self {
            page,
            per_page,
            total,
            total_pages,
            has_next,
            next_page: has_next.then(|| page.saturating_add(1)),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<UserSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<ProjectStats>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StatusSummary {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStats {
    /// Non-archived work items assigned to the current user across all discovered categories.
    pub assigned_work_items: u64,
    /// Non-archived work items created by the current user across all discovered categories.
    pub created_work_items: u64,
}

impl RenderMarkdown for ProjectOverview {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        ProjectOverviewTemplate { overview: self, detailed: self.format.is_detailed() }.render()
    }
}

#[derive(Template)]
#[template(path = "project/overview.md")]
struct ProjectOverviewTemplate<'a> {
    overview: &'a ProjectOverview,
    detailed: bool,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn overview(format: ResponseFormat) -> ProjectOverview {
        ProjectOverview {
            format,
            pagination: PageInfo::new(1, 10, 8),
            current_user: format
                .is_detailed()
                .then(|| UserSummary { id: "user-id".into(), name: "Current User".into() }),
            projects: vec![ProjectSummary {
                id: "project-id".into(),
                name: "Example Project".into(),
                custom_code: Some("DEMO".into()),
                status: Some(StatusSummary { id: "status-id".into(), name: "Active".into() }),
                creator: None,
                logical_status: None,
                stats: format
                    .is_detailed()
                    .then_some(ProjectStats { assigned_work_items: 3, created_work_items: 2 }),
            }],
        }
    }

    #[test]
    fn input_defaults_and_accepts_flattened_pagination() {
        let args: ProjectOverviewArgs = serde_json::from_value(json!({})).expect("defaults");
        assert_eq!(args.pagination.page, 1);
        assert_eq!(args.pagination.per_page, 10);
        assert_eq!(args.format, ResponseFormat::Concise);

        let args: ProjectOverviewArgs = serde_json::from_value(json!({
            "page": 2,
            "perPage": 20,
            "unknown": true
        }))
        .expect("flattened pagination and unknown fields are accepted");
        assert_eq!(args.pagination.page, 2);
        assert_eq!(args.pagination.per_page, 20);
        assert!(serde_json::from_value::<ProjectOverviewArgs>(json!({"format": "full"})).is_err());
    }

    #[test]
    fn validates_page_size_for_each_format() {
        let mut args: ProjectOverviewArgs = serde_json::from_value(json!({
            "page": 0,
            "perPage": 0
        }))
        .expect("deserialize");
        assert!(matches!(args.validate(), Err(ProjectError::InvalidPage)));

        args.pagination.page = 1;
        assert!(matches!(args.validate(), Err(ProjectError::InvalidPageSize)));

        args.pagination.per_page = 11;
        args.format = ResponseFormat::Detailed;
        assert!(matches!(args.validate(), Err(ProjectError::DetailedPageSize)));
        args.format = ResponseFormat::Concise;
        assert!(args.validate().is_ok());
    }

    #[test]
    fn computes_page_info_without_trusting_upstream_next_page() {
        let page = PageInfo::new(2, 10, 21);
        assert_eq!(page.total_pages, 3);
        assert!(page.has_next);
        assert_eq!(page.next_page, Some(3));

        let last = PageInfo::new(3, 10, 21);
        assert!(!last.has_next);
        assert_eq!(last.next_page, None);

        let empty = PageInfo::new(1, 10, 0);
        assert_eq!(empty.total_pages, 1);
        assert!(!empty.has_next);
    }

    #[test]
    fn concise_template_returns_only_the_project_list() {
        let markdown = overview(ResponseFormat::Concise).render_markdown().expect("render");
        assert_eq!(
            markdown,
            "## Projects\n\n- **DEMO** Example Project (`project-id`) | Status: Active"
        );
    }

    #[test]
    fn detailed_template_adds_summary_and_stats() {
        let markdown = overview(ResponseFormat::Detailed).render_markdown().expect("render");
        assert_eq!(
            markdown,
            "## Projects\n\nTotal 8 projects (Page 1/1)\n\n- **DEMO** Example Project (`project-id`) | Status: Active | Assigned: 3, Created: 2"
        );
    }
}
