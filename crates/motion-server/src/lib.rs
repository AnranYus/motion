//! motion-server：接收 agent 上报，提供查询 API 与内嵌前端。
//!
//! 模块分层（无环依赖）：
//! - [`clock`]：统一墙钟时间。
//! - [`db`]：SQLite 异步批量写入、5 分钟聚合与只读查询。
//! - [`auth`]：OIDC 登录流程、Cookie/令牌工具与会话存储。
//! - [`store`]：主机内存状态、指标摘要、迷你图、压力墙缓存与 SSE 广播。
//! - [`api`]：HTTP 路由、提取器、鉴权与处理器。
//! - [`web`]：内嵌静态前端与 SPA 路由回退。

pub mod api;
pub mod auth;
pub mod clock;
pub mod db;
pub mod store;
pub mod web;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use tower_http::compression::CompressionLayer;
use tower_http::decompression::RequestDecompressionLayer;

pub use api::AppState;

/// 解压后的请求体上限。限制作用于解压之后，可防御 gzip 炸弹。
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .nest(motion_proto::API_PREFIX, api::router())
        .fallback(web::serve)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        // agent 可以 gzip 压缩上报体（进程列表压缩率约 5-10 倍）。
        .layer(RequestDecompressionLayer::new())
        // 响应按客户端 Accept-Encoding 压缩。
        .layer(CompressionLayer::new())
        .with_state(state)
}

/// 启动后台周期任务：离线状态巡检（每 2 秒）与过期主机/会话清理（每 5 分钟）。
/// 收到 `state.shutdown` 信号后自动退出。
pub fn spawn_background_tasks(state: Arc<AppState>) {
    let status_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut shutdown = status_state.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = tick.tick() => status_state.store.check_status(),
                _ = shutdown.changed() => break,
            }
        }
    });

    tokio::spawn(async move {
        // 延迟 5 分钟后再执行首次过期清理，避免服务停机重启后瞬间删掉尚未重连的历史主机。
        let period = Duration::from_secs(300);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        let mut shutdown = state.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    state.sessions.gc();
                    let n = state.store.gc();
                    if n > 0 {
                        tracing::info!("removed {n} stale agents");
                    }
                }
                _ = shutdown.changed() => break,
            }
        }
    });
}
