use crate::runtime::EngineHandle;
use crate::shadow_control::ShadowControl;
use crate::types::{BacktestJobRequest, EngineEvent, OptimizeJobRequest, TradingMode};
use crate::webhooks::WebhookPlatform;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path as FsPath;
use std::time::Duration;
use strathub_core::StrategyParams;
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

fn err_response(status: StatusCode, message: String) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message })))
}

async fn get_version() -> Json<Value> {
    Json(json!({
        "version": strathub_core::VERSION,
        "engine": "strathub-engine",
        "mode": "paper",
        "edition": "v3",
        "venues": strathub_feeds::SUPPORTED_VENUES,
    }))
}

async fn get_health() -> Json<Value> {
    Json(json!({ "status": "ok", "mode": "paper" }))
}

async fn get_risk_readiness(State(engine): State<EngineHandle>) -> Json<crate::DemoReadiness> {
    Json(engine.demo_readiness())
}

async fn get_snapshot(State(engine): State<EngineHandle>) -> impl IntoResponse {
    Json(engine.snapshot())
}

async fn get_nfl_candidates(State(engine): State<EngineHandle>) -> Json<Value> {
    Json(match engine.nfl_candidates() {
        Some((enabled, paper_fills, candidates)) => {
            json!({ "enabled": enabled, "paper_fills": paper_fills, "candidates": candidates })
        }
        None => Value::Null,
    })
}

async fn get_shadow_exits(State(engine): State<EngineHandle>) -> impl IntoResponse {
    Json(engine.shadow_exit_comparison())
}

async fn get_games(State(engine): State<EngineHandle>) -> impl IntoResponse {
    Json(engine.tracked_games())
}

async fn get_metrics(State(engine): State<EngineHandle>) -> impl IntoResponse {
    Json(engine.sample_metrics())
}

async fn get_datasets(State(engine): State<EngineHandle>) -> Json<Value> {
    Json(json!({ "datasets": engine.list_datasets() }))
}

async fn get_strategies(State(engine): State<EngineHandle>) -> impl IntoResponse {
    Json(engine.strategies())
}

#[derive(Deserialize)]
struct ToggleRequest {
    enabled: bool,
}

