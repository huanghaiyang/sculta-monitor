//! 本地 HTTP + WebSocket 服务：REST 查询、产物/GLB 文件、实时事件广播（多监控端并发订阅）。

use crate::engine::{call_summary, Engine};
use crate::model::*;
use crate::report::render_markdown;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as AxPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

pub fn router(engine: Arc<Engine>) -> Router {
    let web_dir = engine.cfg.web_dir.clone();
    let mut r = Router::new()
        .route("/api/health", get(health))
        .route("/api/state", get(state))
        .route("/api/events", get(events))
        .route("/api/calls", get(calls))
        .route("/api/calls/{id}", get(call_detail))
        .route("/api/callers", get(callers))
        .route("/api/models", get(models))
        .route("/api/models/{id}", get(model_detail))
        .route("/api/models/{id}/glb", get(model_glb))
        .route("/api/artifacts/{id}", get(artifact))
        .route("/api/sessions", get(sessions))
        .route("/api/sessions/{id}", get(session_detail))
        .route("/api/logs", get(logs))
        .route("/api/logs/{name}", get(log_tail))
        .route("/api/report.md", get(report_md))
        .route("/api/gateway", post(gateway_ingest))
        .route("/api/control", post(control))
        .route("/ws", get(ws_handler));
    if web_dir.is_dir() {
        let index = web_dir.join("index.html");
        r = r.fallback_service(ServeDir::new(&web_dir).not_found_service(ServeFile::new(index)));
    }
    r.layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(engine)
}

/// 绑定 127.0.0.1:port（占用则向后顺延最多 20 个端口），启动 axum。返回实际端口。
pub async fn serve(engine: Arc<Engine>) -> std::io::Result<(u16, tokio::task::JoinHandle<()>)> {
    let host = engine.cfg.host.clone();
    let base = engine.cfg.port;
    let mut listener = None;
    let mut bound = 0u16;
    for off in 0..20u16 {
        let p = base.saturating_add(off);
        if let Ok(l) = tokio::net::TcpListener::bind((host.as_str(), p)).await {
            listener = Some(l);
            bound = p;
            break;
        }
    }
    let Some(listener) = listener else {
        return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "47810..47830 端口都被占用"));
    };
    engine.port.store(bound, Ordering::Relaxed);
    let app = router(engine.clone());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((bound, handle))
}

fn not_found(msg: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": msg}))).into_response()
}

async fn health(State(e): State<Arc<Engine>>) -> Json<Value> {
    let c = e.store.counters();
    Json(json!({
        "ok": true,
        "name": "sculta-monitor",
        "version": crate::engine::VERSION,
        "pid": std::process::id(),
        "host": e.cfg.host,
        "port": e.port.load(Ordering::Relaxed),
        "started_ms": e.started_ms,
        "uptime_ms": now_ms() - e.started_ms,
        "paused": e.is_paused(),
        "ws_clients": e.ws_clients.load(Ordering::Relaxed),
        "counters": c,
        "data_dir": e.cfg.data_dir,
        "sculta_exe": e.cfg.sculta_exe,
    }))
}

async fn state(State(e): State<Arc<Engine>>) -> Json<Value> {
    Json(e.state_json())
}

async fn events(State(e): State<Arc<Engine>>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let after = q.get("after_seq").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(500).min(5000);
    let kinds: Vec<String> = q
        .get("kinds")
        .map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let caller = q.get("caller").map(|s| s.as_str());
    let evs = e.store.events_since(after, limit, &kinds, caller);
    Json(json!({"events": evs, "count": evs.len()}))
}

async fn calls(State(e): State<Arc<Engine>>) -> Json<Value> {
    let v: Vec<Value> = e.store.clone_calls().iter().map(call_summary).collect();
    Json(json!({"calls": v}))
}

async fn call_detail(State(e): State<Arc<Engine>>, AxPath(id): AxPath<String>) -> Response {
    match e.store.call_get(&id) {
        Some(c) => Json(json!({"call": c})).into_response(),
        None => not_found("调用不存在"),
    }
}

async fn callers(State(e): State<Arc<Engine>>) -> Json<Value> {
    Json(json!({"callers": e.store.clone_callers()}))
}

async fn models(State(e): State<Arc<Engine>>) -> Json<Value> {
    Json(json!({"models": e.store.clone_models()}))
}

async fn model_detail(State(e): State<Arc<Engine>>, AxPath(id): AxPath<String>) -> Response {
    match e.store.model_get(&id) {
        Some(m) => Json(json!({
            "model": m,
            "glb_url": format!("/api/models/{id}/glb"),
        }))
        .into_response(),
        None => not_found("模型版本不存在"),
    }
}

