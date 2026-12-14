//! agent 上报接口：`PUT /agents/{id}` 与 `POST /agents/{id}/reports`。

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use motion_proto::{Hello, HelloAck, Report, ReportAck};

use super::AppState;
use super::error::{ApiResult, parse_json};
use super::extract::{AgentAuth, AgentPath, RemoteAddr};

pub async fn hello(
    State(s): State<Arc<AppState>>,
    _: AgentAuth,
    RemoteAddr(remote): RemoteAddr,
    AgentPath(id): AgentPath,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<HelloAck>> {
    let hello: Hello = parse_json(body)?;
    let ack = s.store.hello(&id, hello, remote)?;
    tracing::info!(agent = %id, "agent registered");
    Ok(Json(ack))
}

pub async fn report(
    State(s): State<Arc<AppState>>,
    _: AgentAuth,
    RemoteAddr(remote): RemoteAddr,
    AgentPath(id): AgentPath,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<ReportAck>> {
    let report: Report = parse_json(body)?;
    Ok(Json(s.store.report(&id, report, remote)?))
}
