//! 管理员登录：OpenID Connect 授权码流程 + PKCE，接入 Google 等公开的 OAuth 服务。
//!
//! 流程：
//! 1. `GET /auth/login`：生成 state / nonce / PKCE，记在内存里，并把 state 写入浏览器 Cookie，
//!    然后跳转到提供方的授权页。
//! 2. `GET /auth/callback`：核对 state 与 Cookie（防止登录 CSRF），用授权码向提供方换取 ID Token，
//!    校验签发方、受众、过期时间、nonce 与邮箱验证状态，邮箱在管理员白名单中才创建会话。
//!
//! ID Token 由 server 通过 TLS 直接从提供方的 token 端点取得，按 OIDC Core 3.1.3.7 可凭 TLS
//! 确认来源，因此不再校验 JWT 签名（不需要拉取 JWKS 与引入 JWT 库）。
//! 为保证这一点，issuer 必须是 https（仅允许本机回环地址使用 http，供测试）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use motion_proto::API_PREFIX;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::random_token;
use crate::clock::now_ms;

/// 从跳转到提供方到回调的最长时间。
const LOGIN_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 10_000;
/// 允许的时钟偏差。
const CLOCK_SKEW_S: u64 = 60;

#[derive(Debug, Clone)]
pub struct OidcConfig {
    /// 如 `https://accounts.google.com`。
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    /// 浏览器访问 server 的外部地址（如 `https://monitor.example.com`），用于拼回调地址。
    pub public_url: String,
    /// 管理员邮箱白名单（不区分大小写）。
    pub admin_emails: Vec<String>,
    pub session_ttl: Duration,
}

#[derive(Debug)]
struct Endpoints {
    issuer: String,
    authorization: String,
    token: String,
}

struct Pending {
    verifier: String,
    nonce: String,
    return_to: String,
    created: Instant,
}

#[derive(Debug, PartialEq)]
pub enum LoginError {
    /// state 不存在、过期或与 Cookie 不符。
    InvalidState,
    /// 登录成功，但该邮箱不是管理员。
    NotAdmin(String),
    /// 提供方返回错误或 ID Token 校验失败。
    Failed(String),
}

pub struct Oidc {
    cfg: OidcConfig,
    http: reqwest::Client,
    endpoints: tokio::sync::Mutex<Option<Arc<Endpoints>>>,
    pending: Mutex<HashMap<String, Pending>>,
}

fn trim_slash(s: &str) -> &str {
    s.trim_end_matches('/')
}

/// 只允许合法的 https URL；本机回环地址（localhost / 127.0.0.1 / ::1）可以用 http，便于开发与测试。
fn secure_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

