//! 上报客户端：阻塞 HTTP（ureq，连接复用），请求体 gzip 压缩，错误按处理方式分类。

use std::io::Write;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use motion_proto::{API_PREFIX, ErrorBody, Hello, HelloAck, Report, ReportAck, error_code};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// 小于此大小的请求体不压缩（gzip 头尾约 20 字节，收益为负）。
const GZIP_THRESHOLD: usize = 512;
const MAX_RESPONSE: u64 = 1 << 20;
const JSON_BUF_CAP: usize = 16 * 1024;
const GZ_BUF_CAP: usize = 4 * 1024;
const SHRINK_THRESHOLD: usize = 64 * 1024;

#[derive(Debug)]
pub enum SendError {
    /// 网络错误或 5xx：保留数据，稍后重试。
    Retry(String),
    /// server 不认识该 agent：重新 Hello 后重试。
    UnknownAgent,
    /// token 错误：保留数据并退避，等待运维修正配置。
    Unauthorized,
    /// 其他 4xx：数据本身有问题，重试无意义，丢弃。
    Rejected(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Retry(m) => write!(f, "temporary failure: {m}"),
            SendError::UnknownAgent => write!(f, "agent not registered"),
            SendError::Unauthorized => write!(f, "unauthorized (check --token)"),
            SendError::Rejected(m) => write!(f, "rejected by server: {m}"),
        }
    }
}

pub trait Transport {
    fn hello(&mut self, id: &str, hello: &Hello) -> Result<HelloAck, SendError>;
    fn report(&mut self, id: &str, report: &Report) -> Result<ReportAck, SendError>;
}

pub struct Client {
    http: ureq::Agent,
    base: String,
    auth: Option<String>,
    json: Vec<u8>,
    gz: Vec<u8>,
}

impl Client {
    pub fn new(server: &str, token: Option<&str>, timeout: Duration) -> Self {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .user_agent(concat!("motion-agent/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            http,
            base: format!("{}{}", server.trim_end_matches('/'), API_PREFIX),
            auth: token.map(|t| format!("Bearer {t}")),
            json: Vec::with_capacity(JSON_BUF_CAP),
            gz: Vec::with_capacity(GZ_BUF_CAP),
        }
    }

    fn send<T: Serialize, R: DeserializeOwned>(
        &mut self,
        put: bool,
        path: &str,
        body: &T,
    ) -> Result<R, SendError> {
        // 序列化与压缩都复用缓冲区。
        self.json.clear();
        serde_json::to_writer(&mut self.json, body)
            .map_err(|e| SendError::Rejected(e.to_string()))?;
        let gzip = self.json.len() >= GZIP_THRESHOLD;
        if gzip {
            self.gz.clear();
            // 最快压缩级别：对 JSON 已有约 8 倍压缩率，CPU 开销最低。
            let mut enc = GzEncoder::new(&mut self.gz, Compression::fast());
            enc.write_all(&self.json)
                .and_then(|_| enc.finish().map(|_| ()))
                .map_err(|e| SendError::Retry(e.to_string()))?;
        }
        let payload: &[u8] = if gzip { &self.gz } else { &self.json };

        let url = format!("{}{path}", self.base);
        let mut req = if put {
            self.http.put(&url)
        } else {
            self.http.post(&url)
        }
        .header("Content-Type", "application/json");
        if gzip {
            req = req.header("Content-Encoding", "gzip");
        }
        if let Some(auth) = &self.auth {
            req = req.header("Authorization", auth);
        }

        let res = req.send(payload);
        // 避免某次大进程快照后复用缓冲永久抬高常驻内存。
        if self.json.capacity() > SHRINK_THRESHOLD {
            self.json.clear();
            self.json.shrink_to(JSON_BUF_CAP);
        }
        if self.gz.capacity() > SHRINK_THRESHOLD {
            self.gz.clear();
            self.gz.shrink_to(GZ_BUF_CAP);
        }
        let mut resp = res.map_err(|e| SendError::Retry(e.to_string()))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE)
            .read_to_vec()
            .map_err(|e| SendError::Retry(e.to_string()))?;

        if (200..300).contains(&status) {
            return serde_json::from_slice(&bytes)
                .map_err(|e| SendError::Retry(format!("bad response: {e}")));
        }
        let err: Option<ErrorBody> = serde_json::from_slice(&bytes).ok();
        let code = err.as_ref().map(|e| e.error.code.as_str());
        let message = err.as_ref().map_or_else(
            || format!("HTTP {status}"),
            |e| format!("HTTP {status} {}: {}", e.error.code, e.error.message),
        );
        Err(match (status, code) {
            (404, Some(error_code::UNKNOWN_AGENT)) => SendError::UnknownAgent,
            (401, _) => SendError::Unauthorized,
            // 达到主机上限（503）及 5xx / 408 / 429 属于服务端或网络临时问题，稍后重试。
            (500..=599, _) | (408 | 429, _) => SendError::Retry(message),
            _ => SendError::Rejected(message),
        })
    }
}

impl Transport for Client {
    fn hello(&mut self, id: &str, hello: &Hello) -> Result<HelloAck, SendError> {
        self.send(true, &format!("/agents/{id}"), hello)
    }

    fn report(&mut self, id: &str, report: &Report) -> Result<ReportAck, SendError> {
        self.send(false, &format!("/agents/{id}/reports"), report)
    }
}
