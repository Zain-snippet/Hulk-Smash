//! Minimal production-ready backend for Hulk-Smash.
//!
//! Provides health checks, an in-memory user directory, a direct 1-on-1 message
//! relay, telemetry ingestion, and the helper update manifest.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State as AxumState};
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
const MAX_MESSAGES: usize = 200;
const ONLINE_WINDOW_SECS: u64 = 15;
const MAX_USER_ID_CHARS: usize = 128;
const MAX_NAME_CHARS: usize = 80;
const MAX_HANDLE_CHARS: usize = 48;
const MAX_NOTE_CHARS: usize = 280;
const MAX_MESSAGE_CHARS: usize = 8_000;

#[derive(Debug, Default)]
struct State {
    users: BTreeMap<String, UserRecord>,
    messages: Vec<StoredMessage>,
    next_message_id: u64,
    next_user_seq: u64,
}

type SharedState = Arc<Mutex<State>>;

fn new_state() -> SharedState {
    Arc::new(Mutex::new(State::default()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UserRecord {
    user_id: String,
    name: String,
    handle: String,
    note: String,
    last_seen: u64,
}

impl UserRecord {
    fn profile(&self, now: u64) -> UserProfile {
        UserProfile {
            user_id: self.user_id.clone(),
            name: self.name.clone(),
            handle: self.handle.clone(),
            note: self.note.clone(),
            online: is_online(self.last_seen, now),
        }
    }
}

fn is_online(last_seen: u64, now: u64) -> bool {
    now.saturating_sub(last_seen) <= ONLINE_WINDOW_SECS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct UserProfile {
    user_id: String,
    name: String,
    handle: String,
    note: String,
    online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredMessage {
    id: u64,
    from_id: String,
    to_id: String,
    message: String,
    timestamp: String,
}

#[derive(Debug, Deserialize)]
struct RegisterRequest {
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    #[serde(default)]
    from_id: String,
    #[serde(default)]
    to_id: String,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Serialize)]
struct ChatResponse {
    ok: bool,
    message: StoredMessage,
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    user_id: Option<String>,
    peer_id: Option<String>,
    after_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct UsersResponse {
    users: Vec<UserProfile>,
    count: usize,
}

#[derive(Debug, Serialize)]
struct MessagesResponse {
    messages: Vec<StoredMessage>,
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

    axum::serve(listener, build_app(new_state()))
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

fn build_app(state: SharedState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/users/register", post(register_user))
        .route("/api/users", get(list_users))
        .route("/api/chat", post(send_message))
        .route("/api/messages", get(get_messages).post(send_message))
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

async fn register_user(
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<RegisterRequest>,
) -> Result<Json<UserProfile>, (StatusCode, Json<ErrorResponse>)> {
    let name = normalize_required("name", &request.name, MAX_NAME_CHARS)?;
    let handle_update = request
        .handle
        .as_deref()
        .map(|value| normalize_optional("handle", value, MAX_HANDLE_CHARS))
        .transpose()?;
    let note_update = request
        .note
        .as_deref()
        .map(|value| normalize_optional("note", value, MAX_NOTE_CHARS))
        .transpose()?;
    let requested_user_id = request
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| normalize_required("user_id", value, MAX_USER_ID_CHARS))
        .transpose()?;

    let now = now_unix_seconds();
    let mut state = lock_state(&state);
    let user_id = match requested_user_id {
        Some(user_id) => user_id,
        None => generate_user_id(&mut state, now),
    };
    let existing = state.users.get(&user_id).cloned();
    let handle = match handle_update {
        Some(handle) => handle,
        None => existing
            .as_ref()
            .map(|user| user.handle.clone())
            .unwrap_or_default(),
    };
    let note = match note_update {
        Some(note) => note,
        None => existing
            .as_ref()
            .map(|user| user.note.clone())
            .unwrap_or_default(),
    };

    let record = UserRecord {
        user_id: user_id.clone(),
        name,
        handle,
        note,
        last_seen: now,
    };
    let profile = record.profile(now);
    state.users.insert(user_id, record);
    tracing::debug!(%profile.user_id, "user registered");
    Ok(Json(profile))
}

fn generate_user_id(state: &mut State, now: u64) -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(u128::from(now) * 1_000);
    loop {
        state.next_user_seq = state.next_user_seq.wrapping_add(1);
        let candidate = format!("u-{stamp}-{}", state.next_user_seq);
        if !state.users.contains_key(&candidate) {
            return candidate;
        }
    }
}

async fn list_users(AxumState(state): AxumState<SharedState>) -> Json<UsersResponse> {
    let now = now_unix_seconds();
    let state = lock_state(&state);
    let users = state
        .users
        .values()
        .map(|user| user.profile(now))
        .collect::<Vec<_>>();
    let count = users.len();
    Json(UsersResponse { users, count })
}

async fn send_message(
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, (StatusCode, Json<ErrorResponse>)> {
    let from_id = normalize_required("from_id", &request.from_id, MAX_USER_ID_CHARS)?;
    let to_id = normalize_required("to_id", &request.to_id, MAX_USER_ID_CHARS)?;
    let message = normalize_required("message", &request.message, MAX_MESSAGE_CHARS)?;

    let now = now_unix_seconds();
    let timestamp = format_unix_timestamp(now);
    let mut state = lock_state(&state);
    let id = state.next_message_id.saturating_add(1);
    state.next_message_id = id;
    let stored = StoredMessage {
        id,
        from_id: from_id.clone(),
        to_id,
        message,
        timestamp,
    };
    if let Some(user) = state.users.get_mut(&from_id) {
        user.last_seen = now;
    }
    state.messages.push(stored.clone());
    let excess = state.messages.len().saturating_sub(MAX_MESSAGES);
    if excess > 0 {
        state.messages.drain(0..excess);
    }
    tracing::debug!(message_id = stored.id, %from_id, "direct message stored");
    Ok(Json(ChatResponse {
        ok: true,
        message: stored,
    }))
}

async fn get_messages(
    AxumState(state): AxumState<SharedState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<MessagesResponse>, (StatusCode, Json<ErrorResponse>)> {
    let user_id = query
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "user_id is required"))?
        .to_owned();
    if user_id.chars().count() > MAX_USER_ID_CHARS {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("user_id must be at most {MAX_USER_ID_CHARS} characters"),
        ));
    }
    let peer_id = query
        .peer_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if let Some(peer_id) = &peer_id
        && peer_id.chars().count() > MAX_USER_ID_CHARS
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("peer_id must be at most {MAX_USER_ID_CHARS} characters"),
        ));
    }
    let after_id = parse_after_id(query.after_id.as_deref())?;

    let now = now_unix_seconds();
    let mut state = lock_state(&state);
    if let Some(user) = state.users.get_mut(&user_id) {
        user.last_seen = now;
    }
    let user_id_ref = user_id.as_str();
    let peer_id_ref = peer_id.as_deref();
    let messages = state
        .messages
        .iter()
        .filter(|message| {
            if message.id <= after_id {
                return false;
            }
            match peer_id_ref {
                Some(peer_id) => {
                    (message.from_id.as_str() == user_id_ref && message.to_id.as_str() == peer_id)
                        || (message.from_id.as_str() == peer_id
                            && message.to_id.as_str() == user_id_ref)
                }
                None => {
                    message.from_id.as_str() == user_id_ref || message.to_id.as_str() == user_id_ref
                }
            }
        })
        .cloned()
        .collect::<Vec<_>>();
    let count = messages.len();
    Ok(Json(MessagesResponse { messages, count }))
}

