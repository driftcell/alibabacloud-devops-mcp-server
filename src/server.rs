use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rmcp::{
    RoleServer, ServerHandler,
    handler::server::{tool::schema_for_output, wrapper::Parameters},
    model::{CallToolResult, ContentBlock},
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::Serialize;
use yunxiao_client::ApiContext;
use yunxiao_tools::{
    AboutMe, EffortMonthly, EffortMonthlyArgs, EffortTools, PlatformTools, ProjectOverview,
    ProjectOverviewArgs, ProjectTools, RenderMarkdown, TaskDetail, TaskGetArgs, TaskTools,
};

#[derive(Clone)]
pub struct YunxiaoServer {
    platform: PlatformTools,
    project: ProjectTools,
    task: TaskTools,
    effort: EffortTools,
}

#[tool_router]
impl YunxiaoServer {
    pub fn new(
        platform: PlatformTools,
        project: ProjectTools,
        task: TaskTools,
        effort: EffortTools,
    ) -> Self {
        Self { platform, project, task, effort }
    }

    /// Return the current user and organization context.
    ///
    /// Central edition includes all joined organizations; Region edition includes only the user
    /// and last-used organization ID.
    #[tool(
        name = "platform.about_me",
        title = "About me",
        output_schema = schema_for_output::<AboutMe>(),
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
    )]
    async fn about_me(&self, context: RequestContext<RoleServer>) -> CallToolResult {
        let result = async {
            let context = api_context(&context)?;
            let about_me =
                self.platform.about_me(&context).await.map_err(|error| error.to_string())?;
            tool_result(&about_me)
        }
        .await;
        into_call_result("platform.about_me", result)
    }

    /// List Yunxiao projects with pagination.
    ///
    /// The default `concise` format returns only the project list. The `detailed` format also
    /// returns the total project count and per-project counts of non-archived work items assigned
    /// to or created by the current user. Detailed format is limited to 10 projects per page.
    #[tool(
        name = "project.overview",
        title = "Project overview",
        output_schema = schema_for_output::<ProjectOverview>(),
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
    )]
    async fn project_overview(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(args): Parameters<ProjectOverviewArgs>,
    ) -> CallToolResult {
        let result = async {
            let context = api_context(&context)?;
            let overview =
                self.project.overview(&context, args).await.map_err(|error| error.to_string())?;
            tool_result(&overview)
        }
        .await;
        into_call_result("project.overview", result)
    }

    /// Return a work item with its description, comments, attachments, and related resources.
    ///
    /// The `id` accepts an internal work item ID or a serial number such as HHPX-1779. Relations
    /// are included by default. Images use pre-signed OSS URLs unless `imageMode` is `mcp`, which
    /// downloads them and returns native MCP image content blocks.
    #[tool(
        name = "task.get",
        title = "Get work item",
        output_schema = schema_for_output::<TaskDetail>(),
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
    )]
    async fn task_get(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(args): Parameters<TaskGetArgs>,
    ) -> CallToolResult {
        let result = async {
            let context = api_context(&context)?;
            let mut detail =
                self.task.get(&context, args).await.map_err(|error| error.to_string())?;
            task_result(&mut detail)
        }
        .await;
        into_call_result("task.get", result)
    }

    /// Return the current user's actual effort for a calendar month.
    ///
    /// The month uses Asia/Shanghai dates and defaults to the current month. The current month is
    /// reported through today; past months cover the full month. `concise` returns daily totals,
    /// while `detailed` also includes records with work item serial numbers and subjects.
    #[tool(
        name = "effort.monthly",
        title = "Monthly effort",
        output_schema = schema_for_output::<EffortMonthly>(),
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
    )]
    async fn effort_monthly(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(args): Parameters<EffortMonthlyArgs>,
    ) -> CallToolResult {
        let result = async {
            let context = api_context(&context)?;
            let report =
                self.effort.monthly(&context, args).await.map_err(|error| error.to_string())?;
            tool_result(&report)
        }
        .await;
        into_call_result("effort.monthly", result)
    }
}

fn api_context(context: &RequestContext<RoleServer>) -> Result<ApiContext, String> {
    context
        .extensions
        .get::<http::request::Parts>()
        .ok_or_else(|| "missing HTTP request context".to_owned())?
        .extensions
        .get::<ApiContext>()
        .cloned()
        .ok_or_else(|| "missing authenticated API context".to_owned())
}

fn tool_result<T>(value: &T) -> Result<CallToolResult, String>
where
    T: RenderMarkdown + Serialize,
{
    let markdown =
        value.render_markdown().map_err(|error| format!("failed to render Markdown: {error}"))?;
    let structured = serde_json::to_value(value)
        .map_err(|error| format!("failed to serialize structured content: {error}"))?;
    let mut result = CallToolResult::success(vec![ContentBlock::text(markdown)]);
    result.structured_content = Some(structured);
    Ok(result)
}

fn task_result(detail: &mut TaskDetail) -> Result<CallToolResult, String> {
    let markdown =
        detail.render_markdown().map_err(|error| format!("failed to render Markdown: {error}"))?;
    let mut blocks = Vec::new();
    let mut remaining = markdown.as_str();

    for media in detail.media_mut().filter(|media| media.downloaded.is_some()) {
        let marker = media.marker.clone();
        let position =
            remaining.find(&marker).ok_or_else(|| format!("missing media marker {marker}"))?;
        let end = position + marker.len();
        blocks.push(ContentBlock::text(&remaining[..end]));
        let image =
            media.downloaded.take().ok_or_else(|| format!("missing downloaded image {marker}"))?;
        blocks.push(ContentBlock::image(BASE64.encode(image.bytes), image.mime_type));
        media.content_block_index = Some(blocks.len() - 1);
        remaining = &remaining[end..];
    }

    if blocks.is_empty() {
        blocks.push(ContentBlock::text(markdown));
    } else if !remaining.is_empty() {
        blocks.push(ContentBlock::text(remaining));
    }
    let structured = serde_json::to_value(detail)
        .map_err(|error| format!("failed to serialize structured content: {error}"))?;
    let mut result = CallToolResult::success(blocks);
    result.structured_content = Some(structured);
    Ok(result)
}

fn into_call_result(tool_name: &str, result: Result<CallToolResult, String>) -> CallToolResult {
    result.unwrap_or_else(|message| {
        CallToolResult::error(vec![ContentBlock::text(format!("{tool_name} failed: {message}"))])
    })
}

#[tool_handler(name = "yunxiao-mcp-server")]
impl ServerHandler for YunxiaoServer {}
