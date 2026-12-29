use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::ServiceExt;
use tasknexus_plugin_lark::{LarkPluginState, build_service};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().init();
    let bind_addr: SocketAddr = std::env::var("PLUGIN_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18109".to_string())
        .parse()?;
    let data_dir = std::env::var("PLUGIN_DATA_DIR").ok().map(PathBuf::from);
    let gateway_token = std::env::var("FEISHU_GATEWAY_TOKEN").unwrap_or_default();
    let state = Arc::new(LarkPluginState::new(data_dir, gateway_token));
    let service = build_service(state);
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!("TaskNexus 飞书插件 Worker 已启动：{bind_addr}");
    axum::serve(
        listener,
        ServiceExt::<axum::extract::Request>::into_make_service(service),
    )
    .await?;
    Ok(())
}
