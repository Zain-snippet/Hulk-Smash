//! Minimal production-ready backend for Hulk-Smash.
//!
//! Provides health checks, an in-memory bounded chat history with a harmless
//! echo/ack reply when no AI provider is configured, message inspection for
//! live clients, telemetry ingestion, and the helper update manifest.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tower_http::cors::CorsLayer;
use tracing_subscriber::EnvFilter;

const DEFAULT_PORT: u16 = 8080;
const MAX_HISTORY: usize = 200;
const MAX_SESSION_ID_CHARS: usize = 128;
const MAX_MESSAGE_CHARS: usize = 8_000;

#[derive(Clone)]
struct AppState {
    history: Arc<Mutex<Vec<Message>>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            history: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Message {
    session_id: String,
    role: String,
    content: String,
    timestamp: String,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    session_id: String,
    message: String,
}

#[derive(Debug, Serialize)]
struct ChatResponse {
    reply: String,
    timestamp: String,
    history_count: usize,
}

#[derive(Debug, Serialize)]
struct MessagesResponse {
    messages: Vec<Message>,
    count: usize,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
    version: &'static str,
}

#[derive(Debug, Serialize)]
struct TelemetryResponse {
    ok: bool,
}

#[derive(Debug, Serialize)]
struct UpdateManifestResponse {
    latest_version: &'static str,
    force: bool,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[tokio::main]
async fn main() {
    init_tracing();
    if let Err(error) = run().await {
        tracing::error!(%error, "hulk-server exited with an error");
        std::process::exit(1);
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let port = configured_port();
    let listener = bind_listener(port).await?;
    let local_address = listener.local_addr()?;
    tracing::info!(%local_address, "hulk-server listening");

    axum::serve(listener, build_app(AppState::new()))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("hulk-server shut down cleanly");
    Ok(())
}

fn configured_port() -> u16 {
    parse_port(std::env::var("PORT").ok().as_deref())
}

fn parse_port(value: Option<&str>) -> u16 {
    let Some(raw) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return DEFAULT_PORT;
    };
    match raw.parse::<u16>() {
        Ok(port) => port,
        Err(_) => {
            tracing::warn!(
                value = raw,
                default = DEFAULT_PORT,
                "invalid PORT; using default"
            );
            DEFAULT_PORT
        }
    }
}

async fn bind_listener(port: u16) -> Result<TcpListener, std::io::Error> {
    let ipv6_address = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
    match TcpListener::bind(ipv6_address).await {
        Ok(listener) => {
            tracing::info!(%ipv6_address, "bound dual-stack listener");
            Ok(listener)
        }
        Err(ipv6_error) => {
            tracing::warn!(
                %ipv6_error,
                %ipv6_address,
                "IPv6 bind failed; falling back to IPv4"
            );
            let ipv4_address = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
            let listener = TcpListener::bind(ipv4_address).await?;
            tracing::info!(%ipv4_address, "bound IPv4 listener");
            Ok(listener)
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "failed to install Ctrl+C handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received; draining in-flight requests");
}

fn build_app(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/chat", post(chat))
        .route("/api/messages", get(messages))
        .route("/api/telemetry", post(telemetry))
        .route("/api/update/manifest", get(update_manifest))
        .fallback(not_found)
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        service: "hulk-server",
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn chat(
    State(state): State<AppState>,
    Json(request): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, (StatusCode, Json<ErrorResponse>)> {
    let session_id = request.session_id.trim();
    let message = request.message.trim();

    if session_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "session_id must not be empty",
        ));
    }
    if session_id.chars().count() > MAX_SESSION_ID_CHARS {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("session_id must be at most {MAX_SESSION_ID_CHARS} characters"),
        ));
    }
    if message.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "message must not be empty",
        ));
    }
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("message must be at most {MAX_MESSAGE_CHARS} characters"),
        ));
    }

    let timestamp = utc_timestamp();
    let reply = build_reply(message);
    let user_message = Message {
        session_id: session_id.to_owned(),
        role: "user".to_owned(),
        content: message.to_owned(),
        timestamp: timestamp.clone(),
    };
    let assistant_message = Message {
        session_id: session_id.to_owned(),
        role: "assistant".to_owned(),
        content: reply.clone(),
        timestamp: timestamp.clone(),
    };

    let history_count = {
        let mut history = lock_history(&state.history);
        history.push(user_message);
        history.push(assistant_message);
        let excess = history.len().saturating_sub(MAX_HISTORY);
        if excess > 0 {
            history.drain(0..excess);
        }
        history.len()
    };

    tracing::debug!(%session_id, history_count, "chat message processed");

    Ok(Json(ChatResponse {
        reply,
        timestamp,
        history_count,
    }))
}

fn build_reply(message: &str) -> String {
    let has_ai_key = std::env::var("AI_API_KEY")
        .ok()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    if has_ai_key {
        format!(
            "Hulk-Smash live server received your message and has AI_API_KEY configured. Echo: {message}"
        )
    } else {
        format!("Hulk-Smash live server round-trip confirmed. Echo: {message}")
    }
}

