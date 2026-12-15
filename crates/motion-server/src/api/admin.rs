//! 仅管理员可调用的接口：进程列表与删除主机。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use super::AppState;
use super::error::{ApiError, ApiResult};
use super::extract::{AdminAuth, AgentPath};
use crate::store::ProcessListView;

pub async fn processes(
    State(s): State<Arc<AppState>>,
    _: AdminAuth,
    AgentPath(id): AgentPath,
) -> ApiResult<Json<ProcessListView>> {
    let list = s.store.processes(&id).ok_or_else(ApiError::unknown_agent)?;
    Ok(Json(list))
}

pub async fn remove_agent(
    State(s): State<Arc<AppState>>,
    _: AdminAuth,
    AgentPath(id): AgentPath,
) -> ApiResult<StatusCode> {
    if s.store.remove(&id) {
        tracing::info!(agent = %id, "agent removed");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::unknown_agent())
    }
}
