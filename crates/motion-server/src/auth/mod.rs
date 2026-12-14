//! 认证与会话：OIDC 登录、管理员会话存储、Cookie 与令牌工具。

mod oidc;
mod session;

use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

pub use oidc::{LoginError, Oidc, OidcConfig, safe_return_to};
pub use session::SessionStore;

pub const SESSION_COOKIE: &str = "motion_session";
pub const LOGIN_COOKIE: &str = "motion_login";

/// 会话令牌只在 Cookie 中出现；服务端（内存与数据库）只保存它的 SHA-256。
pub fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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

/// 生成 `Set-Cookie` 值。`max_age_s = 0` 表示删除。
pub fn set_cookie(
    name: &str,
    value: &str,
    path: &str,
    max_age_s: u64,
    same_site: &str,
    secure: bool,
) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{name}={value}; Path={path}; Max-Age={max_age_s}; HttpOnly; SameSite={same_site}{secure}"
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
