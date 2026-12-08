use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use askama::Template;
use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Object, Promise, Type, Value as JsValue,
    function::Async, prelude::Rest,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::oneshot;
use yunxiao_client::ApiContext;
use yunxiao_tools::RenderMarkdown;
use yunxiao_upstream::{Catalog, UpstreamService};

const MAX_CODE_BYTES: usize = 64 * 1024;
const MAX_TOOL_RESULT_BYTES: usize = 256 * 1024;
const MAX_CALLS: usize = 32;
const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
const CPU_LIMIT: Duration = Duration::from_secs(2);
const AWAIT_LIMIT: Duration = Duration::from_secs(60);
const HARD_LIMIT: Duration = Duration::from_secs(75);

#[derive(Clone)]
pub struct JavaScriptExecutor {
    upstream: UpstreamService,
}

impl JavaScriptExecutor {
    pub fn new(upstream: UpstreamService) -> Self {
        Self { upstream }
    }

    pub async fn execute(
        &self,
        context: ApiContext,
        code: String,
    ) -> Result<ExecuteOutput, ExecuteError> {
        if code.len() > MAX_CODE_BYTES {
            return Err(ExecuteError::CodeTooLarge);
        }
        let catalog = self.upstream.catalog(&context).await?;
        let (sender, receiver) = oneshot::channel();
        let upstream = self.upstream.clone();
        tokio::task::spawn_blocking(move || {
            let result = run_job(upstream, context, catalog, code);
            let _ = sender.send(result);
        });
        match tokio::time::timeout(HARD_LIMIT, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ExecuteError::WorkerStopped),
            Err(_) => Err(ExecuteError::Timeout),
        }
    }
}

fn run_job(
    upstream: UpstreamService,
    context: ApiContext,
    catalog: Arc<Catalog>,
    code: String,
) -> Result<ExecuteOutput, ExecuteError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| ExecuteError::Runtime(error.to_string()))?;
    runtime.block_on(async move {
        let runtime =
            AsyncRuntime::new().map_err(|error| ExecuteError::Runtime(error.to_string()))?;
        runtime.set_memory_limit(MEMORY_LIMIT).await;
        runtime.set_max_stack_size(STACK_LIMIT).await;
        let deadline = Instant::now() + CPU_LIMIT;
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline))).await;
        let context_js = AsyncContext::full(&runtime)
            .await
            .map_err(|error| ExecuteError::Runtime(error.to_string()))?;
        let logs = Arc::new(Mutex::new(Vec::new()));
        let result = context_js
            .async_with(async |ctx| {
                install_tools(&ctx, upstream, context, &catalog.tools, logs.clone())?;
                let source = wrapper(&code)?;
                let promise: Promise = ctx
                    .eval(source)
                    .map_err(|error| ExecuteError::JavaScript(error.to_string()))?;
                let value = tokio::time::timeout(AWAIT_LIMIT, promise.into_future::<JsValue>())
                    .await
                    .map_err(|_| ExecuteError::Timeout)?
                    .map_err(|error| ExecuteError::JavaScript(error.to_string()))?;
                let json = ctx
                    .json_stringify(value)
                    .map_err(|error| ExecuteError::Runtime(error.to_string()))?
                    .map(|value| value.to_string())
                    .transpose()
                    .map_err(|error| ExecuteError::Runtime(error.to_string()))?
                    .ok_or_else(|| ExecuteError::Runtime("empty JavaScript result".into()))?;
                let envelope: Envelope = serde_json::from_str(&json)?;
                if let Some(error) = envelope.error {
                    return Err(ExecuteError::JavaScript(error));
                }
                let logs = logs
                    .lock()
                    .map_err(|_| ExecuteError::Runtime("console log lock poisoned".into()))?
                    .iter()
                    .map(|(level, message)| format!("[{level}] {message}"))
                    .collect();
                Ok(ExecuteOutput { result: envelope.value.unwrap_or(Value::Null), logs })
            })
            .await;
        result.map_err(|error| ExecuteError::JavaScript(error.to_string()))?
    })
}

fn install_tools(
    ctx: &Ctx<'_>,
    upstream: UpstreamService,
    context: ApiContext,
    tools: &[yunxiao_upstream::ToolMeta],
    logs: Arc<Mutex<Vec<(String, String)>>>,
) -> Result<(), ExecuteError> {
    let hosts =
        Object::new(ctx.clone()).map_err(|error| ExecuteError::Runtime(error.to_string()))?;
    let budget = Rc::new(Cell::new(MAX_CALLS));
    for tool in tools {
        let name = tool.name.clone();
        let upstream = upstream.clone();
        let context = context.clone();
        let budget = budget.clone();
        let function = Function::new(
            ctx.clone(),
            Async(move |arguments: String| {
                let name = name.clone();
                let upstream = upstream.clone();
                let context = context.clone();
                let budget = budget.clone();
                async move { invoke_host(upstream, context, name, arguments, budget).await }
            }),
        )
        .map_err(|error| ExecuteError::Runtime(error.to_string()))?;
        hosts
            .set(tool.name.as_str(), function)
            .map_err(|error| ExecuteError::Runtime(error.to_string()))?;
    }
    ctx.globals()
        .set("__hosts", hosts)
        .map_err(|error| ExecuteError::Runtime(error.to_string()))?;

    register_console(ctx, logs).map_err(|error| ExecuteError::Runtime(error.to_string()))?;
    ctx.eval::<(), _>(PRELUDE).map_err(|error| ExecuteError::JavaScript(error.to_string()))?;
    Ok(())
}

