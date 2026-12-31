use std::{sync::Arc, time::Duration};

use asyncband::{mutex::Mutex, rwlock::RwLock};

use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::wrapper::Parameters,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ServerConfig, Tool,
    },
    service::RequestContext,
};
use rmcp_router::codemode::{CodeMode, CodeModeError, ExecutionConfig};
use rmcp_router::{Exposure, McpRouter, ToolSpec, tool, tool_fn};
use serde::Serialize;
use serde_json::Value;
use yunxiao_client::ApiContext;
use yunxiao_tools::{
    AboutMe, AddTaskCommentArgs, AddTaskCommentResult, EffortMonthly, EffortMonthlyArgs,
    EffortTools, PlatformTools, ProjectOverview, ProjectOverviewArgs, ProjectTools, RenderMarkdown,
    TaskDetail, TaskGetArgs, TaskStatusOptions, TaskStatusOptionsArgs, TaskTools,
    UpdateTaskStatusArgs, UpdateTaskStatusResult,
};
use yunxiao_upstream::{Catalog, ToolMeta, UpstreamService};

const LOCAL_TOOL_NAMES: [&str; 7] = [
    "platform.about_me",
    "project.overview",
    "task.get",
    "task.status_options",
    "task.update_status",
    "task.add_comment",
    "effort.monthly",
];
const META_TOOL_NAMES: [&str; 2] = ["search_tools", "execute_code"];

#[derive(Clone)]
pub struct YunxiaoServer {
    shared: Arc<ServerShared>,
}

#[derive(Clone)]
struct LocalTools {
    platform: PlatformTools,
    project: ProjectTools,
    task: TaskTools,
    effort: EffortTools,
}

struct ServerShared {
    local: LocalTools,
    upstream: UpstreamService,
    local_code_mode: CodeMode,
    cached: RwLock<Option<CachedCodeMode>>,
    build_lock: Mutex<()>,
}

struct CachedCodeMode {
    key: String,
    code_mode: CodeMode,
}

impl YunxiaoServer {
    pub fn new(
        platform: PlatformTools,
        project: ProjectTools,
        task: TaskTools,
        effort: EffortTools,
        upstream: UpstreamService,
    ) -> Result<Self, CodeModeError> {
        let local = LocalTools { platform, project, task, effort };
        let local_code_mode = build_code_mode(local.clone(), upstream.clone(), None)?;
        Ok(Self {
            shared: Arc::new(ServerShared {
                local,
                upstream,
                local_code_mode,
                cached: RwLock::new(None),
                build_lock: Mutex::new(()),
            }),
        })
    }

    async fn cached_code_mode(&self, key: &str) -> Option<CodeMode> {
        let guard = self.shared.cached.read().await;
        guard.as_ref().and_then(|cached| {
            if cached.key == key { Some(cached.code_mode.clone()) } else { None }
        })
    }

