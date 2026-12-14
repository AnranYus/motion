//! 公开查询与实时推送接口（按访问者身份裁剪仅管理员字段）。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use motion_proto::{API_VERSION, AgentDetail, Health, MetricSeries, Overview};
use serde::Deserialize;
use tokio::sync::broadcast;

use super::error::{ApiError, ApiResult, db_error};
use super::extract::{AgentPath, Viewer};
use super::{AppState, blocking};
use crate::store::Store;

pub async fn health(State(s): State<Arc<AppState>>, viewer: Viewer) -> Json<Health> {
    let mut h = Health {
        status: "ok".into(),
        api_version: API_VERSION,
        version: Some(env!("CARGO_PKG_VERSION").into()),
        uptime_s: Some(s.store.uptime().as_secs()),
        agents: Some(s.store.len()),
    };
    if !viewer.admin {
        h.redact();
    }
    Json(h)
}

fn overview_for(store: &Store, admin: bool) -> Overview {
    let mut o = store.overview();
    if !admin {
        o.redact();
    }
    o
}

pub async fn list_agents(State(s): State<Arc<AppState>>, viewer: Viewer) -> Json<Overview> {
    Json(overview_for(&s.store, viewer.admin))
}

fn snapshot_event(store: &Store, admin: bool) -> SseEvent {
    let data = serde_json::to_string(&overview_for(store, admin)).unwrap_or_default();
    SseEvent::default().event("snapshot").data(data)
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
    let init = (Some(first), rx, shutdown, s, viewer);
    let stream = futures_util::stream::unfold(
        init,
        |(first, mut rx, mut shutdown, s, viewer)| async move {
            if let Some(ev) = first {
                return Some((Ok(ev), (None, rx, shutdown, s, viewer)));
            }
            if *shutdown.borrow() {
                return None;
            }
            let ev = tokio::select! {
                r = rx.recv() => match r {
                    Ok(e) => {
                        if viewer.session.as_deref().is_some_and(|h| s.sessions.email(h).is_none()) {
                            return None;
                        }
                        SseEvent::default().event(e.name).data(if viewer.admin { &*e.admin } else { &*e.public })
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => snapshot_event(&s.store, viewer.admin),
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
                _ = shutdown.changed() => return None,
            };
            Some((Ok(ev), (None, rx, shutdown, s, viewer)))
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
) -> ApiResult<Json<AgentDetail>> {
    let mut detail = s.store.detail(&id).ok_or_else(ApiError::unknown_agent)?;
    if !viewer.admin {
        detail.redact();
    }
    Ok(Json(detail))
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