fn parse_after_id(raw: Option<&str>) -> Result<u64, (StatusCode, Json<ErrorResponse>)> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(0);
    };
    value.parse::<u64>().map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "after_id must be a non-negative integer",
        )
    })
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

fn normalize_required(
    field: &str,
    value: &str,
    max_chars: usize,
) -> Result<String, (StatusCode, Json<ErrorResponse>)> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("{field} must not be empty"),
        ));
    }
    if trimmed.chars().count() > max_chars {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("{field} must be at most {max_chars} characters"),
        ));
    }
    Ok(trimmed.to_owned())
}

fn normalize_optional(
    field: &str,
    value: &str,
    max_chars: usize,
) -> Result<String, (StatusCode, Json<ErrorResponse>)> {
    let trimmed = value.trim();
    if trimmed.chars().count() > max_chars {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("{field} must be at most {max_chars} characters"),
        ));
    }
    Ok(trimmed.to_owned())
}

fn lock_state(state: &SharedState) -> MutexGuard<'_, State> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::error!("server state mutex was poisoned; recovering state");
            poisoned.into_inner()
        }
    }
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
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

    async fn request_json(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let request = builder
            .body(match body {
                Some(value) => Body::from(value.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let response = app.clone().oneshot(request).await.expect("request");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let payload = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("parse response JSON")
        };
        (status, payload)
    }

    async fn register(app: &Router, name: &str, handle: &str, note: &str) -> Value {
        let (status, body) = request_json(
            app,
            "POST",
            "/api/users/register",
            Some(json!({"name": name, "handle": handle, "note": note})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    #[tokio::test]
    async fn health_returns_service_metadata_and_cors_headers() {
        let app = build_app(new_state());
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
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let body: Value = serde_json::from_slice(&bytes).expect("parse JSON");
        assert_eq!(body["status"], "ok");
        assert_eq!(body["service"], "hulk-server");
        assert_eq!(body["version"], "0.1.0");
    }

    #[tokio::test]
    async fn register_generates_id_and_updates_and_lists_online_state() {
        let state = new_state();
        let app = build_app(state.clone());
        let alice = register(&app, "Alice", "@alice", "Available").await;
        let alice_id = alice["user_id"]
            .as_str()
            .expect("generated user id")
            .to_owned();
        assert!(!alice_id.is_empty());
        assert_eq!(alice["name"], "Alice");
        assert_eq!(alice["handle"], "@alice");
        assert_eq!(alice["note"], "Available");
        assert_eq!(alice["online"], true);

        let (status, updated) = request_json(
            &app,
            "POST",
            "/api/users/register",
            Some(json!({"user_id": &alice_id, "name": "Alice Updated"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["user_id"], alice_id);
        assert_eq!(updated["name"], "Alice Updated");
        assert_eq!(updated["handle"], "@alice");
        assert_eq!(updated["note"], "Available");

        let (status, users) = request_json(&app, "GET", "/api/users", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(users["count"], 1);
        assert_eq!(users["users"][0]["user_id"], alice_id);
        assert_eq!(users["users"][0]["online"], true);

        {
            let mut guard = lock_state(&state);
            guard.users.get_mut(&alice_id).unwrap().last_seen =
                now_unix_seconds().saturating_sub(ONLINE_WINDOW_SECS + 1);
        }
        let (_, users) = request_json(&app, "GET", "/api/users", None).await;
        assert_eq!(users["users"][0]["online"], false);
    }

    #[tokio::test]
    async fn register_rejects_empty_name_and_accepts_provided_id() {
        let app = build_app(new_state());
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/users/register",
            Some(json!({"name": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap_or_default().contains("name"));

        let (status, body) = request_json(
            &app,
            "POST",
            "/api/users/register",
            Some(json!({"user_id": "custom-1", "name": "Custom"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["user_id"], "custom-1");
    }

    #[tokio::test]
    async fn chat_relays_messages_between_peers_with_after_id_and_heartbeat() {
        let state = new_state();
        let app = build_app(state.clone());
        let alice = register(&app, "Alice", "alice", "").await;
        let bob = register(&app, "Bob", "bob", "").await;
        let carol = register(&app, "Carol", "", "").await;
        let alice_id = alice["user_id"].as_str().unwrap().to_owned();
        let bob_id = bob["user_id"].as_str().unwrap().to_owned();
        let carol_id = carol["user_id"].as_str().unwrap().to_owned();

        {
            let mut guard = lock_state(&state);
            guard.users.get_mut(&alice_id).unwrap().last_seen = 0;
        }
        let before_send = now_unix_seconds();
        let (status, chat) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"from_id": &alice_id, "to_id": &bob_id, "message": "Hello Bob"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(chat["ok"], true);
        assert_eq!(chat["message"]["id"], 1);
        assert_eq!(chat["message"]["from_id"], alice_id);
        assert_eq!(chat["message"]["to_id"], bob_id);
        assert_eq!(chat["message"]["message"], "Hello Bob");
        assert!(
            chat["message"]["timestamp"]
                .as_str()
                .unwrap_or_default()
                .contains('T')
        );
        {
            let guard = lock_state(&state);
            assert!(guard.users.get(&alice_id).unwrap().last_seen >= before_send);
        }

        let (status, alias) = request_json(
            &app,
            "POST",
            "/api/messages",
            Some(json!({"from_id": &bob_id, "to_id": &alice_id, "message": "Hi Alice"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(alias["ok"], true);
        assert_eq!(alias["message"]["id"], 2);

        let _ = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"from_id": &carol_id, "to_id": &bob_id, "message": "Carol here"})),
        )
        .await;

        {
            let mut guard = lock_state(&state);
            guard.users.get_mut(&bob_id).unwrap().last_seen = 0;
        }
        let before_read = now_unix_seconds();
        let (status, messages) = request_json(
            &app,
            "GET",
            &format!("/api/messages?user_id={bob_id}&peer_id={alice_id}&after_id=0"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(messages["count"], 2);
        assert_eq!(messages["messages"][0]["message"], "Hello Bob");
        assert_eq!(messages["messages"][1]["message"], "Hi Alice");
        {
            let guard = lock_state(&state);
            assert!(guard.users.get(&bob_id).unwrap().last_seen >= before_read);
        }

        let (_, after) = request_json(
            &app,
            "GET",
            &format!("/api/messages?user_id={bob_id}&peer_id={alice_id}&after_id=1"),
            None,
        )
        .await;
        assert_eq!(after["count"], 1);
        assert_eq!(after["messages"][0]["id"], 2);

        let (_, all_for_bob) = request_json(
            &app,
            "GET",
            &format!("/api/messages?user_id={bob_id}&after_id=0"),
            None,
        )
        .await;
        assert_eq!(all_for_bob["count"], 3);
    }

    #[tokio::test]
    async fn invalid_messages_are_rejected_and_history_is_bounded() {
        let state = new_state();
        let app = build_app(state.clone());
        let alice = register(&app, "Alice", "", "").await;
        let bob = register(&app, "Bob", "", "").await;
        let alice_id = alice["user_id"].as_str().unwrap().to_owned();
        let bob_id = bob["user_id"].as_str().unwrap().to_owned();

        let (status, body) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"from_id": &alice_id, "to_id": &bob_id, "message": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("message")
        );

        for index in 0..(MAX_MESSAGES + 5) {
            let (status, _) = request_json(
                &app,
                "POST",
                "/api/chat",
                Some(json!({
                    "from_id": &alice_id,
                    "to_id": &bob_id,
                    "message": format!("msg {index}")
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let guard = lock_state(&state);
        assert_eq!(guard.messages.len(), MAX_MESSAGES);
        assert_eq!(guard.messages.first().unwrap().message, "msg 5");
        assert_eq!(guard.next_message_id, (MAX_MESSAGES + 5) as u64);
    }

    #[tokio::test]
    async fn messages_query_validates_query_parameters() {
        let app = build_app(new_state());
        let (status, body) = request_json(&app, "GET", "/api/messages", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("user_id")
        );

        let (status, body) =
            request_json(&app, "GET", "/api/messages?user_id=abc&after_id=nope", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("after_id")
        );
    }

    #[tokio::test]
    async fn telemetry_accepts_arbitrary_json_and_update_manifest_matches_helper() {
        let app = build_app(new_state());
        let (status, telemetry) = request_json(
            &app,
            "POST",
            "/api/telemetry",
            Some(json!({"event": "overlay_show", "nested": [1, 2, 3]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(telemetry, json!({"ok": true}));

        let (status, manifest) = request_json(&app, "GET", "/api/update/manifest", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(manifest, json!({"latest_version": "0.1.0", "force": false}));
    }

    #[test]
    fn port_parsing_defaults_online_window_and_timestamps_are_correct() {
        assert_eq!(parse_port(None), 8080);
        assert_eq!(parse_port(Some("   ")), 8080);
        assert_eq!(parse_port(Some("4321")), 4321);
        assert_eq!(parse_port(Some("not-a-port")), 8080);
        assert!(is_online(100, 115));
        assert!(!is_online(100, 116));
        assert_eq!(format_unix_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