    async fn code_mode_for(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<CodeMode, McpError> {
        let api_context =
            api_context(context).map_err(|message| McpError::internal_error(message, None))?;
        let catalog = self.shared.upstream.catalog(&api_context).await.map_err(|error| {
            McpError::internal_error(format!("failed to load upstream catalog: {error}"), None)
        })?;
        let key = format!("{}:{}", api_context.site().mcp_url(), catalog.version);
        if let Some(code_mode) = self.cached_code_mode(&key).await {
            return Ok(code_mode);
        }

        let _guard = self.shared.build_lock.lock().await;
        if let Some(code_mode) = self.cached_code_mode(&key).await {
            return Ok(code_mode);
        }

        let shared = Arc::clone(&self.shared);
        let local = shared.local.clone();
        let code_mode = tokio::task::spawn_blocking(move || {
            build_code_mode(local, shared.upstream.clone(), Some(&catalog))
        })
        .await
        .map_err(|error| {
            McpError::internal_error(format!("code mode build task failed: {error}"), None)
        })?
        .map_err(|error| {
            McpError::internal_error(format!("failed to build code mode: {error}"), None)
        })?;

        *self.shared.cached.write().await =
            Some(CachedCodeMode { key, code_mode: code_mode.clone() });
        Ok(code_mode)
    }
}

fn build_code_mode(
    local: LocalTools,
    upstream: UpstreamService,
    catalog: Option<&Catalog>,
) -> Result<CodeMode, CodeModeError> {
    let mut router = local_router(local);
    if let Some(catalog) = catalog {
        router = router.merge(upstream_router(upstream, catalog));
    }

    router
        .try_into_server()?
        .codemode()
        .execution(ExecutionConfig::builder().timeout(Duration::from_secs(60)).build())
        .try_build()
}

fn upstream_router(upstream: UpstreamService, catalog: &Catalog) -> McpRouter<()> {
    let mut router = McpRouter::new();
    for meta in &catalog.tools {
        if !is_supported_route_name(&meta.name)
            || LOCAL_TOOL_NAMES.contains(&meta.name.as_str())
            || META_TOOL_NAMES.contains(&meta.name.as_str())
        {
            tracing::warn!(tool = %meta.name, "skipping upstream tool with unsupported or reserved name");
            continue;
        }

        let spec = ToolSpec::new(upstream_tool(meta)).with_exposure(Exposure::CODE_MODE_ONLY);
        let route_name = meta.name.clone();
        let upstream_name = meta.name.clone();
        let upstream = upstream.clone();
        router = router.route(
            route_name,
            (spec, move |arguments: JsonObject, request_context: RequestContext<RoleServer>| {
                let upstream = upstream.clone();
                let upstream_name = upstream_name.clone();
                async move {
                    let api_context = match api_context(&request_context) {
                        Ok(context) => context,
                        Err(message) => {
                            return CallToolResult::error(vec![ContentBlock::text(message)]);
                        }
                    };
                    match upstream
                        .call_tool(&api_context, &upstream_name, Value::Object(arguments))
                        .await
                    {
                        Ok(value) => upstream_call_result(value),
                        Err(error) => {
                            CallToolResult::error(vec![ContentBlock::text(error.to_string())])
                        }
                    }
                }
            }),
        );
    }
    router
}

fn local_router(local: LocalTools) -> McpRouter<()> {
    McpRouter::new()
        .server_info(Implementation::from_build_env())
        .instructions(
            "面向 Agent 的云效个人工具集。高频语义工具按 `platform`、`project`、`task`、`effort` \
             分组并可直接调用；更多官方云效 API 通过 `search_tools` 检索并用 `execute_code` 编排调用。",
        )
        .nest("platform", platform_router(local.platform))
        .nest("project", project_router(local.project))
        .nest("task", task_router(local.task))
        .nest("effort", effort_router(local.effort))
}

fn platform_router(platform: PlatformTools) -> McpRouter<()> {
    McpRouter::<PlatformTools>::new()
        .summary("Current user and organization context")
        .description(
            "Query the authenticated user's profile and organization membership via `platform.about_me`.",
        )
        .exposure(Exposure::DIRECT)
        .tool(tool!(platform_about_me))
        .with_state::<()>(platform)
}

/// Return the current user and organization context. Central edition includes all joined
/// organizations; Region edition includes only the user and last-used organization ID.
#[tool_fn(
    name = "about_me",
    title = "About me",
    output = AboutMe,
    annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
)]
async fn platform_about_me(
    platform: &PlatformTools,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let about_me = platform.about_me(&context).await.map_err(|error| error.to_string())?;
        tool_result(&about_me)
    }
    .await;
    into_call_result("platform.about_me", result)
}

fn project_router(project: ProjectTools) -> McpRouter<()> {
    McpRouter::<ProjectTools>::new()
        .summary("Project overview and work item statistics")
        .description(
            "List Yunxiao projects and per-project work item counts via `project.overview`.",
        )
        .exposure(Exposure::DIRECT)
        .tool(tool!(project_overview))
        .with_state::<()>(project)
}

/// List Yunxiao projects with pagination. The default `concise` format returns only the project
/// list. The `detailed` format also returns the total project count and per-project counts of
/// non-archived work items assigned to or created by the current user. Detailed format is limited
/// to 10 projects per page.
#[tool_fn(
    name = "overview",
    title = "Project overview",
    output = ProjectOverview,
    annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
)]
async fn project_overview(
    project: &ProjectTools,
    Parameters(args): Parameters<ProjectOverviewArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let overview = project.overview(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&overview)
    }
    .await;
    into_call_result("project.overview", result)
}

