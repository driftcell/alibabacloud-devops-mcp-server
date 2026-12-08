mod http;
mod server;

use std::sync::Arc;

use anyhow::Result;
use axum::{Router, middleware};
use rmcp::transport::{
    StreamableHttpServerConfig, StreamableHttpService,
    streamable_http_server::session::never::NeverSessionManager,
};
use server::YunxiaoServer;
use tokio::net::TcpListener;
use yunxiao_client::YunxiaoClient;
use yunxiao_execute::JavaScriptExecutor;
use yunxiao_search::SearchIndex;
use yunxiao_tools::{EffortTools, PlatformTools, ProjectTools, TaskTools};
use yunxiao_upstream::UpstreamService;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();

    let client = YunxiaoClient::new()?;
    let platform = PlatformTools::new(client.clone());
    let project = ProjectTools::new(client.clone());
    let task = TaskTools::new(client.clone())?;
    let effort = EffortTools::new(client);
    let upstream = UpstreamService::new()?;
    let search = SearchIndex::default();
    let executor = JavaScriptExecutor::new(upstream.clone());
    let service = StreamableHttpService::new(
        move || {
            Ok::<_, std::io::Error>(YunxiaoServer::new(
                platform.clone(),
                project.clone(),
                task.clone(),
                effort.clone(),
                upstream.clone(),
                search.clone(),
                executor.clone(),
            ))
        },
        Arc::new(NeverSessionManager::default()),
        {
            let mut config = StreamableHttpServerConfig::default();
            config.legacy_session_mode = false;
            config.json_response = true;
            config
        },
    );

    let app = Router::new()
        .route_service("/mcp", service.clone())
        .route_service("/{org}/mcp", service)
        .route_layer(middleware::from_fn(http::require_bearer));

    let address = "0.0.0.0:3000";
    let listener = TcpListener::bind(address).await?;
    tracing::info!(address, "yunxiao-mcp-server listening");
    axum::serve(listener, app).await?;
    Ok(())
}