async fn toggle_strategy(
    State(engine): State<EngineHandle>,
    Path(id): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> impl IntoResponse {
    match engine
        .dispatch_control(ShadowControl::Toggle {
            id,
            enabled: req.enabled,
        })
        .await
    {
        Ok(summary) => (StatusCode::OK, Json(summary)),
        Err(msg) => err_response(StatusCode::NOT_FOUND, msg),
    }
}

#[derive(Deserialize)]
struct ObserveOnlyRequest {
    observe_only: bool,
}

async fn set_strategy_observe_only(
    State(engine): State<EngineHandle>,
    Path(id): Path<String>,
    Json(req): Json<ObserveOnlyRequest>,
) -> impl IntoResponse {
    match engine
        .dispatch_control(ShadowControl::ObserveOnly {
            id,
            observe_only: req.observe_only,
        })
        .await
    {
        Ok(summary) => (StatusCode::OK, Json(summary)),
        Err(msg) => err_response(StatusCode::NOT_FOUND, msg),
    }
}

#[derive(Deserialize)]
struct UpdateParamsRequest {
    params: BTreeMap<String, f64>,
}

async fn update_strategy_params(
    State(engine): State<EngineHandle>,
    Path(id): Path<String>,
    Json(req): Json<UpdateParamsRequest>,
) -> impl IntoResponse {
    match engine
        .dispatch_control(ShadowControl::Params {
            id,
            params: StrategyParams::from_map(req.params),
        })
        .await
    {
        Ok(summary) => (StatusCode::OK, Json(summary)),
        Err(msg) => {
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            err_response(status, msg)
        }
    }
}

#[derive(Deserialize)]
struct RunningRequest {
    running: bool,
}

async fn set_running(
    State(engine): State<EngineHandle>,
    Json(req): Json<RunningRequest>,
) -> impl IntoResponse {
    match engine
        .dispatch_control(ShadowControl::Running {
            running: req.running,
        })
        .await
    {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(error) => err_response(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

#[derive(Deserialize)]
struct KillSwitchRequest {
    halted: bool,
    reason: Option<String>,
}

async fn set_kill_switch(
    State(engine): State<EngineHandle>,
    Json(req): Json<KillSwitchRequest>,
) -> impl IntoResponse {
    match engine
        .dispatch_control(ShadowControl::KillSwitch {
            halted: req.halted,
            reason: req.reason,
        })
        .await
    {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(error) => err_response(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

async fn run_backtest(
    State(engine): State<EngineHandle>,
    Json(req): Json<BacktestJobRequest>,
) -> impl IntoResponse {
    let result = tokio::task::spawn_blocking(move || engine.run_backtest_job(req)).await;
    match result {
        Ok(Ok(report)) => (StatusCode::OK, Json(json!(report))),
        Ok(Err(msg)) => err_response(StatusCode::BAD_REQUEST, msg),
        Err(err) => err_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn run_optimize(
    State(engine): State<EngineHandle>,
    Json(req): Json<OptimizeJobRequest>,
) -> impl IntoResponse {
    let result = tokio::task::spawn_blocking(move || engine.run_optimize_job(req)).await;
    match result {
        Ok(Ok(report)) => (StatusCode::OK, Json(json!(report))),
        Ok(Err(msg)) => err_response(StatusCode::BAD_REQUEST, msg),
        Err(err) => err_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize)]
struct TestWebhookRequest {
    url: String,
    platform: WebhookPlatform,
}

async fn test_webhook(
    State(engine): State<EngineHandle>,
    Json(req): Json<TestWebhookRequest>,
) -> impl IntoResponse {
    match engine.send_test_webhook(&req.url, req.platform).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "status": "sent" }))),
        Err(msg) => err_response(StatusCode::BAD_GATEWAY, msg),
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(engine): State<EngineHandle>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, engine))
}

async fn handle_ws(socket: WebSocket, engine: EngineHandle) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = engine.subscribe();

    let snap = engine.snapshot();
    let init_evt = EngineEvent::EngineState {
        running: snap.running,
        mode: TradingMode::Paper,
        kill_switch_halted: snap.kill_switch_halted,
        kill_switch_reason: snap.kill_switch_reason,
    };
    if let Ok(text) = serde_json::to_string(&init_evt) {
        if sender.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }

    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            evt_res = rx.recv() => {
                match evt_res {
                    Ok(evt) => {
                        if let Ok(text) = serde_json::to_string(&evt) {
                            if sender.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = ticker.tick() => {
                let metrics_evt = EngineEvent::Metrics { metrics: engine.sample_metrics() };
                if let Ok(text) = serde_json::to_string(&metrics_evt) {
                    if sender.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        if sender.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

/// Builds the `axum` REST + WebSocket router for a headless `strathub-engine` instance.
pub fn build_router(engine: EngineHandle) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/api/version", get(get_version))
        .route("/api/health", get(get_health))
        .route("/api/risk/readiness", get(get_risk_readiness))
        .route("/api/snapshot", get(get_snapshot))
        .route("/api/nfl-candidates", get(get_nfl_candidates))
        .route("/api/shadow-exits", get(get_shadow_exits))
        .route("/api/games", get(get_games))
        .route("/api/metrics", get(get_metrics))
        .route("/api/datasets", get(get_datasets))
        .route("/api/strategies", get(get_strategies))
        .route("/api/strategies/{id}/toggle", post(toggle_strategy))
        .route(
            "/api/strategies/{id}/observe-only",
            post(set_strategy_observe_only),
        )
        .route("/api/strategies/{id}/params", put(update_strategy_params))
        .route("/api/engine/running", post(set_running))
        .route("/api/kill-switch", post(set_kill_switch))
        .route("/api/backtest", post(run_backtest))
        .route("/api/optimize", post(run_optimize))
        .route("/api/webhooks/test", post(test_webhook))
        .route("/ws", get(ws_handler))
        .layer(cors)
        .with_state(engine)
}

/// Serves the headless engine HTTP/WS API on an already-bound `TcpListener`.
pub async fn serve_on_listener(
    listener: TcpListener,
    engine: EngineHandle,
) -> Result<(), std::io::Error> {
    axum::serve(listener, build_router(engine)).await
}

/// Serves the engine API and an optional built dashboard with SPA fallback.
pub async fn serve_on_listener_with_static(
    listener: TcpListener,
    engine: EngineHandle,
    ui_dir: impl AsRef<FsPath>,
) -> Result<(), std::io::Error> {
    let ui_dir = ui_dir.as_ref();
    let index = ui_dir.join("index.html");
    let app = build_router(engine)
        .fallback_service(ServeDir::new(ui_dir).not_found_service(ServeFile::new(index)));
    axum::serve(listener, app).await
}

/// Serves the installed dashboard and paper API on a dedicated IPv4 loopback origin.
pub async fn serve_desktop_on_listener(
    listener: TcpListener,
    engine: EngineHandle,
    ui_dir: impl AsRef<FsPath>,
) -> Result<(), std::io::Error> {
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() || !address.is_ipv4() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "desktop engine requires an IPv4 loopback listener",
        ));
    }
    let host = address.to_string();
    let origin = format!("http://{host}");
    let ui_dir = ui_dir.as_ref();
    let index = ui_dir.join("index.html");
    let app = build_router(engine)
        .fallback_service(ServeDir::new(ui_dir).not_found_service(ServeFile::new(index)))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let headers = request.headers();
            let valid_host = headers
                .get(header::HOST)
                .is_some_and(|value| value == host.as_str());
            let valid_origin = headers
                .get(header::ORIGIN)
                .is_none_or(|value| value == origin.as_str());
            let cross_site = headers
                .get("sec-fetch-site")
                .is_some_and(|value| value == "cross-site");
            async move {
                if !valid_host || !valid_origin || cross_site {
                    return StatusCode::FORBIDDEN.into_response();
                }
                let mut response: Response = next.run(request).await;
                response
                    .headers_mut()
                    .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
                response
            }
        }));
    axum::serve(listener, app).await
}