fn task_router(task: TaskTools) -> McpRouter<()> {
    McpRouter::<TaskTools>::new()
        .summary("Work item details, status transitions, and comments")
        .description(
            "Fetch a work item via `task.get`, inspect valid statuses via `task.status_options`, transition status and fill problem cause via `task.update_status`, and comment via `task.add_comment`.",
        )
        .exposure(Exposure::DIRECT)
        .tool(tool!(task_get))
        .tool(tool!(task_status_options))
        .tool(tool!(task_update_status))
        .tool(tool!(task_add_comment))
        .with_state::<()>(task)
}

/// Return a work item with its description, comments, attachments, and related resources.
/// The `id` accepts an internal work item ID or a serial number such as HHPX-1779. Relations
/// are included by default. Images and downloadable attachments are returned as pre-signed OSS URLs.
#[tool_fn(
    name = "get",
    title = "Get work item",
    output = TaskDetail,
    annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
)]
async fn task_get(
    task: &TaskTools,
    Parameters(args): Parameters<TaskGetArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let detail = task.get(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&detail)
    }
    .await;
    into_call_result("task.get", result)
}

/// List all workflow statuses configured for a work item, marking the current status and the
/// workflow default. Useful before calling `task.update_status` when valid targets are unknown.
/// Note: statuses are the full workflow set; actual transitions remain subject to Yunxiao workflow rules.
#[tool_fn(
    name = "status_options",
    title = "Work item status options",
    output = TaskStatusOptions,
    annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
)]
async fn task_status_options(
    task: &TaskTools,
    Parameters(args): Parameters<TaskStatusOptionsArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let options =
            task.status_options(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&options)
    }
    .await;
    into_call_result("task.status_options", result)
}

/// Update a work item's status and optionally its custom fields in a single update.
/// `status` accepts a workflow status name such as "产品测试" or a status ID. `problemCause` fills the
/// persistent text field "问题原因" in the same PUT. `extra` accepts other custom fields keyed by field
/// ID or exact field name (list values may be option display names). Returns the re-read current status
/// and written field values. If validation or workflow rules reject the request, candidate statuses are returned on status errors.
#[tool_fn(
    name = "update_status",
    title = "Update work item status",
    output = UpdateTaskStatusResult,
    annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true,
        open_world_hint = true
    )
)]
async fn task_update_status(
    task: &TaskTools,
    Parameters(args): Parameters<UpdateTaskStatusArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let result = task.update_status(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&result)
    }
    .await;
    into_call_result("task.update_status", result)
}

/// Add a comment to a work item. Defaults to MARKDOWN format. Supports replying to an existing comment
/// via `parentId`. Because creating a comment is not idempotent, ambiguous timeouts are not auto-retried.
#[tool_fn(
    name = "add_comment",
    title = "Add work item comment",
    output = AddTaskCommentResult,
    annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = false,
        open_world_hint = true
    )
)]
async fn task_add_comment(
    task: &TaskTools,
    Parameters(args): Parameters<AddTaskCommentArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let result = task.add_comment(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&result)
    }
    .await;
    into_call_result("task.add_comment", result)
}

fn effort_router(effort: EffortTools) -> McpRouter<()> {
    McpRouter::<EffortTools>::new()
        .summary("Monthly work effort reports")
        .description("Summarize the current user's registered effort by calendar month via `effort.monthly`.")
        .exposure(Exposure::DIRECT)
        .tool(tool!(effort_monthly))
        .with_state::<()>(effort)
}

