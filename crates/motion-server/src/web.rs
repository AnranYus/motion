//! 内嵌前端。
//!
//! release 构建时 `web/dist/` 被编译进二进制，部署只需一个文件；
//! debug 构建时 rust-embed 直接从磁盘读取，改前端无需重新编译 server。
//!
//! 前端以后用任意工具（如 Vite）构建到 `web/dist/` 即可：
//! - `index.html` 不缓存，保证发布后立即生效；
//! - `assets/` 下的文件名应带内容哈希，按不可变资源长期缓存；
//! - 其余文件（如 `js/` 下的模块）不缓存，每次用 ETag 校验，未变化时返回 304；
//! - 其余未知路径回退到 `index.html`，支持前端路由（SPA）。

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::{EmbeddedFile, RustEmbed};

use crate::api::ApiError;
use crate::auth::hex_lower;

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct Assets;

pub async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return ApiError::not_found("unknown API version or endpoint").into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };

    match Assets::get(path) {
        Some(f) => file(path, f, &headers),
        // 带扩展名的路径视为资源文件，不回退，避免把 index.html 当成 JS/CSS 返回。
        None if path.rsplit('/').next().is_some_and(|n| n.contains('.')) => {
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
        None => match Assets::get("index.html") {
            Some(f) => file("index.html", f, &headers),
            None => (StatusCode::NOT_FOUND, "frontend not built").into_response(),
        },
    }
}

/// 匹配 `If-None-Match`：支持逗号列表、弱 ETag（`W/"..."`）与 `*`（兼容反向代理 gzip 改写）。
fn etag_matches(req: &HeaderMap, etag: &str) -> bool {
    req.get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

fn file(path: &str, f: EmbeddedFile, req: &HeaderMap) -> Response {
    let hash = f.metadata.sha256_hash();
    let etag = format!("\"{}\"", hex_lower(&hash[..8]));
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    let mut h = HeaderMap::new();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }

    if etag_matches(req, &etag) {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    if let Ok(v) = HeaderValue::from_str(f.metadata.mimetype()) {
        h.insert(header::CONTENT_TYPE, v);
    }
    (h, f.data).into_response()
}
