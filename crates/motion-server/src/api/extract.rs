//! Axum 请求提取器：访问者身份、管理员鉴权、agent 鉴权、来源 IP 与路径 ID 校验。

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Path};
use axum::http::header;
use axum::http::request::Parts;
use motion_proto::{Redact, is_valid_agent_id};
use serde::Serialize;

use super::AppState;
use super::error::{ApiError, ApiResult};
use crate::auth::{self, constant_time_eq, token_hash};

fn bearer(parts: &Parts) -> Option<&str> {
    parts
        .headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// 当前访问者。凭据缺失或无效时为公开身份，不会报错。
pub struct Viewer {
    pub admin: bool,
    pub email: Option<String>,
    /// 通过会话 Cookie 认证时为会话令牌的哈希，SSE 连接据此在退出登录后断开。
    pub(super) session: Option<String>,
}

impl Viewer {
    /// 按当前访问者身份统一执行公开裁剪并返回 JSON，避免处理函数漏调 `redact()`。
    pub fn json<T: Redact + Serialize>(&self, mut body: T) -> Json<T> {
        if !self.admin {
            body.redact();
        }
        Json(body)
    }
}

impl FromRequestParts<Arc<AppState>> for Viewer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, s: &Arc<AppState>) -> Result<Self, Infallible> {
        if let (Some(given), Some(want)) = (bearer(parts), s.admin_token.as_deref())
            && constant_time_eq(given.as_bytes(), want.as_bytes())
        {
            return Ok(Viewer {
                admin: true,
                email: None,
                session: None,
            });
        }
        if let Some(token) = auth::get_cookie(&parts.headers, auth::SESSION_COOKIE) {
            let hash = token_hash(token);
            if let Some(email) = s.sessions.email(&hash) {
                return Ok(Viewer {
                    admin: true,
                    email: Some(email),
                    session: Some(hash),
                });
            }
        }
        Ok(Viewer {
            admin: false,
            email: None,
            session: None,
        })
    }
}

/// 仅管理员可调用的接口。
pub struct AdminAuth;

impl FromRequestParts<Arc<AppState>> for AdminAuth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &Arc<AppState>) -> ApiResult<Self> {
        let Ok(v) = Viewer::from_request_parts(parts, s).await;
        if v.admin {
            Ok(AdminAuth)
        } else {
            Err(ApiError::unauthorized("administrator login required"))
        }
    }
}

/// agent 上报凭据。未配置 `--agent-token` 时放行。
pub struct AgentAuth;

impl FromRequestParts<Arc<AppState>> for AgentAuth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &Arc<AppState>) -> ApiResult<Self> {
        let Some(want) = s.agent_token.as_deref() else {
            return Ok(AgentAuth);
        };
        match bearer(parts) {
            Some(t) if constant_time_eq(t.as_bytes(), want.as_bytes()) => Ok(AgentAuth),
            _ => Err(ApiError::unauthorized("missing or invalid agent token")),
        }
    }
}

/// 客户端地址：通常是连接的对端；配置了 `client_ip_header` 且连接来自本机回环（反向代理）时，
/// 取该请求头里的地址。没有连接信息（如进程内测试）时为 `None`。
pub struct RemoteAddr(pub Option<IpAddr>);

impl FromRequestParts<Arc<AppState>> for RemoteAddr {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Infallible> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        let forwarded = match (&state.client_ip_header, peer) {
            // 双栈监听 [::] 时来自 IPv4 本机代理的连接为 ::ffff:127.0.0.1，需先规范化。
            (Some(name), Some(ip)) if ip.to_canonical().is_loopback() => parts
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                // X-Forwarded-For 形式取第一个（最初的客户端；部署时应由反向代理覆写/净化该头）。
                .and_then(|v| v.split(',').next())
                .and_then(|v| v.trim().parse::<IpAddr>().ok()),
            _ => None,
        };
        Ok(RemoteAddr(forwarded.or(peer)))
    }
}

/// 路径参数 `{id}`，按 [`is_valid_agent_id`] 统一校验。
pub struct AgentPath(pub String);

impl FromRequestParts<Arc<AppState>> for AgentPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> ApiResult<Self> {
        let Path(id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::bad_request("missing agent id"))?;
        if is_valid_agent_id(&id) {
            Ok(Self(id))
        } else {
            Err(ApiError::invalid_agent_id())
        }
    }
}
