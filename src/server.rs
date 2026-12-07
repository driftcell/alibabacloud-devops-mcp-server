use std::sync::Arc;

use rmcp::{
    RoleServer, ServerHandler,
    handler::server::{tool::schema_for_output, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, JsonObject},
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::Serialize;
use yunxiao_client::ApiContext;
use yunxiao_tools::{
    AboutMe, PlatformTools, ProjectOverview, ProjectOverviewArgs, ProjectTools, RenderMarkdown,
};

#[derive(Clone)]
pub struct YunxiaoServer {
    platform: PlatformTools,
    project: ProjectTools,
}

#[tool_router]
impl YunxiaoServer {
    pub fn new(platform: PlatformTools, project: ProjectTools) -> Self {
        Self { platform, project }
    }

    /// Return the current user and organization context.
    ///
    /// Central edition includes all joined organizations; Region edition includes only the user
    /// and last-used organization ID.
    #[tool(
        name = "platform.about_me",
        title = "About me",
        output_schema = about_me_output_schema(),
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
        output_schema = project_overview_output_schema(),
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

fn into_call_result(tool_name: &str, result: Result<CallToolResult, String>) -> CallToolResult {
    result.unwrap_or_else(|message| {
        CallToolResult::error(vec![ContentBlock::text(format!("{tool_name} failed: {message}"))])
    })
}

fn about_me_output_schema() -> Arc<JsonObject> {
    schema_for_output::<AboutMe>()
}

fn project_overview_output_schema() -> Arc<JsonObject> {
    schema_for_output::<ProjectOverview>()
}

#[tool_handler(name = "yunxiao-mcp-server")]
impl ServerHandler for YunxiaoServer {}
