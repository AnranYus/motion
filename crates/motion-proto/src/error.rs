//! 统一错误响应体与错误码常量。

use serde::{Deserialize, Serialize};

/// 错误响应体：`{"error": {"code": "...", "message": "..."}}`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
}

/// 机器可读的错误码。
pub mod error_code {
    /// 未登录或凭据无效；该接口需要管理员身份。
    pub const UNAUTHORIZED: &str = "unauthorized";
    pub const INVALID_AGENT_ID: &str = "invalid_agent_id";
    /// agent 未注册（或 server 重启后丢失状态），agent 应重新发送 Hello。
    pub const UNKNOWN_AGENT: &str = "unknown_agent";
    pub const TOO_MANY_AGENTS: &str = "too_many_agents";
    pub const BAD_REQUEST: &str = "bad_request";
    /// 请求体（解压后）超过上限。
    pub const PAYLOAD_TOO_LARGE: &str = "payload_too_large";
    pub const NOT_FOUND: &str = "not_found";
    pub const INTERNAL: &str = "internal";
}
