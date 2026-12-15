//! 公开查询与实时推送接口（按访问者身份裁剪仅管理员字段）。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use motion_proto::{API_VERSION, Health, MetricSeries, Overview, Redact};
use serde::Deserialize;
use tokio::sync::broadcast;

use super::error::{ApiError, ApiResult, db_error};
use super::extract::{AgentPath, Viewer};
use super::{AppState, blocking};
use crate::store::{AgentDetailView, Store};

pub async fn health(State(s): State<Arc<AppState>>, viewer: Viewer) -> Json<Health> {
    viewer.json(Health {
        status: "ok".into(),
        api_version: API_VERSION,
        version: Some(env!("CARGO_PKG_VERSION").into()),
        uptime_s: Some(s.store.uptime().as_secs()),
        agents: Some(s.store.len()),
    })
}

fn overview_for(store: &Store, admin: bool) -> Overview {
    let mut o = store.overview();
    if !admin {
        o.redact();
    }
    o
}

pub async fn list_agents(State(s): State<Arc<AppState>>, viewer: Viewer) -> Json<Overview> {
    viewer.json(s.store.overview())
}

fn snapshot_event(store: &Store, admin: bool) -> SseEvent {
    let data = serde_json::to_string(&overview_for(store, admin)).unwrap_or_default();
    SseEvent::default().event("snapshot").data(data)
}

fn session_revoked(s: &AppState, viewer: &Viewer) -> bool {
    viewer
        .session
        .as_deref()
        .is_some_and(|h| s.sessions.email(h).is_none())
}

/// SSE：连接时推一次 `snapshot`（与 `GET /agents` 相同），之后每次变化推 `agent` 或 `removed`。
/// 落后太多（广播缓冲溢出）时补推一次完整 `snapshot`。
/// 以会话登录的管理员退出或会话过期后，连接立即结束，浏览器重连后得到公开数据。
pub async fn stream(
    State(s): State<Arc<AppState>>,
    viewer: Viewer,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    // 先订阅再取快照，避免两者之间的变化丢失。
    let rx = s.store.subscribe();
    let first = snapshot_event(&s.store, viewer.admin);
    let shutdown = s.shutdown.subscribe();
    let revocations = viewer
        .session
        .is_some()
        .then(|| s.sessions.subscribe_revocations());
    let init = (Some(first), rx, shutdown, revocations, s, viewer);
    let stream = futures_util::stream::unfold(
        init,
        |(first, mut rx, mut shutdown, mut revocations, s, viewer)| async move {
            if let Some(ev) = first {
                return Some((Ok(ev), (None, rx, shutdown, revocations, s, viewer)));
            }
            if *shutdown.borrow() || session_revoked(&s, &viewer) {
                return None;
            }
            loop {
                let ev = tokio::select! {
                    r = rx.recv() => {
                        if session_revoked(&s, &viewer) {
                            return None;
                        }
                        match r {
                            Ok(e) => SseEvent::default()
                                .event(e.name)
                                .data(if viewer.admin { &*e.admin } else { &*e.public }),
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                snapshot_event(&s.store, viewer.admin)
                            }
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                    _ = async {
                        match revocations.as_mut() {
                            Some(r) => {
                                let _ = r.changed().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        if session_revoked(&s, &viewer) {
                            return None;
                        }
                        // 其他管理员登出不影响当前会话，继续等待下一个事件。
                        continue;
                    }
                    _ = shutdown.changed() => return None,
                };
                return Some((Ok(ev), (None, rx, shutdown, revocations, s, viewer)));
            }
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

pub async fn wall(State(s): State<Arc<AppState>>) -> ApiResult<Response> {
    let wall = blocking(move || s.store.wall()).await?.map_err(db_error)?;
    Ok(Json(&*wall).into_response())
}

pub async fn agent_detail(
    State(s): State<Arc<AppState>>,
    viewer: Viewer,
    AgentPath(id): AgentPath,
) -> ApiResult<Json<AgentDetailView>> {
    let detail = s.store.detail(&id).ok_or_else(ApiError::unknown_agent)?;
    Ok(viewer.json(detail))
}

#[derive(Deserialize)]
pub struct MetricsQuery {
    #[serde(default)]
    since_ms: u64,
    #[serde(default = "default_max_points")]
    max_points: usize,
}

fn default_max_points() -> usize {
    600
}

pub async fn metrics(
    State(s): State<Arc<AppState>>,
    AgentPath(id): AgentPath,
    Query(q): Query<MetricsQuery>,
) -> ApiResult<Json<MetricSeries>> {
    let max_points = q.max_points.clamp(1, 5000);
    match blocking(move || s.store.metrics(&id, q.since_ms, max_points)).await? {
        None => Err(ApiError::unknown_agent()),
        Some(r) => r.map(Json).map_err(db_error),
    }
}
