use rmcp::{
    RoleServer, ServerHandler,
    model::{CallToolResult, ContentBlock},
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use yunxiao_client::ApiContext;
use yunxiao_tools::{PlatformTools, RenderMarkdown};

#[derive(Clone)]
pub struct YunxiaoServer {
    platform: PlatformTools,
}

#[tool_router]
impl YunxiaoServer {
    pub fn new(platform: PlatformTools) -> Self {
        Self { platform }
    }

    /// Return the current user and organization context.
    ///
    /// Central edition includes all joined organizations; Region edition includes only the user
    /// and last-used organization ID.
    #[tool(
        name = "platform.about_me",
        annotations(
            title = "About me",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn about_me(&self, context: RequestContext<RoleServer>) -> CallToolResult {
        match self.about_me_result(context).await {
            Ok((markdown, structured)) => {
                let mut result = CallToolResult::success(vec![ContentBlock::text(markdown)]);
                result.structured_content = Some(structured);
                result
            }
            Err(message) => CallToolResult::error(vec![ContentBlock::text(format!(
                "platform.about_me failed: {message}"
            ))]),
        }
    }

    async fn about_me_result(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<(String, serde_json::Value), String> {
        let parts = context
            .extensions
            .get::<http::request::Parts>()
            .ok_or_else(|| "missing HTTP request context".to_owned())?;
        let api_context = parts
            .extensions
            .get::<ApiContext>()
            .ok_or_else(|| "missing authenticated API context".to_owned())?;

        let about_me =
            self.platform.about_me(api_context).await.map_err(|error| error.to_string())?;
        let markdown = about_me
            .render_markdown()
            .map_err(|error| format!("failed to render Markdown: {error}"))?;
        let structured = serde_json::to_value(&about_me)
            .map_err(|error| format!("failed to serialize structured content: {error}"))?;
        Ok((markdown, structured))
    }
}

#[tool_handler(name = "yunxiao-mcp-server")]
impl ServerHandler for YunxiaoServer {}
