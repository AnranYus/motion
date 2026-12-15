//! HTTP 路由：`/api/v1/*`。
//!
//! 访问分两级：
//! - **公开**：总览、实时推送、压力墙、主机详情与历史。按访问者身份裁剪字段，
//!   IP、内核版本、agent 版本、原始上报只对管理员返回（规则见 `motion_proto` 各类型的 `redact()`）。
//! - **管理员**：进程列表、删除主机，以及上述接口的完整字段。凭据为 OAuth 登录后的会话 Cookie，
//!   或供脚本使用的 `Authorization: Bearer <admin token>`。两者都未配置时没有人是管理员。
//!
//! agent 上报（`PUT /agents/{id}`、`POST /agents/{id}/reports`）使用独立的 agent token，
//! 它是机器凭据，与上面两级无关；未配置时上报接口不鉴权。

mod admin;
mod auth;
mod error;
mod extract;
mod ingest;
mod query;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum::routing::{get, post};
use tokio::sync::watch;

use crate::auth::{Oidc, SessionStore};
use crate::db::{Db, DbError};
use crate::store::{Store, StoreConfig};

pub use error::{ApiError, ApiResult};

pub struct AppState {
    db: Arc<Db>,
    pub store: Store,
    pub sessions: SessionStore,
    pub agent_token: Option<String>,
    pub admin_token: Option<String>,
    pub oidc: Option<Oidc>,
    /// 部署在反向代理后面时，携带真实客户端地址的请求头（小写）。
    /// 只有来自本机回环地址（即反向代理）的连接才采信，防止直连时被伪造。
    pub client_ip_header: Option<header::HeaderName>,
    /// 置为 true 时所有 SSE 连接结束，优雅退出才不会被长连接卡住。
    pub shutdown: watch::Sender<bool>,
}

impl AppState {
    /// 打开数据库并初始化主机状态与会话存储（共用同一个 SQLite 写线程）。
    pub fn open(cfg: StoreConfig, db_path: &Path) -> Result<Self, DbError> {
        let (db, agents, sessions) = Db::open(db_path, cfg.metrics_retention)?;
        let n = agents.len();
        let db = Arc::new(db);
        let store = Store::from_db(cfg, db.clone(), agents);
        let sessions = SessionStore::new(db.clone(), sessions);
        tracing::info!("loaded {n} agents from {}", db_path.display());
        Ok(Self {
            db,
            store,
            sessions,
            agent_token: None,
            admin_token: None,
            oidc: None,
            client_ip_header: None,
            shutdown: watch::channel(false).0,
        })
    }

    pub fn with_agent_token(mut self, token: Option<String>) -> Self {
        self.agent_token = token.filter(|t| !t.is_empty());
        self
    }

    pub fn with_admin_token(mut self, token: Option<String>) -> Self {
        self.admin_token = token.filter(|t| !t.is_empty());
        self
    }

    pub fn with_oidc(mut self, oidc: Option<Oidc>) -> Self {
        self.oidc = oidc;
        self
    }

    pub fn with_client_ip_header(mut self, name: Option<header::HeaderName>) -> Self {
        self.client_ip_header = name;
        self
    }

    /// 优雅退出：结束共享 SQLite 写线程并等待所有写入落盘。
    pub fn close(&self) {
        self.db.close();
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/health", get(query::health))
        .route("/agents", get(query::list_agents))
        .route("/stream", get(query::stream))
        .route("/wall", get(query::wall))
        .route(
            "/agents/{id}",
            get(query::agent_detail)
                .put(ingest::hello)
                .delete(admin::remove_agent),
        )
        .route("/agents/{id}/reports", post(ingest::report))
        .route("/agents/{id}/processes", get(admin::processes))
        .route("/agents/{id}/metrics", get(query::metrics))
        .route("/auth/session", get(auth::session))
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .route("/auth/logout", post(auth::logout))
        .fallback(|| async { ApiError::not_found("no such endpoint") })
}

/// 在阻塞线程池中执行数据库查询，避免占用异步工作线程。
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(format!("query task failed: {e}")))
}
