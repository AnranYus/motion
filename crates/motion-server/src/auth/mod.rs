//! 认证与会话：OIDC 登录、管理员会话存储、Cookie 与令牌工具。

mod oidc;
mod session;

use std::fmt::Write as _;

use axum::http::{HeaderMap, HeaderValue};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use motion_proto::API_PREFIX;
use sha2::{Digest, Sha256};

pub use oidc::{LoginError, Oidc, OidcConfig};
pub use session::SessionStore;

pub const SESSION_COOKIE: &str = "motion_session";
pub const LOGIN_COOKIE: &str = "motion_login";

#[derive(Debug, Clone, Copy)]
pub enum SameSite {
    Lax,
    Strict,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            SameSite::Lax => "Lax",
            SameSite::Strict => "Strict",
        }
    }
}

/// 将字节切片编码为小写十六进制字符串（一次预分配，无逐字节格式化开销）。
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// 会话令牌只在 Cookie 中出现；服务端（内存与数据库）只保存它的 SHA-256。
pub fn token_hash(token: &str) -> String {
    hex_lower(&Sha256::digest(token.as_bytes()))
}

/// 生成密码学安全随机数并编码为 base64url。
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("system random source unavailable");
    URL_SAFE_NO_PAD.encode(buf)
}

/// 常量时间字节比较，用于比对静态 Bearer token。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn get_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// 生成 `Set-Cookie` 请求头值。`max_age_s = 0` 表示删除。
pub fn set_cookie(
    name: &str,
    value: &str,
    path: &str,
    max_age_s: u64,
    same_site: SameSite,
    secure: bool,
) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    let raw = format!(
        "{name}={value}; Path={path}; Max-Age={max_age_s}; HttpOnly; SameSite={}{secure}",
        same_site.as_str()
    );
    HeaderValue::from_str(&raw).expect("cookie header contains valid ASCII")
}

/// OIDC 登录 state 短期 Cookie（仅在回调路径发送，跨站跳回需要 `Lax`）。
pub fn login_cookie(value: &str, max_age_s: u64, secure: bool) -> HeaderValue {
    let path = format!("{API_PREFIX}/auth");
    set_cookie(LOGIN_COOKIE, value, &path, max_age_s, SameSite::Lax, secure)
}

/// 管理员会话 Cookie（全站有效，`Strict`）。
pub fn session_cookie(value: &str, max_age_s: u64, secure: bool) -> HeaderValue {
    set_cookie(
        SESSION_COOKIE,
        value,
        "/",
        max_age_s,
        SameSite::Strict,
        secure,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cookies() {
        let mut h = HeaderMap::new();
        h.insert("cookie", "a=1; motion_session=tok; b=2".parse().unwrap());
        assert_eq!(get_cookie(&h, SESSION_COOKIE), Some("tok"));
        assert_eq!(get_cookie(&h, "missing"), None);
    }

    #[test]
    fn compares_tokens_in_constant_time() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"short"));
    }
}
