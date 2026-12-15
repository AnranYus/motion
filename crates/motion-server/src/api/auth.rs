//! 管理员登录接口：`/auth/{session,login,callback,logout}`。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use motion_proto::{Session, error_code};
use serde::Deserialize;

use super::AppState;
use super::error::{ApiError, ApiResult};
use super::extract::Viewer;
use crate::auth::{self, LoginError, Oidc, token_hash};

pub async fn session(State(s): State<Arc<AppState>>, viewer: Viewer) -> impl IntoResponse {
    let body = Session {
        admin: viewer.admin,
        email: viewer.email,
        login_available: s.oidc.is_some(),
        agent_token: viewer.admin.then(|| s.agent_token.clone()).flatten(),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(body))
}

/// 跳转响应。登录相关的响应都不允许缓存。
fn redirect(location: &str, cookies: &[HeaderValue]) -> Response {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(location) {
        h.insert(header::LOCATION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for c in cookies {
        h.append(header::SET_COOKIE, c.clone());
    }
    (StatusCode::SEE_OTHER, h).into_response()
}

#[derive(Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    return_to: String,
}

/// 跳转到 OAuth 提供方。state 同时写入只在回调路径上发送的短期 Cookie。
pub async fn login(
    State(s): State<Arc<AppState>>,
    Query(q): Query<LoginQuery>,
) -> ApiResult<Response> {
    let oidc = s
        .oidc
        .as_ref()
        .ok_or_else(|| ApiError::not_found("login is not configured on this server"))?;
    let (url, state) = oidc.begin(&q.return_to).await.map_err(|e| {
        tracing::error!("cannot start login: {e}");
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            error_code::INTERNAL,
            "login provider is unavailable",
        )
    })?;
    let cookie = auth::login_cookie(&state, oidc.login_ttl().as_secs(), oidc.secure_cookies());
    Ok(redirect(&url, &[cookie]))
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// 提供方回调。结果通过跳转回页面并附带 `?login_error=` 告知前端。
pub async fn callback(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let oidc = s
        .oidc
        .as_ref()
        .ok_or_else(|| ApiError::not_found("login is not configured on this server"))?;
    let secure = oidc.secure_cookies();
    let clear_login = auth::login_cookie("", 0, secure);
    let fail = |reason: &str| {
        redirect(
            &format!("/?login_error={reason}"),
            std::slice::from_ref(&clear_login),
        )
    };

    if q.error.is_some() {
        return Ok(fail("denied"));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Ok(fail("invalid"));
    };
    // state 必须与发起登录的浏览器一致，否则可能是攻击者诱导受害者登录攻击者的账号。
    if auth::get_cookie(&headers, auth::LOGIN_COOKIE) != Some(state.as_str()) {
        return Ok(fail("invalid"));
    }
    match oidc.finish(&state, &code).await {
        Ok((email, return_to)) => {
            let ttl = oidc.session_ttl();
            let token = s.sessions.create(&email, ttl);
            tracing::info!(%email, "administrator logged in");
            let session = auth::session_cookie(&token, ttl.as_secs(), secure);
            Ok(redirect(&return_to, &[session, clear_login]))
        }
        Err(LoginError::NotAdmin(email)) => {
            tracing::warn!(%email, "login rejected: not an administrator");
            Ok(fail("forbidden"))
        }
        Err(LoginError::InvalidState) => Ok(fail("invalid")),
        Err(LoginError::Failed(e)) => {
            tracing::warn!("login failed: {e}");
            Ok(fail("failed"))
        }
    }
}

pub async fn logout(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::get_cookie(&headers, auth::SESSION_COOKIE) {
        s.sessions.delete(&token_hash(token));
    }
    let secure = s.oidc.as_ref().is_some_and(Oidc::secure_cookies);
    let clear = auth::session_cookie("", 0, secure);
    let mut h = HeaderMap::new();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::SET_COOKIE, clear);
    (StatusCode::NO_CONTENT, h).into_response()
}
