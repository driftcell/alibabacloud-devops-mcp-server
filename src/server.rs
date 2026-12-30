use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{
        common::schema_for_empty_input,
        router::tool::ToolRoute,
        tool::{schema_for_input, schema_for_output},
        wrapper::Parameters,
    },
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use rmcp_router::codemode::{CodeMode, CodeModeError, ExecutionConfig};
use rmcp_router::{Exposure, McpRouter, RouterRoute};
use serde::Serialize;
use serde_json::Value;
use yunxiao_client::ApiContext;
use yunxiao_tools::{
    AboutMe, EffortMonthly, EffortMonthlyArgs, EffortTools, PlatformTools, ProjectOverview,
    ProjectOverviewArgs, ProjectTools, RenderMarkdown, TaskDetail, TaskGetArgs, TaskTools,
};
use yunxiao_upstream::{Catalog, ToolMeta, UpstreamService};

const LOCAL_TOOL_NAMES: [&str; 4] =
    ["platform.about_me", "project.overview", "task.get", "effort.monthly"];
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
    build_lock: tokio::sync::Mutex<()>,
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
                build_lock: tokio::sync::Mutex::new(()),
            }),
        })
    }

    fn cached_code_mode(&self, key: &str) -> Option<CodeMode> {
        self.shared.cached.read().ok()?.as_ref().and_then(|cached| {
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
        if let Some(code_mode) = self.cached_code_mode(&key) {
            return Ok(code_mode);
        }

        let _permit = self.shared.build_lock.lock().await;
        if let Some(code_mode) = self.cached_code_mode(&key) {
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

        if let Ok(mut cached) = self.shared.cached.write() {
            *cached = Some(CachedCodeMode { key, code_mode: code_mode.clone() });
        }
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
        for meta in &catalog.tools {
            if !is_supported_route_name(&meta.name)
                || LOCAL_TOOL_NAMES.contains(&meta.name.as_str())
                || META_TOOL_NAMES.contains(&meta.name.as_str())
            {
                tracing::warn!(tool = %meta.name, "skipping upstream tool with unsupported or reserved name");
                continue;
            }

            let tool = upstream_tool(meta);
            let route_name = meta.name.clone();
            let upstream_name = meta.name.clone();
            let upstream = upstream.clone();
            let route = ToolRoute::<()>::new(
                tool,
                move |arguments: JsonObject, request_context: RequestContext<RoleServer>| {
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
                },
            );
            router = router.route(
                route_name,
                RouterRoute {
                    route,
                    exposure: Some(Exposure::CODE_MODE_ONLY),
                    search_keywords: Vec::new(),
                },
            );
        }
    }

    router
        .try_into_server()?
        .codemode()
        .execution(ExecutionConfig::builder().timeout(Duration::from_secs(60)).build())
        .try_build()
}

fn local_router(local: LocalTools) -> McpRouter<()> {
    let LocalTools { platform, project, task, effort } = local;
    let read_only = || ToolAnnotations::new().read_only(true).idempotent(true).open_world(true);
    let mut router = McpRouter::new().server_info(Implementation::from_build_env()).instructions(
        "面向 Agent 的云效个人工具集。高频语义工具可直接调用；更多官方云效 API 通过 \
             `search_tools` 检索并用 `execute_code` 编排调用。",
    );

    let about_route = ToolRoute::<()>::new(
        Tool::new(
            "platform.about_me",
            "Return the current user and organization context. Central edition includes all joined organizations; Region edition includes only the user and last-used organization ID.",
            schema_for_empty_input(),
        )
        .with_title("About me")
        .with_raw_output_schema(schema_for_output::<AboutMe>())
        .with_annotations(read_only()),
        move |request_context: RequestContext<RoleServer>| {
            let platform = platform.clone();
            async move {
                let result = async {
                    let context = api_context(&request_context)?;
                    let about_me =
                        platform.about_me(&context).await.map_err(|error| error.to_string())?;
                    tool_result(&about_me)
                }
                .await;
                into_call_result("platform.about_me", result)
            }
        },
    );
    router = local_route(router, "platform.about_me", about_route);

    let overview_route = ToolRoute::<()>::new(
        Tool::new(
            "project.overview",
            "List Yunxiao projects with pagination. The default `concise` format returns only the project list. The `detailed` format also returns the total project count and per-project counts of non-archived work items assigned to or created by the current user. Detailed format is limited to 10 projects per page.",
            schema_for_input::<ProjectOverviewArgs>().expect("valid project.overview input schema"),
        )
        .with_title("Project overview")
        .with_raw_output_schema(schema_for_output::<ProjectOverview>())
        .with_annotations(read_only()),
        move |Parameters(args): Parameters<ProjectOverviewArgs>,
              request_context: RequestContext<RoleServer>| {
            let project = project.clone();
            async move {
                let result = async {
                    let context = api_context(&request_context)?;
                    let overview = project
                        .overview(&context, args)
                        .await
                        .map_err(|error| error.to_string())?;
                    tool_result(&overview)
                }
                .await;
                into_call_result("project.overview", result)
            }
        },
    );
    router = local_route(router, "project.overview", overview_route);

    let task_route = ToolRoute::<()>::new(
        Tool::new(
            "task.get",
            "Return a work item with its description, comments, attachments, and related resources. The `id` accepts an internal work item ID or a serial number such as HHPX-1779. Relations are included by default. Images use pre-signed OSS URLs unless `imageMode` is `mcp`, which downloads them and returns native MCP image content blocks.",
            schema_for_input::<TaskGetArgs>().expect("valid task.get input schema"),
        )
        .with_title("Get work item")
        .with_raw_output_schema(schema_for_output::<TaskDetail>())
        .with_annotations(read_only()),
        move |Parameters(args): Parameters<TaskGetArgs>,
              request_context: RequestContext<RoleServer>| {
            let task = task.clone();
            async move {
                let result = async {
                    let context = api_context(&request_context)?;
                    let mut detail =
                        task.get(&context, args).await.map_err(|error| error.to_string())?;
                    task_result(&mut detail)
                }
                .await;
                into_call_result("task.get", result)
            }
        },
    );
    router = local_route(router, "task.get", task_route);

    let effort_route = ToolRoute::<()>::new(
        Tool::new(
            "effort.monthly",
            "Return the current user's actual effort for a calendar month. The month uses Asia/Shanghai dates and defaults to the current month. The current month is reported through today; past months cover the full month. `concise` returns daily totals, while `detailed` also includes records with work item serial numbers and subjects.",
            schema_for_input::<EffortMonthlyArgs>().expect("valid effort.monthly input schema"),
        )
        .with_title("Monthly effort")
        .with_raw_output_schema(schema_for_output::<EffortMonthly>())
        .with_annotations(read_only()),
        move |Parameters(args): Parameters<EffortMonthlyArgs>,
              request_context: RequestContext<RoleServer>| {
            let effort = effort.clone();
            async move {
                let result = async {
                    let context = api_context(&request_context)?;
                    let report = effort
                        .monthly(&context, args)
                        .await
                        .map_err(|error| error.to_string())?;
                    tool_result(&report)
                }
                .await;
                into_call_result("effort.monthly", result)
            }
        },
    );
    local_route(router, "effort.monthly", effort_route)
}

fn local_route(router: McpRouter<()>, name: &str, route: ToolRoute<()>) -> McpRouter<()> {
    router.route(
        name,
        RouterRoute { route, exposure: Some(Exposure::ALL), search_keywords: Vec::new() },
    )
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
        self.code_mode_for(&context).await?.list_tools(request, context).await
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
            TaskTools::new(client.clone()).expect("task tools"),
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
            assert!(code_mode.get_tool(name).is_some(), "missing local tool {name}");
        }
        for name in META_TOOL_NAMES {
            assert!(code_mode.get_tool(name).is_some(), "missing meta tool {name}");
        }
        assert!(code_mode.get_tool("list_projects").is_none());
        assert_eq!(code_mode.manifest().routes.len(), LOCAL_TOOL_NAMES.len() + 1);
        assert!(code_mode.render_dts().contains("list_projects"));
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

                let inner_call = client
                    .call_tool(CallToolRequestParams::new("execute_code").with_arguments(
                        serde_json::json!({"code": "return await tools.platform.about_me({});"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ))
                    .await?;
                let inner_text = inner_call.content[0].as_text().unwrap().text.as_str();
                assert!(inner_text.contains("missing HTTP request context"), "{inner_text}");

                client.cancel().await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            }
        );
        server_res.expect("server task");
        client_res.expect("client task");
    }
}