/// Return the current user's actual effort for a calendar month.
/// The month uses Asia/Shanghai dates and defaults to the current month. The current month is
/// reported through today; past months cover the full month. `concise` returns daily totals,
/// while `detailed` also includes records with work item serial numbers and subjects.
#[tool_fn(
    name = "monthly",
    title = "Monthly effort",
    output = EffortMonthly,
    annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = true)
)]
async fn effort_monthly(
    effort: &EffortTools,
    Parameters(args): Parameters<EffortMonthlyArgs>,
    request_context: RequestContext<RoleServer>,
) -> CallToolResult {
    let result = async {
        let context = api_context(&request_context)?;
        let report = effort.monthly(&context, args).await.map_err(|error| error.to_string())?;
        tool_result(&report)
    }
    .await;
    into_call_result("effort.monthly", result)
}

fn is_supported_route_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.split('.').all(|segment| {
            let mut chars = segment.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn upstream_tool(meta: &ToolMeta) -> Tool {
    let schema = meta.input_schema.as_object().cloned().unwrap_or_default();
    let mut tool = Tool::new(meta.name.clone(), meta.description.clone(), Arc::new(schema));
    if let Some(annotations) = &meta.annotations {
        tool = tool.with_annotations(annotations.clone());
    }
    tool
}

fn upstream_call_result(value: Value) -> CallToolResult {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(value);
    result
}

impl ServerHandler for YunxiaoServer {
    fn get_info(&self) -> ServerConfig {
        self.shared.local_code_mode.get_info()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // Upstream routes are CODE_MODE_ONLY, so tools/list is identical without fetching the catalog.
        self.shared.local_code_mode.list_tools(request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if LOCAL_TOOL_NAMES.contains(&request.name.as_ref()) {
            return self.shared.local_code_mode.call_tool(request, context).await;
        }
        self.code_mode_for(&context).await?.call_tool(request, context).await
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.shared.local_code_mode.get_tool(name)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catalog() -> Catalog {
        Catalog {
            version: "test-version".into(),
            fetched_at: std::time::Instant::now(),
            tools: vec![
                ToolMeta {
                    name: "list_projects".into(),
                    description: "List projects 项目列表".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    annotations: None,
                },
                ToolMeta {
                    name: "bad name".into(),
                    description: "Should be skipped".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    annotations: None,
                },
                ToolMeta {
                    name: "search_tools".into(),
                    description: "Reserved name".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    annotations: None,
                },
            ],
            connection: Default::default(),
        }
    }

    fn tools() -> (PlatformTools, ProjectTools, TaskTools, EffortTools, UpstreamService) {
        let client = yunxiao_client::YunxiaoClient::new().expect("client");
        (
            PlatformTools::new(client.clone()),
            ProjectTools::new(client.clone()),
            TaskTools::new(client.clone()),
            EffortTools::new(client),
            UpstreamService::new().expect("upstream"),
        )
    }

    #[test]
    fn route_names_are_valid_js_identifiers_and_within_mcp_limit() {
        assert!(is_supported_route_name("list_projects"));
        assert!(is_supported_route_name("projex.get_workitem"));
        assert!(!is_supported_route_name(""));
        assert!(!is_supported_route_name(".leading"));
        assert!(!is_supported_route_name("double..dot"));
        assert!(!is_supported_route_name("bad name"));
        assert!(!is_supported_route_name("1numeric"));
        assert!(!is_supported_route_name("kebab-case"));
        assert!(!is_supported_route_name(&"a".repeat(129)));
    }

    #[test]
    fn router_builds_local_direct_and_upstream_code_mode_only_tools() {
        let (platform, project, task, effort, upstream) = tools();
        let local = LocalTools { platform, project, task, effort };
        let catalog = sample_catalog();
        let code_mode = build_code_mode(local, upstream, Some(&catalog)).expect("build code mode");

        for name in LOCAL_TOOL_NAMES {
            let tool =
                code_mode.get_tool(name).unwrap_or_else(|| panic!("missing local tool {name}"));
            assert!(tool.output_schema.is_some(), "missing output schema for {name}");
            let expected_read_only = !matches!(name, "task.update_status" | "task.add_comment");
            assert_eq!(
                tool.annotations.as_ref().and_then(|ann| ann.read_only_hint),
                Some(expected_read_only),
                "unexpected read_only annotation for {name}"
            );
        }
        let task_tool = code_mode.get_tool("task.get").unwrap();
        let task_props = task_tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("task.get properties");
        assert!(task_props.contains_key("id"));
        assert!(!task_props.contains_key("imageMode"));
        for name in META_TOOL_NAMES {
            assert!(code_mode.get_tool(name).is_some(), "missing meta tool {name}");
        }
        assert!(code_mode.get_tool("list_projects").is_none());
        assert_eq!(code_mode.manifest().routes.len(), LOCAL_TOOL_NAMES.len() + 1);
        let group_paths: Vec<&str> =
            code_mode.manifest().groups.iter().map(|group| group.path.as_str()).collect();
        assert_eq!(group_paths, ["effort", "platform", "project", "task"]);
        assert!(code_mode.manifest().groups.iter().all(|group| group.summary.is_some()));
        assert!(code_mode.render_dts().contains("list_projects"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_tools_succeeds_without_loading_upstream_catalog() {
        use rmcp::ServiceExt;

        let (platform, project, task, effort, upstream) = tools();
        let server = YunxiaoServer::new(platform, project, task, effort, upstream).unwrap();
        let (server_io, client_io) = tokio::io::duplex(65536);

        let (server_res, client_res) = tokio::join!(
            async move {
                let running = server.serve(server_io).await?;
                running.waiting().await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            },
            async move {
                let client = ().serve(client_io).await?;
                let listed = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    client.list_all_tools(),
                )
                .await?
                .expect("list_tools");
                assert_eq!(listed.len(), LOCAL_TOOL_NAMES.len() + META_TOOL_NAMES.len());
                client.cancel().await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            }
        );
        server_res.expect("server task");
        client_res.expect("client task");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn code_mode_serves_search_and_executes_tool_calls() {
        use rmcp::{ServiceExt, model::CallToolRequestParams};

        let (platform, project, task, effort, upstream) = tools();
        let local = LocalTools { platform, project, task, effort };
        let catalog = sample_catalog();
        let code_mode = build_code_mode(local, upstream, Some(&catalog)).expect("build code mode");

        let (server_io, client_io) = tokio::io::duplex(65536);
        let (server_res, client_res) = tokio::join!(
            async move {
                let running = code_mode.serve(server_io).await?;
                running.waiting().await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            },
            async move {
                let client = ().serve(client_io).await?;
                let listed = client.list_all_tools().await?;
                assert_eq!(listed.len(), LOCAL_TOOL_NAMES.len() + META_TOOL_NAMES.len());

                let search = client
                    .call_tool(CallToolRequestParams::new("search_tools").with_arguments(
                        serde_json::json!({"query": "projects"}).as_object().unwrap().clone(),
                    ))
                    .await?;
                assert_ne!(search.is_error, Some(true));
                let search_text = search.content[0].as_text().unwrap().text.as_str();
                assert!(search_text.contains("list_projects"), "{search_text}");

                let plain_js = client
                    .call_tool(CallToolRequestParams::new("execute_code").with_arguments(
                        serde_json::json!({"code": "return 6 * 7;"}).as_object().unwrap().clone(),
                    ))
                    .await?;
                assert_ne!(plain_js.is_error, Some(true));
                let plain_text = plain_js.content[0].as_text().unwrap().text.as_str();
                assert!(plain_text.contains("42"), "{plain_text}");

                let local_in_js = client
                    .call_tool(
                        CallToolRequestParams::new("execute_code").with_arguments(
                            serde_json::json!({"code": "return typeof tools.platform;"})
                                .as_object()
                                .unwrap()
                                .clone(),
                        ),
                    )
                    .await?;
                let local_in_js_text = local_in_js.content[0].as_text().unwrap().text.as_str();
                assert!(local_in_js_text.contains("undefined"), "{local_in_js_text}");

                let direct_call =
                    client.call_tool(CallToolRequestParams::new("platform.about_me")).await?;
                assert_eq!(direct_call.is_error, Some(true));
                let direct_text = direct_call.content[0].as_text().unwrap().text.as_str();
                assert!(direct_text.contains("missing HTTP request context"), "{direct_text}");

                client.cancel().await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            }
        );
        server_res.expect("server task");
        client_res.expect("client task");
    }
}
