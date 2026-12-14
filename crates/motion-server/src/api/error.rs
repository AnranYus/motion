//! 统一错误响应与 JSON 请求体解析。

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use motion_proto::{API_PREFIX, ErrorBody, ErrorDetail, error_code};
use serde::de::DeserializeOwned;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, error_code::NOT_FOUND, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            error_code::INTERNAL,
            message,
        )
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, error_code::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, error_code::UNAUTHORIZED, message)
    }

    pub fn invalid_agent_id() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            error_code::INVALID_AGENT_ID,
            "agent id must be 1-64 chars of [A-Za-z0-9._-]",
        )
    }

    pub fn unknown_agent() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            error_code::UNKNOWN_AGENT,
            format!("agent is not registered; send PUT {API_PREFIX}/agents/{{id}} first"),
        )
    }
}

impl From<crate::store::StoreError> for ApiError {
    fn from(e: crate::store::StoreError) -> Self {
        match e {
            crate::store::StoreError::UnknownAgent => Self::unknown_agent(),
            crate::store::StoreError::TooManyAgents => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                error_code::TOO_MANY_AGENTS,
                "agent limit reached",
            ),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.code.into(),
                message: self.message,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// 用统一的错误格式读取并解析 JSON 请求体（axum 自带的拒绝信息是纯文本）。
pub fn parse_json<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> ApiResult<T> {
    let body = body.map_err(|e| {
        let code = if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            error_code::PAYLOAD_TOO_LARGE
        } else {
            error_code::BAD_REQUEST
        };
        ApiError::new(e.status(), code, e.body_text())
    })?;
    serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid JSON body: {e}")))
}

pub fn db_error(e: crate::db::DbError) -> ApiError {
    tracing::error!("database query failed: {e}");
    ApiError::internal("database query failed")
}