async fn model_glb(State(e): State<Arc<Engine>>, AxPath(id): AxPath<String>) -> Response {
    let Some(mv) = e.store.model_get(&id) else {
        return not_found("模型版本不存在");
    };
    let Some(path) = e.store.artifact_path(&mv.artifact) else {
        return not_found("模型产物文件不存在");
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return not_found("读取模型产物失败");
    };
    let ctype = if mv.format == "glb" {
        "model/gltf-binary"
    } else if mv.format == "gltf" {
        "model/gltf+json"
    } else if mv.format == "stl" {
        "model/stl"
    } else {
        "application/octet-stream"
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable".to_string()),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".to_string()),
        ],
        bytes,
    )
        .into_response()
}

async fn artifact(State(e): State<Arc<Engine>>, AxPath(id): AxPath<String>) -> Response {
    let Some(path) = e.store.artifact_path(&id) else {
        return not_found("产物不存在");
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return not_found("读取产物失败");
    };
    let meta = e.store.artifact_meta(&id);
    let mime = meta
        .map(|m| m.mime)
        .filter(|m| !m.is_empty() && m != "application/octet-stream")
        .unwrap_or_else(|| {
            mime_guess::from_path(&path).first_or_octet_stream().to_string()
        });
    let mime = if id.ends_with(".svg") { "image/svg+xml".to_string() } else { mime };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable".into()),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".into()),
        ],
        bytes,
    )
        .into_response()
}

async fn sessions(State(e): State<Arc<Engine>>) -> Json<Value> {
    Json(json!({"sessions": e.store.clone_sessions()}))
}

async fn session_detail(State(e): State<Arc<Engine>>, AxPath(id): AxPath<String>) -> Response {
    match e.store.session_get(&id) {
        Some(s) => Json(json!({"session": s})).into_response(),
        None => not_found("会话不存在"),
    }
}

async fn logs(State(e): State<Arc<Engine>>) -> Json<Value> {
    Json(json!({"files": e.store.log_files(), "data_dir": e.cfg.data_dir}))
}

async fn log_tail(State(e): State<Arc<Engine>>, AxPath(name): AxPath<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    let lines = q.get("lines").and_then(|v| v.parse::<usize>().ok()).unwrap_or(400).min(5000);
    match e.store.read_log_tail(&name, lines) {
        Ok(text) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string())],
            text,
        )
            .into_response(),
        Err(msg) => not_found(&msg),
    }
}

async fn report_md(State(e): State<Arc<Engine>>) -> Response {
    let md = render_markdown(&e.store);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "inline; filename=\"sculta-monitor-report.md\"".to_string(),
            ),
        ],
        md,
    )
        .into_response()
}

async fn gateway_ingest(State(e): State<Arc<Engine>>, Json(p): Json<GatewayPayload>) -> Json<Value> {
    e.ingest_gateway(p);
    Json(json!({"ok": true}))
}

async fn control(State(e): State<Arc<Engine>>, Json(body): Json<Value>) -> Json<Value> {
    let action = body.get("action").and_then(|a| a.as_str()).unwrap_or("");
    match action {
        "pause" => e.set_paused(true),
        "resume" => e.set_paused(false),
        "toggle" => {
            let cur = e.is_paused();
            e.set_paused(!cur);
        }
        _ => {}
    }
    Json(json!({"ok": true, "paused": e.is_paused()}))
}

async fn ws_handler(ws: WebSocketUpgrade, State(engine): State<Arc<Engine>>) -> Response {
    ws.on_upgrade(move |socket| ws_loop(socket, engine))
}

async fn ws_loop(socket: WebSocket, engine: Arc<Engine>) {
    engine.ws_clients.fetch_add(1, Ordering::Relaxed);
    let (mut sender, mut receiver) = socket.split();
    let mut rx = engine.store.subscribe();
    let hello = json!({"t": "hello", "state": engine.state_json()}).to_string();
    if sender.send(Message::Text(hello.into())).await.is_err() {
        engine.ws_clients.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let mut keepalive = tokio::time::interval(Duration::from_secs(20));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(ev) => {
                        let msg = json!({"t": "event", "ev": ev}).to_string();
                        if sender.send(Message::Text(msg.into())).await.is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let msg = json!({"t": "resync", "state": engine.state_json()}).to_string();
                        if sender.send(Message::Text(msg.into())).await.is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Text(t))) => {
                        if t.as_str() == "ping" {
                            let _ = sender.send(Message::Text("pong".into())).await;
                        }
                    }
                    _ => {}
                }
            }
            _ = keepalive.tick() => {
                if sender.send(Message::Ping(Default::default())).await.is_err() { break; }
            }
        }
    }
    engine.ws_clients.fetch_sub(1, Ordering::Relaxed);
}