fn http_url(raw: &str) -> bool {
    reqwest::Url::parse(raw)
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

impl Oidc {
    pub fn new(mut cfg: OidcConfig) -> Result<Self, String> {
        if !secure_url(&cfg.issuer) {
            return Err(format!("OIDC issuer must use https: {}", cfg.issuer));
        }
        if !http_url(&cfg.public_url) {
            return Err(format!(
                "--public-url must be an absolute http(s) URL: {}",
                cfg.public_url
            ));
        }
        cfg.admin_emails = cfg
            .admin_emails
            .into_iter()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        if cfg.admin_emails.is_empty() {
            return Err("OIDC login requires at least one --admin-email".into());
        }
        // 禁止自动跟随重定向：防止 token_endpoint 被降级为 http 或将 client_secret/code 转发到第三方。
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("motion-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            cfg,
            http,
            endpoints: tokio::sync::Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
        })
    }

    pub fn redirect_uri(&self) -> String {
        format!(
            "{}{}/auth/callback",
            trim_slash(&self.cfg.public_url),
            API_PREFIX
        )
    }

    /// 经 https 访问时 Cookie 才带 `Secure`。
    pub fn secure_cookies(&self) -> bool {
        self.cfg.public_url.starts_with("https://")
    }

    pub fn session_ttl(&self) -> Duration {
        self.cfg.session_ttl
    }

    pub fn login_ttl(&self) -> Duration {
        LOGIN_TTL
    }

    /// 读取提供方的 discovery 文档。成功后缓存；失败时下次登录再试，不影响 server 启动。
    async fn endpoints(&self) -> Result<Arc<Endpoints>, String> {
        let mut cached = self.endpoints.lock().await;
        if let Some(e) = &*cached {
            return Ok(e.clone());
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            trim_slash(&self.cfg.issuer)
        );
        let doc: Value = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("OIDC discovery failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("OIDC discovery returned invalid JSON: {e}"))?;
        let field = |k: &str| {
            doc[k]
                .as_str()
                .map(str::to_owned)
                .ok_or(format!("OIDC discovery is missing `{k}`"))
        };
        let e = Endpoints {
            issuer: field("issuer")?,
            authorization: field("authorization_endpoint")?,
            token: field("token_endpoint")?,
        };
        if trim_slash(&e.issuer) != trim_slash(&self.cfg.issuer) {
            return Err(format!(
                "OIDC discovery issuer mismatch: {} != {}",
                e.issuer, self.cfg.issuer
            ));
        }
        if !http_url(&e.authorization) {
            return Err(format!(
                "OIDC authorization endpoint must be http(s): {}",
                e.authorization
            ));
        }
        if !secure_url(&e.token) {
            return Err(format!("OIDC token endpoint must use https: {}", e.token));
        }
        let e = Arc::new(e);
        *cached = Some(e.clone());
        Ok(e)
    }

    /// 开始登录：返回 (提供方授权页地址, state)。
    pub async fn begin(&self, return_to: &str) -> Result<(String, String), String> {
        let ep = self.endpoints().await?;
        let state = random_token(16);
        let nonce = random_token(16);
        let verifier = random_token(32);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        {
            let mut pending = self.pending.lock().unwrap();
            pending.retain(|_, p| p.created.elapsed() < LOGIN_TTL);
            if pending.len() >= MAX_PENDING {
                return Err("too many pending logins".into());
            }
            pending.insert(
                state.clone(),
                Pending {
                    verifier,
                    nonce: nonce.clone(),
                    return_to: safe_return_to(return_to),
                    created: Instant::now(),
                },
            );
        }
        let redirect_uri = self.redirect_uri();
        let url = reqwest::Url::parse_with_params(
            &ep.authorization,
            &[
                ("response_type", "code"),
                ("client_id", self.cfg.client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("scope", "openid email"),
                ("state", state.as_str()),
                ("nonce", nonce.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_err(|e| format!("invalid authorization endpoint: {e}"))?;
        Ok((url.into(), state))
    }

    /// 完成登录：返回 (管理员邮箱, 登录后跳转的站内路径)。
    pub async fn finish(&self, state: &str, code: &str) -> Result<(String, String), LoginError> {
        let pending = self
            .pending
            .lock()
            .unwrap()
            .remove(state)
            .ok_or(LoginError::InvalidState)?;
        if pending.created.elapsed() >= LOGIN_TTL {
            return Err(LoginError::InvalidState);
        }
        let ep = self.endpoints().await.map_err(LoginError::Failed)?;
        let redirect_uri = self.redirect_uri();
        let resp = self
            .http
            .post(&ep.token)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", self.cfg.client_id.as_str()),
                ("client_secret", self.cfg.client_secret.as_str()),
                ("code_verifier", pending.verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| LoginError::Failed(format!("token request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| LoginError::Failed(format!("token response read failed: {e}")))?;
        let parsed: Result<Value, _> = serde_json::from_slice(&bytes);
        if !status.is_success() {
            let detail = parsed
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).chars().take(120).collect());
            return Err(LoginError::Failed(format!(
                "token endpoint returned {status}: {detail}"
            )));
        }
        let body =
            parsed.map_err(|e| LoginError::Failed(format!("token response is not JSON: {e}")))?;
        let id_token = body["id_token"]
            .as_str()
            .ok_or_else(|| LoginError::Failed("token response has no id_token".into()))?;
        let claims = decode_jwt_payload(id_token)
            .ok_or_else(|| LoginError::Failed("malformed id_token".into()))?;
        let email = validate_claims(
            &claims,
            &ep.issuer,
            &self.cfg.client_id,
            &pending.nonce,
            now_ms() / 1000,
        )
        .map_err(|e| LoginError::Failed(e.into()))?;
        if !self.cfg.admin_emails.contains(&email) {
            return Err(LoginError::NotAdmin(email));
        }
        Ok((email, pending.return_to))
    }
}

/// 只允许站内路径，防止登录后被跳转到外部网站（开放重定向）。
fn safe_return_to(path: &str) -> String {
    let ok = path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.contains(['\r', '\n']);
    if ok { path.to_owned() } else { "/".to_owned() }
}

fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let (_header, payload, _sig) = (parts.next()?, parts.next()?, parts.next()?);
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()
}

/// 校验 ID Token 的声明，返回小写邮箱。
fn validate_claims(
    c: &Value,
    issuer: &str,
    client_id: &str,
    nonce: &str,
    now_s: u64,
) -> Result<String, &'static str> {
    if c["iss"].as_str().map(trim_slash) != Some(trim_slash(issuer)) {
        return Err("id_token issuer mismatch");
    }
    let aud_ok = match &c["aud"] {
        Value::String(a) => a == client_id,
        Value::Array(a) => a.iter().any(|v| v.as_str() == Some(client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err("id_token audience mismatch");
    }
    if c["exp"]
        .as_u64()
        .is_none_or(|exp| exp.saturating_add(CLOCK_SKEW_S) < now_s)
    {
        return Err("id_token expired");
    }
    if c["nonce"].as_str() != Some(nonce) {
        return Err("id_token nonce mismatch");
    }
    // 部分提供方把 email_verified 编码为字符串。
    let verified = matches!(&c["email_verified"], Value::Bool(true))
        || c["email_verified"].as_str() == Some("true");
    if !verified {
        return Err("email is not verified by the provider");
    }
    c["email"]
        .as_str()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .ok_or("id_token has no email")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn return_to_is_site_local() {
        assert_eq!(safe_return_to("/hosts/a?x=1"), "/hosts/a?x=1");
        for bad in [
            "https://evil.com",
            "//evil.com",
            "/\\evil.com",
            "evil",
            "/a\r\nSet-Cookie: x",
        ] {
            assert_eq!(safe_return_to(bad), "/", "{bad}");
        }
    }

    #[test]
    fn only_https_or_loopback() {
        assert!(secure_url("https://accounts.google.com"));
        assert!(secure_url("http://127.0.0.1:8080/x"));
        assert!(secure_url("http://[::1]:8080/x"));
        assert!(secure_url("http://localhost"));
        assert!(!secure_url("http://accounts.google.com"));
        assert!(!secure_url("http://localhost.evil.com"));
        assert!(!secure_url("https://"));
        assert!(!secure_url("javascript:alert(1)"));
        assert!(!http_url("javascript:alert(1)"));
    }

    #[test]
    fn validates_claims() {
        let ok = json!({"iss": "https://accounts.google.com", "aud": "cid", "exp": 2000, "nonce": "n",
                        "email": "Admin@Example.com", "email_verified": true});
        assert_eq!(
            validate_claims(&ok, "https://accounts.google.com/", "cid", "n", 1000),
            Ok("admin@example.com".into())
        );
        let with = |k: &str, v: Value| {
            let mut c = ok.clone();
            c[k] = v;
            validate_claims(&c, "https://accounts.google.com", "cid", "n", 1000)
        };
        assert!(with("iss", json!("https://evil.com")).is_err());
        assert!(with("aud", json!("other")).is_err());
        assert!(with("aud", json!(["other", "cid"])).is_ok());
        assert!(with("exp", json!(900)).is_err());
        assert!(with("nonce", json!("x")).is_err());
        assert!(with("email_verified", json!(false)).is_err());
        assert!(with("email_verified", json!("true")).is_ok());
    }
}
