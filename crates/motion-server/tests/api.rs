use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use motion_proto::AgentDetail;
use motion_server::clock::now_ms;
use motion_server::store::StoreConfig;
use motion_server::{AppState, app};
use serde_json::{Value, json};
use tower::ServiceExt;

const AGENT: &str = "agent-secret";
const ADMIN: &str = "admin-secret";

struct Server {
    state: Arc<AppState>,
    _dir: tempfile::TempDir,
}

fn server() -> (Server, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::open(StoreConfig::default(), &dir.path().join("t.db"))
            .unwrap()
            .with_agent_token(Some(AGENT.into()))
            .with_admin_token(Some(ADMIN.into())),
    );
    let router = app(state.clone());
    (Server { state, _dir: dir }, router)
}

struct Resp {
    status: StatusCode,
    headers: header::HeaderMap,
    json: Value,
}

impl Resp {
    fn header(&self, name: header::HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
    fn cookies(&self) -> Vec<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect()
    }
}

fn request(method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    req.header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap()
}

async fn send(app: &axum::Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Resp {
        status,
        headers,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
    let r = send(app, request(method, uri, token, body)).await;
    let ctype = r.header(header::CONTENT_TYPE).unwrap_or("").to_owned();
    (r.status, r.json, ctype)
}

fn hello() -> Value {
    json!({
        "agent_version": "0.1.0",
        "name": "web-01",
        "tags": ["prod", "东京"],
        "ips": ["10.0.1.10"],
        "system": {
            "hostname": "ip-10-0-1-10", "os_name": "Ubuntu", "os_version": "24.04",
            "kernel_version": "6.8.0", "arch": "x86_64", "boot_time_s": 1_700_000_000u64,
            "cpu": { "logical_cores": 8, "physical_cores": 4, "brand": "Intel Xeon Gold 6338" },
            "memory_total": 16_000_000_000u64
        }
    })
}

fn report(seq: u64, t: u64, cpu: f64, version: u64) -> Value {
    json!({
        "seq": seq, "timestamp_ms": t, "config_version": version,
        "cpu": { "usage": cpu, "load_average": [0.8, 0.7, 0.6] },
        "memory": { "total": 1000, "used": 400, "available": 600 },
        "disks": [
            { "name": "sda", "total": 1000, "used": 500, "read_bps": 10, "write_bps": 20, "busy_percent": 1.0 },
            { "name": "sdb", "total": 1000, "used": 900, "read_bps": 1, "write_bps": 2, "busy_percent": 1.0 }
        ],
        "networks": [
            { "name": "eth0", "rx_bps": 100, "tx_bps": 10 },
            { "name": "lo", "is_loopback": true, "rx_bps": 9999, "tx_bps": 9999 }
        ],
        "gpus": [ { "name": "NVIDIA L40S", "vendor": "nvidia", "utilization": 92.0, "temperature": 76.0 } ]
    })
}

#[tokio::test]
async fn access_levels() {
    let (_srv, app) = server();
    // agent 上报需要 agent token；admin token 不能用于上报。
    let (s, b, _) = call(&app, "PUT", "/api/v1/agents/a1", None, Some(hello())).await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("unauthorized"))
    );
    assert_eq!(
        call(&app, "PUT", "/api/v1/agents/a1", Some(ADMIN), Some(hello()))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (_, ack, _) = call(&app, "PUT", "/api/v1/agents/a1", Some(AGENT), Some(hello())).await;
    let v = ack["config"]["version"].as_u64().unwrap();
    call(
        &app,
        "POST",
        "/api/v1/agents/a1/reports",
        Some(AGENT),
        Some(report(0, now_ms(), 10.0, v)),
    )
    .await;

    // 公开：能看状态与硬件，看不到 IP、内核、agent 版本与原始上报。
    let (s, ov, _) = call(&app, "GET", "/api/v1/agents", None, None).await;
    assert_eq!(s, StatusCode::OK);
    let a = &ov["agents"][0];
    assert_eq!(
        (a["name"].as_str(), a["hostname"].as_str()),
        (Some("web-01"), Some("ip-10-0-1-10")),
        "hostname is public"
    );
    assert!(a.get("ip").is_none());
    assert_eq!(a["gpu_names"], json!(["NVIDIA L40S"]));

    let (s, d, _) = call(&app, "GET", "/api/v1/agents/a1", None, None).await;
    assert_eq!(s, StatusCode::OK);
    for hidden in ["ip", "ips", "remote_addr", "agent_version", "report"] {
        assert!(d.get(hidden).is_none(), "{hidden} must not be public");
    }
    assert!(d["system"].get("kernel_version").is_none());
    assert_eq!(d["system"]["cpu"]["brand"], "Intel Xeon Gold 6338");
    assert_eq!(d["system"]["boot_time_s"], 1_700_000_000u64);
    assert_eq!(d["disks"][1]["used"], 900);
    assert_eq!(d["gpus"][0]["name"], "NVIDIA L40S");
    // 验证公开响应可严格反序列化回 AgentDetail（无重复 JSON key）。
    let decoded: AgentDetail = serde_json::from_value(d.clone()).unwrap();
    assert_eq!(decoded.summary.gpu_names, ["NVIDIA L40S"]);
    assert_eq!(decoded.gpus.len(), 1);

    for path in ["/api/v1/wall", "/api/v1/agents/a1/metrics"] {
        assert_eq!(
            call(&app, "GET", path, None, None).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    let (_, h, _) = call(&app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(h, json!({"status": "ok", "api_version": 1}));

    // 仅管理员：进程、删除。agent token 和错误的 token 都不算管理员。
    for token in [None, Some(AGENT), Some("wrong")] {
        assert_eq!(
            call(&app, "GET", "/api/v1/agents/a1/processes", token, None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "DELETE", "/api/v1/agents/a1", token, None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    // 管理员：完整字段，同样严格可反序列化回 AgentDetail。
    let (_, d, _) = call(&app, "GET", "/api/v1/agents/a1", Some(ADMIN), None).await;
    assert_eq!(d["ips"], json!(["10.0.1.10"]));
    assert_eq!(d["system"]["kernel_version"], "6.8.0");
    assert_eq!(d["agent_version"], "0.1.0");
    assert!(d["report"].is_object());
    let decoded: AgentDetail = serde_json::from_value(d).unwrap();
    assert!(decoded.report.is_some());

    let (_, h, _) = call(&app, "GET", "/api/v1/health", Some(ADMIN), None).await;
    assert_eq!(h["agents"], 1);
    let (_, sess, _) = call(&app, "GET", "/api/v1/auth/session", Some(ADMIN), None).await;
    assert_eq!(
        sess,
        json!({"admin": true, "login_available": false, "agent_token": AGENT})
    );
    for token in [None, Some(AGENT), Some("wrong")] {
        let (_, sess, _) = call(&app, "GET", "/api/v1/auth/session", token, None).await;
        assert_eq!(sess, json!({"admin": false, "login_available": false}));
    }
    let r = send(
        &app,
        request("GET", "/api/v1/auth/session", Some(ADMIN), None),
    )
    .await;
    assert_eq!(r.header(header::CACHE_CONTROL), Some("no-store"));
    // 未配置 OAuth 时没有登录入口。
    assert_eq!(
        call(&app, "GET", "/api/v1/auth/login", None, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn admin_session_omits_agent_token_when_unset_or_empty() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Arc::new(
        AppState::open(StoreConfig::default(), &dir.path().join("t.db"))
            .unwrap()
            .with_agent_token(Some(String::new()))
            .with_admin_token(Some(ADMIN.into())),
    ));
    let (s, sess, _) = call(&app, "GET", "/api/v1/auth/session", Some(ADMIN), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(sess, json!({"admin": true, "login_available": false}));
    assert!(sess.get("agent_token").is_none());
    // 空 agent_token 视为未配置，不鉴权。
    assert_eq!(
        call(&app, "PUT", "/api/v1/agents/a1", None, Some(hello()))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn no_admin_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(Arc::new(
        AppState::open(StoreConfig::default(), &dir.path().join("t.db")).unwrap(),
    ));
    assert_eq!(
        call(&app, "GET", "/api/v1/agents", None, None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "DELETE", "/api/v1/agents/x", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "DELETE", "/api/v1/agents/x", Some("anything"), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn full_flow() {
    let (srv, app) = server();

    // 未注册时上报 → unknown_agent，agent 据此重新 Hello。
    let (s, b, _) = call(
        &app,
        "POST",
        "/api/v1/agents/a1/reports",
        Some(AGENT),
        Some(report(0, 1, 0.0, 1)),
    )
    .await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("unknown_agent"))
    );

    let (s, ack, _) = call(&app, "PUT", "/api/v1/agents/a1", Some(AGENT), Some(hello())).await;
    assert_eq!(s, StatusCode::OK);
    let version = ack["config"]["version"].as_u64().unwrap();
    assert_eq!(
        ack["config"],
        json!({"version": version, "report_interval_ms": 5000, "process_interval_ms": 0, "process_limit": 0})
    );

    // 锚定在当前 15 分钟格内，避免跨整点 15 分钟边界导致两点落入不同格引起偶发失败。
    let bucket = 900_000u64;
    let now = now_ms();
    let bucket_start = (now / bucket) * bucket;
    let base = if now - bucket_start >= 10_000 {
        now - 10_000
    } else {
        bucket_start
    };
    for (i, cpu) in [12.5, 80.0].into_iter().enumerate() {
        let (s, ack, _) = call(
            &app,
            "POST",
            "/api/v1/agents/a1/reports",
            Some(AGENT),
            Some(report(i as u64, base + i as u64 * 5000, cpu, version)),
        )
        .await;
        assert_eq!(
            (s, ack),
            (StatusCode::OK, json!({})),
            "config unchanged → empty ack"
        );
    }

    // 总览：显示字段、状态、合计口径。
    let (_, ov, _) = call(&app, "GET", "/api/v1/agents", Some(ADMIN), None).await;
    assert_eq!(ov["report_interval_ms"], 5000);
    assert_eq!(ov["offline_after_ms"], 20_000);
    assert_eq!(
        ov["thresholds"]["disk"],
        json!({"warning": 85.0, "critical": 95.0})
    );
    let a = &ov["agents"][0];
    assert_eq!(a["name"], "web-01");
    assert_eq!(a["hostname"], "ip-10-0-1-10");
    assert_eq!(a["os"], "Ubuntu 24.04");
    assert_eq!(a["ip"], "10.0.1.10");
    assert_eq!(a["tags"], json!(["prod", "东京"]));
    assert_eq!(a["gpu_names"], json!(["NVIDIA L40S"]));
    // CPU 80% ≥ 75、最满的盘 90% ≥ 85，都未到严重阈值。
    assert_eq!(a["status"], "warning");
    let l = &a["latest"];
    assert_eq!(l["cpu"], 80.0);
    assert_eq!(l["memory"], 40.0);
    assert_eq!(l["disk"], 90.0, "fullest physical disk");
    assert_eq!(
        (l["disk_used"].as_u64(), l["disk_total"].as_u64()),
        (Some(1400), Some(2000))
    );
    assert_eq!(
        (l["rx_bps"].as_u64(), l["tx_bps"].as_u64()),
        (Some(100), Some(10)),
        "loopback excluded"
    );
    assert_eq!(l["gpu"], 92.0);
    assert_eq!(a["spark"]["cpu"], json!([12.5, 80.0]));
    assert_eq!(a["spark"]["gpu"], json!([92.0, 92.0]));

    // 详情：摘要 + 系统信息 + 每块盘/每块 GPU + 完整上报。
    let (_, d, _) = call(&app, "GET", "/api/v1/agents/a1", Some(ADMIN), None).await;
    assert_eq!(d["name"], "web-01");
    assert_eq!(d["system"]["cpu"]["brand"], "Intel Xeon Gold 6338");
    assert_eq!(d["disks"][1]["used"], 900);
    assert_eq!(d["report"]["disks"][1]["used"], 900);
    assert_eq!(d["ips"], json!(["10.0.1.10"]));

    // 历史
    srv.state.store.flush();
    let (_, m, _) = call(
        &app,
        "GET",
        &format!("/api/v1/agents/a1/metrics?since_ms={base}"),
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(m["t"], json!([base, base + 5000]));
    assert_eq!(m["cpu"], json!([12.5, 80.0]));
    assert_eq!(m["net_rx_bps"], json!([100, 100]));

    // 压力墙：四维混合模型（0.5*加权均值 + 0.5*单项最高，权重 CPU 35/内存 25/IO 20/网络 20）。
    // 点 0 (cpu=12.5, mem=40, io=1, net≈0) ≈ 27.29；点 1 (cpu=80, mem=40, io=1, net≈0) ≈ 59.10。
    // 平均 ≈ 43，峰值 ≈ 59。
    let (_, w, _) = call(&app, "GET", "/api/v1/wall", Some(ADMIN), None).await;
    assert_eq!(
        (w["buckets"].as_u64(), w["bucket_ms"].as_u64()),
        (Some(96), Some(900_000))
    );
    let row = &w["agents"][0];
    assert_eq!(row["id"], "a1");
    let cells = row["pressure"].as_array().unwrap();
    assert_eq!(cells.len(), 96);
    let last = cells.iter().rposition(|v| !v.is_null()).unwrap();
    assert_eq!(
        (cells[last].as_u64(), row["peak"][last].as_u64()),
        (Some(43), Some(59))
    );
    assert_eq!(row["uptime"], 100.0);

    // 删除
    assert_eq!(
        call(&app, "DELETE", "/api/v1/agents/a1", Some(ADMIN), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "GET", "/api/v1/agents/a1", Some(ADMIN), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

/// 读取 SSE 流直到拿到 `n` 个事件，返回 (事件名, JSON)。
async fn read_events(body: &mut Body, n: usize) -> Vec<(String, Value)> {
    let mut buf = String::new();
    let mut out = Vec::new();
    while out.len() < n {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("sse timeout")
            .unwrap()
            .unwrap();
        if let Ok(data) = frame.into_data() {
            buf.push_str(std::str::from_utf8(&data).unwrap());
        }
        while let Some(end) = buf.find("\n\n") {
            let block: String = buf.drain(..end + 2).collect();
            let mut name = String::new();
            let mut data = String::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    name = v.trim().into();
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim_start());
                }
            }
            if !name.is_empty() {
                out.push((name, serde_json::from_str(&data).unwrap()));
            }
        }
    }
    out
}

#[tokio::test]
async fn stream_pushes_snapshot_then_changes() {
    let (srv, app) = server();
    let res = app
        .clone()
        .oneshot(request("GET", "/api/v1/stream", Some(ADMIN), None))
        .await
        .unwrap();
    assert_eq!(res.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = res.into_body();

    let first = read_events(&mut body, 1).await;
    assert_eq!(first[0].0, "snapshot");
    assert_eq!(first[0].1["agents"], json!([]));

    let (_, ack, _) = call(&app, "PUT", "/api/v1/agents/a1", Some(AGENT), Some(hello())).await;
    let v = ack["config"]["version"].as_u64().unwrap();
    call(
        &app,
        "POST",
        "/api/v1/agents/a1/reports",
        Some(AGENT),
        Some(report(0, now_ms(), 33.0, v)),
    )
    .await;
    call(&app, "DELETE", "/api/v1/agents/a1", Some(ADMIN), None).await;

    let ev = read_events(&mut body, 3).await;
    let names: Vec<&str> = ev.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(names, ["agent", "agent", "removed"]);
    assert_eq!(ev[1].1["latest"]["cpu"], 33.0);
    assert_eq!(ev[2].1, json!({"id": "a1"}));

    // 优雅退出时流会结束，而不是让服务器一直等。
    let _ = srv.state.shutdown.send(true);
    let end = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("stream should end");
    assert!(end.is_none());
}

#[tokio::test]
async fn rejects_bad_input() {
    let (_srv, app) = server();
    for (method, path, token, body) in [
        ("PUT", "/api/v1/agents/bad%2Fid", Some(AGENT), Some(hello())),
        ("GET", "/api/v1/agents/bad%2Fid", None, None),
        ("DELETE", "/api/v1/agents/bad%2Fid", Some(ADMIN), None),
    ] {
        let (s, b, _) = call(&app, method, path, token, body).await;
        assert_eq!(
            (s, b["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_agent_id")),
            "{method} {path}"
        );
    }
    let (s, b, _) = call(
        &app,
        "PUT",
        "/api/v1/agents/a1",
        Some(AGENT),
        Some(json!({"nope": 1})),
    )
    .await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );
}

#[tokio::test]
async fn frontend_routing() {
    let (_srv, app) = server();
    let r = send(&app, request("GET", "/", None, None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header(header::CONTENT_TYPE)
            .unwrap_or("")
            .starts_with("text/html")
    );
    // 弱 ETag（反向代理压缩常见形式）与逗号列表均应命中 304。
    let etag = r.header(header::ETAG).unwrap().to_owned();
    for inm in [
        format!("W/{etag}"),
        format!("\"other\", W/{etag}"),
        "*".into(),
    ] {
        let mut req = request("GET", "/", None, None);
        req.headers_mut()
            .insert(header::IF_NONE_MATCH, inm.parse().unwrap());
        assert_eq!(
            send(&app, req).await.status,
            StatusCode::NOT_MODIFIED,
            "{inm}"
        );
    }
    // 前端路由回退到 index.html
    let (s, _, ctype) = call(&app, "GET", "/hosts/web-01", None, None).await;
    assert_eq!((s, ctype.starts_with("text/html")), (StatusCode::OK, true));
    // 缺失的资源文件不回退
    assert_eq!(
        call(&app, "GET", "/assets/missing.js", None, None).await.0,
        StatusCode::NOT_FOUND
    );
    // 未知 API 返回 JSON 错误而不是 HTML
    let (s, b, _) = call(&app, "GET", "/api/v1/nope", Some(ADMIN), None).await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (s, b, _) = call(&app, "GET", "/api/v2/agents", None, None).await;
    assert_eq!(
        (s, b["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
}

// ------------------------------- OAuth 登录 -------------------------------

/// 模拟 OIDC 提供方：discovery + token 端点。授权码格式为 `<nonce>|<email>`，
/// token 端点据此签发对应的（未签名）ID Token。
async fn mock_provider() -> String {
    use axum::Form;
    use axum::routing::{get, post};
    use base64::Engine;
    use std::collections::HashMap;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let iss = issuer.clone();
    let iss2 = issuer.clone();
    let router = axum::Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move {
                axum::Json(json!({
                    "issuer": iss,
                    "authorization_endpoint": format!("{iss}/authorize"),
                    "token_endpoint": format!("{iss}/token"),
                }))
            }),
        )
        .route(
            "/token",
            post(move |Form(f): Form<HashMap<String, String>>| async move {
                assert_eq!(f["grant_type"], "authorization_code");
                assert_eq!(f["client_secret"], "csecret");
                assert!(f["code_verifier"].len() >= 43, "PKCE verifier");
                let (nonce, email) = f["code"].split_once('|').unwrap();
                let b64 =
                    |v: Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
                let claims = json!({"iss": iss2, "aud": "cid", "exp": now_ms() / 1000 + 300, "nonce": nonce,
                                    "email": email, "email_verified": true});
                axum::Json(json!({"access_token": "x", "token_type": "Bearer",
                                  "id_token": format!("{}.{}.sig", b64(json!({"alg": "RS256"})), b64(claims))}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    issuer
}

fn oidc_server(issuer: &str) -> (Server, axum::Router) {
    use motion_server::auth::{Oidc, OidcConfig};
    let dir = tempfile::tempdir().unwrap();
    let oidc = Oidc::new(OidcConfig {
        issuer: issuer.into(),
        client_id: "cid".into(),
        client_secret: "csecret".into(),
        public_url: "https://monitor.example.com".into(),
        admin_emails: vec!["Admin@Example.com".into()],
        session_ttl: Duration::from_secs(3600),
    })
    .unwrap();
    let state = Arc::new(
        AppState::open(StoreConfig::default(), &dir.path().join("t.db"))
            .unwrap()
            .with_agent_token(Some(AGENT.into()))
            .with_oidc(Some(oidc)),
    );
    let router = app(state.clone());
    (Server { state, _dir: dir }, router)
}

/// 发请求并返回 (状态, Location, Set-Cookie 列表, JSON)。
async fn raw(
    app: &axum::Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
) -> (StatusCode, String, Vec<String>, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let r = send(app, req.body(Body::empty()).unwrap()).await;
    let loc = r.header(header::LOCATION).unwrap_or("").to_owned();
    let cookies = r.cookies();
    (r.status, loc, cookies, r.json)
}

fn query_param(url: &str, key: &str) -> String {
    let q = url.split_once('?').unwrap().1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap()
        .to_owned()
}

/// 走到「从提供方回调」这一步，返回 (state, nonce, 登录 Cookie)。
async fn start_login(app: &axum::Router, return_to: &str) -> (String, String, String) {
    let (s, loc, cookies, _) = raw(
        app,
        "GET",
        &format!("/api/v1/auth/login?return_to={return_to}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(
        loc.contains("/authorize?")
            && loc.contains("code_challenge_method=S256")
            && loc.contains("scope=openid+email")
    );
    assert!(
        loc.contains("redirect_uri=https%3A%2F%2Fmonitor.example.com%2Fapi%2Fv1%2Fauth%2Fcallback")
    );
    let login_cookie = cookies
        .iter()
        .find(|c| c.starts_with("motion_login="))
        .unwrap();
    assert!(
        login_cookie.contains("HttpOnly")
            && login_cookie.contains("SameSite=Lax")
            && login_cookie.contains("Secure")
    );
    let state = query_param(&loc, "state");
    (
        state.clone(),
        query_param(&loc, "nonce"),
        format!("motion_login={state}"),
    )
}

#[tokio::test]
async fn oauth_login_flow() {
    let issuer = mock_provider().await;
    let (_srv, app) = oidc_server(&issuer);
    let (_, sess, _) = call(&app, "GET", "/api/v1/auth/session", None, None).await;
    assert_eq!(sess, json!({"admin": false, "login_available": true}));

    // 管理员登录成功：设置会话 Cookie 并跳回原页面。
    let (state, nonce, login_cookie) = start_login(&app, "/hosts/a1").await;
    let cb = format!("/api/v1/auth/callback?state={state}&code={nonce}%7Cadmin%40example.com");
    let (s, loc, cookies, _) = raw(&app, "GET", &cb, Some(&login_cookie)).await;
    assert_eq!((s, loc.as_str()), (StatusCode::SEE_OTHER, "/hosts/a1"));
    let session = cookies
        .iter()
        .find(|c| c.starts_with("motion_session=") && !c.starts_with("motion_session=;"))
        .unwrap();
    assert!(
        session.contains("HttpOnly")
            && session.contains("SameSite=Strict")
            && session.contains("Secure")
    );
    let session = session.split(';').next().unwrap().to_owned();

    let (_, _, _, sess) = raw(&app, "GET", "/api/v1/auth/session", Some(&session)).await;
    assert_eq!(
        sess,
        json!({
            "admin": true,
            "email": "admin@example.com",
            "login_available": true,
            "agent_token": AGENT,
        })
    );
    let (s, _, _, _) = raw(&app, "GET", "/api/v1/agents/nope/processes", Some(&session)).await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "admin passes auth (404 = unknown agent, not 401)"
    );

    // 同一个 state 不能重放。
    let (_, loc, _, _) = raw(&app, "GET", &cb, Some(&login_cookie)).await;
    assert_eq!(loc, "/?login_error=invalid");

    // 打开一条空闲管理员 SSE 流：退出登录后应立即结束，无需等待下一个业务事件。
    let sse_req = Request::builder()
        .method("GET")
        .uri("/api/v1/stream")
        .header(header::COOKIE, &session)
        .body(Body::empty())
        .unwrap();
    let sse_res = app.clone().oneshot(sse_req).await.unwrap();
    let mut sse_body = sse_res.into_body();
    let first = read_events(&mut sse_body, 1).await;
    assert_eq!(first[0].0, "snapshot");

    // 退出后会话失效，空闲 SSE 流也立刻关闭。
    let (s, _, cookies, _) = raw(&app, "POST", "/api/v1/auth/logout", Some(&session)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(cookies[0].starts_with("motion_session=;") && cookies[0].contains("Max-Age=0"));
    let end = tokio::time::timeout(Duration::from_secs(2), sse_body.frame())
        .await
        .expect("idle admin SSE should close immediately on logout");
    assert!(end.is_none());
    let (_, _, _, sess) = raw(&app, "GET", "/api/v1/auth/session", Some(&session)).await;
    assert_eq!(sess, json!({"admin": false, "login_available": true}));
}

#[tokio::test]
async fn oauth_login_rejections() {
    let issuer = mock_provider().await;
    let (_srv, app) = oidc_server(&issuer);

    // 不在白名单的账号：登录本身成功，但不发会话。
    let (state, nonce, cookie) = start_login(&app, "/").await;
    let cb = format!("/api/v1/auth/callback?state={state}&code={nonce}%7Cstranger%40gmail.com");
    let (_, loc, cookies, _) = raw(&app, "GET", &cb, Some(&cookie)).await;
    assert_eq!(loc, "/?login_error=forbidden");
    assert!(
        !cookies
            .iter()
            .any(|c| c.starts_with("motion_session=") && !c.contains("Max-Age=0"))
    );

    // state 与浏览器 Cookie 不符（登录 CSRF）。
    let (state, nonce, _) = start_login(&app, "/").await;
    let cb = format!("/api/v1/auth/callback?state={state}&code={nonce}%7Cadmin%40example.com");
    let (_, loc, _, _) = raw(&app, "GET", &cb, Some("motion_login=someone-else")).await;
    assert_eq!(loc, "/?login_error=invalid");

    // nonce 不符（ID Token 被替换）。
    let (state, _, cookie) = start_login(&app, "/").await;
    let cb = format!("/api/v1/auth/callback?state={state}&code=forged%7Cadmin%40example.com");
    let (_, loc, _, _) = raw(&app, "GET", &cb, Some(&cookie)).await;
    assert_eq!(loc, "/?login_error=failed");

    // 用户在提供方取消授权。
    let (_, loc, _, _) = raw(
        &app,
        "GET",
        "/api/v1/auth/callback?error=access_denied",
        None,
    )
    .await;
    assert_eq!(loc, "/?login_error=denied");

    // 外部跳转地址被替换为站内首页。
    let (state, nonce, cookie) = start_login(&app, "https%3A%2F%2Fevil.com").await;
    let cb = format!("/api/v1/auth/callback?state={state}&code={nonce}%7Cadmin%40example.com");
    let (_, loc, _, _) = raw(&app, "GET", &cb, Some(&cookie)).await;
    assert_eq!(loc, "/");
}

#[tokio::test]
async fn stream_is_redacted_for_public() {
    let (_srv, app) = server();
    let res = app
        .clone()
        .oneshot(request("GET", "/api/v1/stream", None, None))
        .await
        .unwrap();
    let mut body = res.into_body();
    read_events(&mut body, 1).await;
    call(&app, "PUT", "/api/v1/agents/a1", Some(AGENT), Some(hello())).await;
    let ev = read_events(&mut body, 1).await;
    assert_eq!(ev[0].0, "agent");
    assert_eq!(ev[0].1["name"], "web-01");
    assert!(
        ev[0].1.get("ip").is_none(),
        "public stream must not carry IPs"
    );
}

#[tokio::test]
async fn client_ip_from_trusted_proxy_only() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::open(StoreConfig::default(), &dir.path().join("t.db"))
            .unwrap()
            .with_admin_token(Some(ADMIN.into()))
            .with_client_ip_header(Some(header::HeaderName::from_static("x-real-ip"))),
    );
    let app = app(state);
    let id = "0190a8f0-0000-7000-8000-000000000001";

    for (peer, expected) in [
        ("127.0.0.1:5000", "203.0.113.7"),
        ("[::ffff:127.0.0.1]:5000", "203.0.113.7"),
        ("198.51.100.2:5000", "198.51.100.2"),
    ] {
        let mut req = request("PUT", &format!("/api/v1/agents/{id}"), None, Some(hello()));
        req.headers_mut()
            .insert("x-real-ip", "203.0.113.7, 10.0.0.1".parse().unwrap());
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
        let (_, d, _) = call(
            &app,
            "GET",
            &format!("/api/v1/agents/{id}"),
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(d["remote_addr"], expected, "peer {peer}");
    }

    // 上报也会刷新来源地址。
    let mut rep = request(
        "POST",
        &format!("/api/v1/agents/{id}/reports"),
        None,
        Some(report(0, now_ms(), 10.0, 0)),
    );
    rep.headers_mut()
        .insert("x-real-ip", "203.0.113.99".parse().unwrap());
    rep.extensions_mut()
        .insert(ConnectInfo("127.0.0.1:5001".parse::<SocketAddr>().unwrap()));
    assert_eq!(
        app.clone().oneshot(rep).await.unwrap().status(),
        StatusCode::OK
    );
    let (_, d, _) = call(
        &app,
        "GET",
        &format!("/api/v1/agents/{id}"),
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(d["remote_addr"], "203.0.113.99");
}