async fn messages(State(state): State<AppState>) -> Json<MessagesResponse> {
    let history = lock_history(&state.history);
    let messages = history.clone();
    let count = messages.len();
    Json(MessagesResponse { messages, count })
}

async fn telemetry(Json(_payload): Json<Value>) -> Json<TelemetryResponse> {
    tracing::debug!("telemetry payload accepted");
    Json(TelemetryResponse { ok: true })
}

async fn update_manifest() -> Json<UpdateManifestResponse> {
    Json(UpdateManifestResponse {
        latest_version: env!("CARGO_PKG_VERSION"),
        force: false,
    })
}

async fn not_found() -> impl IntoResponse {
    api_error(StatusCode::NOT_FOUND, "route not found")
}

fn api_error(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<ErrorResponse>) {
    (
        status,
        Json(ErrorResponse {
            error: message.into(),
        }),
    )
}

fn lock_history(history: &Arc<Mutex<Vec<Message>>>) -> MutexGuard<'_, Vec<Message>> {
    match history.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::error!("message history mutex was poisoned; recovering state");
            poisoned.into_inner()
        }
    }
}

fn utc_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format_unix_timestamp(seconds)
}

fn format_unix_timestamp(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::json;
    use tower::ServiceExt;

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        serde_json::from_slice(&bytes).expect("parse response JSON")
    }

    #[tokio::test]
    async fn health_returns_service_metadata_and_cors_headers() {
        let app = build_app(AppState::new());
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/health")
                    .header("origin", "https://zain-snippet.github.io")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("health request");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .contains_key("access-control-allow-origin")
        );
        let body = response_json(response).await;
        assert_eq!(body["status"], "ok");
        assert_eq!(body["service"], "hulk-server");
        assert_eq!(body["version"], "0.1.0");
    }

    #[tokio::test]
    async fn chat_round_trip_appends_history_and_messages_are_visible() {
        let app = build_app(AppState::new());
        let chat_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/chat")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_id": "HS-TEST", "message": "hello server"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("chat request");
        assert_eq!(chat_response.status(), StatusCode::OK);
        let chat_body = response_json(chat_response).await;
        assert!(
            chat_body["reply"]
                .as_str()
                .unwrap_or_default()
                .contains("hello server")
        );
        assert!(
            chat_body["timestamp"]
                .as_str()
                .unwrap_or_default()
                .contains('T')
        );
        assert_eq!(chat_body["history_count"], 2);

        let messages_response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/messages")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("messages request");
        assert_eq!(messages_response.status(), StatusCode::OK);
        let messages_body = response_json(messages_response).await;
        assert_eq!(messages_body["count"], 2);
        assert_eq!(messages_body["messages"][0]["role"], "user");
        assert_eq!(messages_body["messages"][0]["content"], "hello server");
        assert_eq!(messages_body["messages"][1]["role"], "assistant");
    }

    #[tokio::test]
    async fn chat_rejects_empty_payloads_without_polluting_history() {
        let app = build_app(AppState::new());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/chat")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_id": "HS-TEST", "message": "   "}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("bad chat request");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = response_json(response).await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("message")
        );

        let messages_response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/messages")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("messages request");
        let messages_body = response_json(messages_response).await;
        assert_eq!(messages_body["count"], 0);
    }

    #[tokio::test]
    async fn history_is_bounded_to_max_history() {
        let state = AppState::new();
        let app = build_app(state.clone());
        for index in 0..(MAX_HISTORY / 2 + 5) {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/chat")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"session_id": "HS-LOOP", "message": format!("msg {index}")})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .expect("chat request");
            assert_eq!(response.status(), StatusCode::OK);
        }
        let history = lock_history(&state.history);
        assert_eq!(history.len(), MAX_HISTORY);
    }

    #[tokio::test]
    async fn telemetry_accepts_arbitrary_json_and_update_manifest_matches_helper() {
        let app = build_app(AppState::new());
        let telemetry_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/telemetry")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"event": "overlay_show", "nested": [1, 2, 3]}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("telemetry request");
        assert_eq!(telemetry_response.status(), StatusCode::OK);
        let telemetry_body = response_json(telemetry_response).await;
        assert_eq!(telemetry_body, json!({"ok": true}));

        let manifest_response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/update/manifest")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("manifest request");
        assert_eq!(manifest_response.status(), StatusCode::OK);
        let manifest_body = response_json(manifest_response).await;
        assert_eq!(
            manifest_body,
            json!({"latest_version": "0.1.0", "force": false})
        );
    }

    #[test]
    fn port_parsing_defaults_and_timestamps_are_correct() {
        assert_eq!(parse_port(None), 8080);
        assert_eq!(parse_port(Some("   ")), 8080);
        assert_eq!(parse_port(Some("4321")), 4321);
        assert_eq!(parse_port(Some("not-a-port")), 8080);
        assert_eq!(format_unix_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