fn format_js_value<'js>(ctx: &Ctx<'js>, value: JsValue<'js>) -> String {
    match value.type_of() {
        Type::Undefined => "undefined".into(),
        Type::Null => "null".into(),
        Type::Bool => value.as_bool().unwrap_or(false).to_string(),
        Type::Int => value.as_int().unwrap_or(0).to_string(),
        Type::Float => value.as_float().unwrap_or(0.0).to_string(),
        Type::String => {
            value.as_string().and_then(|value| value.to_string().ok()).unwrap_or_default()
        }
        Type::Function => "[Function]".into(),
        _ => {
            if let Ok(Some(json)) = ctx.json_stringify(value.clone())
                && let Ok(json) = json.to_string()
                && (json != "{}" || !value.is_error())
            {
                return json;
            }
            value
                .as_object()
                .and_then(|object| object.get::<_, String>("stack").ok())
                .or_else(|| {
                    ctx.globals()
                        .get::<_, Function>("String")
                        .ok()
                        .and_then(|function| function.call::<_, String>((value,)).ok())
                })
                .unwrap_or_else(|| "[Unprintable]".into())
        }
    }
}

fn register_console<'js>(
    ctx: &Ctx<'js>,
    logs: Arc<Mutex<Vec<(String, String)>>>,
) -> rquickjs::Result<()> {
    let console = Object::new(ctx.clone())?;
    for level in ["log", "info", "warn", "error"] {
        let logs = logs.clone();
        let level = level.to_owned();
        let function = Function::new(ctx.clone(), {
            let level = level.clone();
            move |ctx: Ctx<'js>, Rest(arguments): Rest<JsValue<'js>>| {
                let message = arguments
                    .into_iter()
                    .map(|value| format_js_value(&ctx, value))
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Ok(mut logs) = logs.lock()
                    && logs.len() < 200
                {
                    logs.push((level.clone(), message.chars().take(4_000).collect()));
                }
            }
        })?;
        console.set(level, function)?;
    }
    ctx.globals().set("console", console)
}

async fn invoke_host(
    upstream: UpstreamService,
    context: ApiContext,
    name: String,
    arguments: String,
    budget: Rc<Cell<usize>>,
) -> String {
    match invoke_host_result(upstream, context, name, arguments, budget).await {
        Ok(value) => serde_json::json!({"ok": true, "value": value}).to_string(),
        Err(error) => serde_json::json!({"ok": false, "error": error}).to_string(),
    }
}

async fn invoke_host_result(
    upstream: UpstreamService,
    context: ApiContext,
    name: String,
    arguments: String,
    budget: Rc<Cell<usize>>,
) -> Result<Value, String> {
    if budget.get() == 0 {
        return Err("tool call budget exhausted".into());
    }
    budget.set(budget.get() - 1);
    let arguments =
        serde_json::from_str(&arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let result =
        upstream.call_tool(&context, &name, arguments).await.map_err(|error| error.to_string())?;
    let json = serde_json::to_string(&result).map_err(|error| error.to_string())?;
    if json.len() > MAX_TOOL_RESULT_BYTES {
        return Err("tool result exceeds 256 KiB".into());
    }
    Ok(result)
}

fn wrapper(code: &str) -> Result<String, ExecuteError> {
    let code = serde_json::to_string(code)?;
    Ok(format!(
        r#"(async () => {{
  try {{
    const __main = eval("(async () => {{" + {code} + "}})");
    const value = await __main();
    const serialized = JSON.stringify(value);
    return {{ value: serialized === undefined ? null : JSON.parse(serialized) }};
  }} catch (error) {{
    return {{ error: String((error && error.message) || error) }};
  }}
}})()"#
    ))
}

#[derive(Deserialize)]
struct Envelope {
    value: Option<Value>,
    error: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExecuteArgs {
    /// JavaScript async function body. Use await tools.<name>(args) and return a JSON value.
    pub code: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExecuteOutput {
    pub result: Value,
    pub logs: Vec<String>,
}

impl RenderMarkdown for ExecuteOutput {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        ExecuteTemplate { result: &self.result, logs: &self.logs }.render()
    }
}

#[derive(Template)]
#[template(path = "result.md")]
struct ExecuteTemplate<'a> {
    result: &'a Value,
    logs: &'a [String],
}

#[derive(Debug, Error)]
pub enum ExecuteError {
    #[error("upstream catalog failed: {0}")]
    Upstream(#[from] yunxiao_upstream::UpstreamError),
    #[error("JavaScript source exceeds 64 KiB")]
    CodeTooLarge,
    #[error("JavaScript execution timed out")]
    Timeout,
    #[error("JavaScript worker stopped unexpectedly")]
    WorkerStopped,
    #[error("JavaScript runtime failed: {0}")]
    Runtime(String),
    #[error("JavaScript execution failed: {0}")]
    JavaScript(String),
    #[error("failed to encode JavaScript value")]
    Json(#[from] serde_json::Error),
}

const PRELUDE: &str = r#"
const __hostFunctions = globalThis.__hosts;
globalThis.tools = Object.create(null);
for (const name of Object.keys(__hostFunctions)) {
  globalThis.tools[name] = async (args = {}) => {
    const response = JSON.parse(await __hostFunctions[name](JSON.stringify(args)));
    if (!response.ok) throw new Error(response.error);
    return response.value;
  };
}
delete globalThis.__hosts;
"#;
