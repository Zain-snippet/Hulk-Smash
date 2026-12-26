//! Minimal production-ready backend for Hulk-Smash.
//!
//! Provides health checks, authenticated admin/user management, hub-and-spoke
//! direct messages, per-user opacity settings, telemetry ingestion, and the
//! helper update manifest. Storage is intentionally in memory behind `State`
//! methods so a database-backed implementation can replace it later without
//! changing routes or frontend code.

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{FromRequestParts, Path, Query, State as AxumState};
use axum::http::request::Parts as RequestParts;
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use getrandom::getrandom;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower_http::cors::CorsLayer;
use tracing_subscriber::EnvFilter;

const DEFAULT_PORT: u16 = 8080;
const MAX_MESSAGES: usize = 200;
const ONLINE_WINDOW_SECS: u64 = 15;
const DEFAULT_ADMIN_USERNAME: &str = "admin";
const DEFAULT_ADMIN_PASSWORD: &str = "hulk-admin-change-me";
const ADMIN_USER_ID: &str = "admin";
const MAX_ID_CHARS: usize = 128;
const MAX_USERNAME_CHARS: usize = 64;
const MAX_DISPLAY_NAME_CHARS: usize = 80;
const MAX_PASSWORD_CHARS: usize = 256;
const MAX_MESSAGE_CHARS: usize = 8_000;
const MIN_OPACITY: f64 = 0.2;
const MAX_OPACITY: f64 = 1.0;

static RANDOM_FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

type SharedState = Arc<Mutex<State>>;
type ApiError = (StatusCode, Json<ErrorResponse>);

fn new_state(admin_username: &str, admin_password: &str) -> SharedState {
    Arc::new(Mutex::new(State::bootstrap(admin_username, admin_password)))
}

#[derive(Debug, Default)]
struct State {
    users: BTreeMap<String, UserRecord>,
    sessions: HashMap<String, String>,
    messages: Vec<StoredMessage>,
    next_message_id: u64,
    next_user_seq: u64,
}

#[derive(Debug, Clone)]
struct UserRecord {
    id: String,
    username: String,
    display_name: String,
    role: String,
    password_salt: Vec<u8>,
    password_hash: Vec<u8>,
    app_opacity: f64,
    chat_opacity: f64,
    sync_opacity: bool,
    opacity_locked: bool,
    last_seen: u64,
}

impl UserRecord {
    fn session_view(&self) -> SessionUserView {
        SessionUserView {
            id: self.id.clone(),
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            role: self.role.clone(),
            app_opacity: self.app_opacity,
            chat_opacity: self.chat_opacity,
            sync_opacity: self.sync_opacity,
            opacity_locked: self.opacity_locked,
        }
    }

    fn admin_view(&self, now: u64) -> AdminUserView {
        AdminUserView {
            id: self.id.clone(),
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            online: is_online(self.last_seen, now),
            last_seen: self.last_seen,
            app_opacity: self.app_opacity,
            chat_opacity: self.chat_opacity,
            sync_opacity: self.sync_opacity,
            opacity_locked: self.opacity_locked,
        }
    }

    fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

#[derive(Debug, Clone)]
struct AuthContext {
    user_id: String,
    role: String,
    token: String,
}

struct Authenticated(AuthContext);

impl FromRequestParts<SharedState> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut RequestParts,
        state: &SharedState,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers).ok_or_else(|| {
            api_error(
                StatusCode::UNAUTHORIZED,
                "missing or invalid Authorization bearer token",
            )
        })?;
        let now = now_unix_seconds();
        let guard = lock_state(state);
        let context = guard.authenticate(token, now)?;
        Ok(Authenticated(context))
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredMessage {
    id: u64,
    from_id: String,
    to_id: String,
    message: String,
    timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct SessionUserView {
    id: String,
    username: String,
    display_name: String,
    role: String,
    app_opacity: f64,
    chat_opacity: f64,
    sync_opacity: bool,
    opacity_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct AdminUserView {
    id: String,
    username: String,
    display_name: String,
    online: bool,
    last_seen: u64,
    app_opacity: f64,
    chat_opacity: f64,
    sync_opacity: bool,
    opacity_locked: bool,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Serialize)]
struct LoginResponse {
    token: String,
    user: SessionUserView,
}

#[derive(Debug, Deserialize)]
struct CreateUserRequest {
    #[serde(default)]
    username: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
struct UpdateUserRequest {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AdminOpacityPatchRequest {
    #[serde(default)]
    app_opacity: Option<f64>,
    #[serde(default)]
    chat_opacity: Option<f64>,
    #[serde(default)]
    sync_opacity: Option<bool>,
    #[serde(default)]
    opacity_locked: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SelfOpacityPatchRequest {
    #[serde(default)]
    app_opacity: Option<f64>,
    #[serde(default)]
    chat_opacity: Option<f64>,
    #[serde(default)]
    sync_opacity: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
struct OpacityUpdate {
    app_opacity: Option<f64>,
    chat_opacity: Option<f64>,
    sync_opacity: Option<bool>,
    opacity_locked: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    #[serde(default)]
    to_id: Option<String>,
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
    peer_id: Option<String>,
    after_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct UsersResponse {
    users: Vec<AdminUserView>,
    count: usize,
}

#[derive(Debug, Serialize)]
struct MessagesResponse {
    messages: Vec<StoredMessage>,
    count: usize,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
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

impl State {
    fn bootstrap(admin_username: &str, admin_password: &str) -> Self {
        let mut state = Self::default();
        let username = if admin_username.trim().is_empty() {
            DEFAULT_ADMIN_USERNAME
        } else {
            admin_username.trim()
        };
        let password = if admin_password.is_empty() {
            DEFAULT_ADMIN_PASSWORD
        } else {
            admin_password
        };
        let (password_salt, password_hash) = password_record(password);
        let admin = UserRecord {
            id: ADMIN_USER_ID.to_owned(),
            username: username.to_owned(),
            display_name: "Admin".to_owned(),
            role: "admin".to_owned(),
            password_salt,
            password_hash,
            app_opacity: 1.0,
            chat_opacity: 1.0,
            sync_opacity: false,
            opacity_locked: false,
            last_seen: 0,
        };
        state.users.insert(admin.id.clone(), admin);
        state
    }

    fn authenticate(&self, token: &str, _now: u64) -> Result<AuthContext, ApiError> {
        let user_id = self.sessions.get(token).ok_or_else(|| {
            api_error(StatusCode::UNAUTHORIZED, "invalid or expired session token")
        })?;
        let user = self
            .users
            .get(user_id)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "session user not found"))?;
        Ok(AuthContext {
            user_id: user.id.clone(),
            role: user.role.clone(),
            token: token.to_owned(),
        })
    }

    fn ensure_admin(auth: &AuthContext) -> Result<(), ApiError> {
        if auth.role != "admin" {
            return Err(api_error(StatusCode::FORBIDDEN, "admin access required"));
        }
        Ok(())
    }

    fn admin_user_id(&self) -> Option<String> {
        self.users
            .values()
            .find(|user| user.is_admin())
            .map(|user| user.id.clone())
    }

    fn login(
        &mut self,
        username: &str,
        password: &str,
        now: u64,
    ) -> Result<LoginResponse, ApiError> {
        let username = normalize_required("username", username, MAX_USERNAME_CHARS)?;
        validate_password(password)?;

        let user_id = self
            .users
            .values()
            .find(|user| user.username.eq_ignore_ascii_case(&username))
            .map(|user| user.id.clone());
        let Some(user_id) = user_id else {
            return Err(invalid_credentials());
        };
        let Some(user) = self.users.get(&user_id) else {
            return Err(invalid_credentials());
        };
        if !password_matches(password, &user.password_salt, &user.password_hash) {
            return Err(invalid_credentials());
        }

        let token = loop {
            let candidate = hex_encode(&random_bytes::<32>());
            if !self.sessions.contains_key(&candidate) {
                break candidate;
            }
        };
        self.sessions.insert(token.clone(), user_id.clone());
        let user = self
            .users
            .get_mut(&user_id)
            .ok_or_else(invalid_credentials)?;
        user.last_seen = now;
        let user = user.session_view();
        Ok(LoginResponse { token, user })
    }

    fn logout(&mut self, token: &str) -> Result<(), ApiError> {
        self.sessions.remove(token);
        Ok(())
    }

    fn me(&mut self, auth: &AuthContext, now: u64) -> Result<SessionUserView, ApiError> {
        let user = self
            .users
            .get_mut(&auth.user_id)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "session user not found"))?;
        user.last_seen = now;
        Ok(user.session_view())
    }

    fn admin_list_users(&self, auth: &AuthContext, now: u64) -> Result<UsersResponse, ApiError> {
        Self::ensure_admin(auth)?;
        let mut users = self
            .users
            .values()
            .filter(|user| !user.is_admin())
            .map(|user| user.admin_view(now))
            .collect::<Vec<_>>();
        users.sort_by(|left, right| {
            left.username
                .to_ascii_lowercase()
                .cmp(&right.username.to_ascii_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        let count = users.len();
        Ok(UsersResponse { users, count })
    }

    fn admin_create_user(
        &mut self,
        auth: &AuthContext,
        request: CreateUserRequest,
        now: u64,
    ) -> Result<AdminUserView, ApiError> {
        Self::ensure_admin(auth)?;
        let username = normalize_required("username", &request.username, MAX_USERNAME_CHARS)?;
        let display_name = normalize_required(
            "display_name",
            &request.display_name,
            MAX_DISPLAY_NAME_CHARS,
        )?;
        validate_password(&request.password)?;
        if self.username_taken(&username, None) {
            return Err(api_error(StatusCode::CONFLICT, "username already exists"));
        }
        let id = loop {
            self.next_user_seq = self.next_user_seq.wrapping_add(1);
            let candidate = format!("u-{}", self.next_user_seq);
            if !self.users.contains_key(&candidate) {
                break candidate;
            }
        };
        let (password_salt, password_hash) = password_record(&request.password);
        let user = UserRecord {
            id: id.clone(),
            username,
            display_name,
            role: "user".to_owned(),
            password_salt,
            password_hash,
            app_opacity: 1.0,
            chat_opacity: 1.0,
            sync_opacity: false,
            opacity_locked: false,
            last_seen: 0,
        };
        let view = user.admin_view(now);
        self.users.insert(id, user);
        Ok(view)
    }

    fn admin_update_user(
        &mut self,
        auth: &AuthContext,
        user_id: &str,
        request: UpdateUserRequest,
        now: u64,
    ) -> Result<AdminUserView, ApiError> {
        Self::ensure_admin(auth)?;
        let user_id = user_id.trim();
        let existing = self
            .users
            .get(user_id)
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "user not found"))?;
        if existing.is_admin() {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "admin account cannot be modified here",
            ));
        }

        let username = request
            .username
            .as_deref()
            .map(|value| normalize_required("username", value, MAX_USERNAME_CHARS))
            .transpose()?;
        let display_name = request
            .display_name
            .as_deref()
            .map(|value| normalize_required("display_name", value, MAX_DISPLAY_NAME_CHARS))
            .transpose()?;
        let password = request.password.clone();
        if let Some(value) = &password {
            validate_password(value)?;
        }
        if let Some(username) = &username
            && self.username_taken(username, Some(user_id))
        {
            return Err(api_error(StatusCode::CONFLICT, "username already exists"));
        }

        let password_changed = password.is_some();
        let user = self
            .users
            .get_mut(user_id)
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "user not found"))?;
        if let Some(username) = username {
            user.username = username;
        }
        if let Some(display_name) = display_name {
            user.display_name = display_name;
        }
        if let Some(password) = password {
            let (salt, hash) = password_record(&password);
            user.password_salt = salt;
            user.password_hash = hash;
        }
        let view = user.admin_view(now);
        if password_changed {
            self.sessions.retain(|_, owner| owner != user_id);
        }
        Ok(view)
    }

    fn admin_delete_user(&mut self, auth: &AuthContext, user_id: &str) -> Result<(), ApiError> {
        Self::ensure_admin(auth)?;
        let user_id = user_id.trim();
        let existing = self
            .users
            .get(user_id)
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "user not found"))?;
        if existing.is_admin() {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "admin account cannot be deleted",
            ));
        }
        self.users.remove(user_id);
        self.sessions.retain(|_, owner| owner != user_id);
        self.messages
            .retain(|message| message.from_id != user_id && message.to_id != user_id);
        Ok(())
    }

    fn admin_update_user_opacity(
        &mut self,
        auth: &AuthContext,
        user_id: &str,
        request: AdminOpacityPatchRequest,
        now: u64,
    ) -> Result<AdminUserView, ApiError> {
        Self::ensure_admin(auth)?;
        let user = self
            .users
            .get_mut(user_id.trim())
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "user not found"))?;
        apply_opacity_update(
            user,
            OpacityUpdate {
                app_opacity: request.app_opacity,
                chat_opacity: request.chat_opacity,
                sync_opacity: request.sync_opacity,
                opacity_locked: request.opacity_locked,
            },
        )?;
        Ok(user.admin_view(now))
    }

    fn update_self_opacity(
        &mut self,
        auth: &AuthContext,
        request: SelfOpacityPatchRequest,
        now: u64,
    ) -> Result<SessionUserView, ApiError> {
        let user = self
            .users
            .get_mut(&auth.user_id)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "session user not found"))?;
        if user.role == "user" && user.opacity_locked {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "opacity controls are locked by admin",
            ));
        }
        apply_opacity_update(
            user,
            OpacityUpdate {
                app_opacity: request.app_opacity,
                chat_opacity: request.chat_opacity,
                sync_opacity: request.sync_opacity,
                opacity_locked: None,
            },
        )?;
        user.last_seen = now;
        Ok(user.session_view())
    }

    fn send_message(
        &mut self,
        auth: &AuthContext,
        request: ChatRequest,
        now: u64,
    ) -> Result<ChatResponse, ApiError> {
        let sender = self
            .users
            .get(&auth.user_id)
            .cloned()
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "session user not found"))?;
        let admin_id = self
            .admin_user_id()
            .ok_or_else(|| api_error(StatusCode::INTERNAL_SERVER_ERROR, "admin account missing"))?;
        let message = normalize_required("message", &request.message, MAX_MESSAGE_CHARS)?;
        let requested_to = request
            .to_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let to_id = if sender.is_admin() {
            let to_id = requested_to.ok_or_else(|| {
                api_error(
                    StatusCode::BAD_REQUEST,
                    "to_id is required for admin messages",
                )
            })?;
            if to_id.chars().count() > MAX_ID_CHARS {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    format!("to_id must be at most {MAX_ID_CHARS} characters"),
                ));
            }
            let recipient = self
                .users
                .get(to_id)
                .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "recipient not found"))?;
            recipient.id.clone()
        } else {
            if let Some(to_id) = requested_to
                && to_id != admin_id
            {
                return Err(api_error(
                    StatusCode::FORBIDDEN,
                    "users can only message the admin",
                ));
            }
            admin_id
        };

        let id = self.next_message_id.saturating_add(1);
        self.next_message_id = id;
        let stored = StoredMessage {
            id,
            from_id: sender.id.clone(),
            to_id,
            message,
            timestamp: format_unix_timestamp(now),
        };
        if let Some(user) = self.users.get_mut(&sender.id) {
            user.last_seen = now;
        }
        self.messages.push(stored.clone());
        let excess = self.messages.len().saturating_sub(MAX_MESSAGES);
        if excess > 0 {
            self.messages.drain(0..excess);
        }
        tracing::debug!(
            message_id = stored.id,
            from_id = %sender.id,
            to_id = %stored.to_id,
            "hub message stored"
        );
        Ok(ChatResponse {
            ok: true,
            message: stored,
        })
    }

    fn list_messages(
        &mut self,
        auth: &AuthContext,
        query: MessagesQuery,
        now: u64,
    ) -> Result<MessagesResponse, ApiError> {
        let after_id = parse_after_id(query.after_id.as_deref())?;
        let caller = self
            .users
            .get(&auth.user_id)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "session user not found"))?;
        let peer_id = if caller.is_admin() {
            let peer_id = query
                .peer_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    api_error(
                        StatusCode::BAD_REQUEST,
                        "peer_id is required for admin message queries",
                    )
                })?;
            if peer_id.chars().count() > MAX_ID_CHARS {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    format!("peer_id must be at most {MAX_ID_CHARS} characters"),
                ));
            }
            peer_id.to_owned()
        } else {
            let admin_id = self.admin_user_id().ok_or_else(|| {
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "admin account missing")
            })?;
            admin_id
        };
        let caller_id = auth.user_id.as_str();
        let messages = self
            .messages
            .iter()
            .filter(|message| {
                message.id > after_id
                    && ((message.from_id == caller_id && message.to_id == peer_id)
                        || (message.from_id == peer_id && message.to_id == caller_id))
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Some(user) = self.users.get_mut(&auth.user_id) {
            user.last_seen = now;
        }
        let count = messages.len();
        Ok(MessagesResponse { messages, count })
    }

    fn username_taken(&self, username: &str, except_id: Option<&str>) -> bool {
        self.users.values().any(|user| {
            Some(user.id.as_str()) != except_id && user.username.eq_ignore_ascii_case(username)
        })
    }
}

fn apply_opacity_update(user: &mut UserRecord, update: OpacityUpdate) -> Result<(), ApiError> {
    let app_input = update.app_opacity.map(clamp_opacity).transpose()?;
    let chat_input = update.chat_opacity.map(clamp_opacity).transpose()?;
    let mut app = app_input.unwrap_or(user.app_opacity);
    let mut chat = chat_input.unwrap_or(user.chat_opacity);
    let sync = update.sync_opacity.unwrap_or(user.sync_opacity);
    if sync {
        if app_input.is_some() {
            chat = app;
        } else if chat_input.is_some() {
            app = chat;
        } else {
            chat = app;
        }
    }
    user.app_opacity = app;
    user.chat_opacity = chat;
    user.sync_opacity = sync;
    if let Some(locked) = update.opacity_locked {
        user.opacity_locked = locked;
    }
    Ok(())
}

fn clamp_opacity(value: f64) -> Result<f64, ApiError> {
    if !value.is_finite() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "opacity must be a finite number",
        ));
    }
    Ok(value.clamp(MIN_OPACITY, MAX_OPACITY))
}

fn validate_password(password: &str) -> Result<(), ApiError> {
    if password.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "password must not be empty",
        ));
    }
    if password.chars().count() > MAX_PASSWORD_CHARS {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("password must be at most {MAX_PASSWORD_CHARS} characters"),
        ));
    }
    Ok(())
}

fn invalid_credentials() -> ApiError {
    api_error(StatusCode::UNAUTHORIZED, "invalid username or password")
}

fn password_record(password: &str) -> (Vec<u8>, Vec<u8>) {
    let salt = random_bytes::<16>().to_vec();
    let hash = hash_password(password, &salt);
    (salt, hash)
}

fn hash_password(password: &str, salt: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    hasher.finalize().to_vec()
}

fn password_matches(password: &str, salt: &[u8], expected_hash: &[u8]) -> bool {
    let actual = hash_password(password, salt);
    constant_time_eq(&actual, expected_hash)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right) {
        diff |= left_byte ^ right_byte;
    }
    diff == 0
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if getrandom(&mut bytes).is_ok() {
        return bytes;
    }
    let seed = format!(
        "{}:{}:{}",
        std::process::id(),
        now_unix_nanos(),
        RANDOM_FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let digest = Sha256::digest(seed.as_bytes());
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = digest[index % digest.len()];
    }
    bytes
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0F) as usize] as char);
    }
    output
}

fn is_online(last_seen: u64, now: u64) -> bool {
    now.saturating_sub(last_seen) <= ONLINE_WINDOW_SECS
}

fn configured_admin_credentials() -> (String, String, bool) {
    let username = std::env::var("ADMIN_USERNAME")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_ADMIN_USERNAME.to_owned());
    match std::env::var("ADMIN_PASSWORD") {
        Ok(password) if !password.is_empty() => (username, password, false),
        _ => (username, DEFAULT_ADMIN_PASSWORD.to_owned(), true),
    }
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
    let (admin_username, admin_password, using_default_password) = configured_admin_credentials();
    if using_default_password {
        tracing::warn!(
            "ADMIN_PASSWORD is not set; using the default bootstrap password. Set ADMIN_PASSWORD for production."
        );
    }
    let state = new_state(&admin_username, &admin_password);
    let listener = bind_listener(port).await?;
    let local_address = listener.local_addr()?;
    tracing::info!(%local_address, "hulk-server listening");

    axum::serve(listener, build_app(state))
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
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/me", get(get_me))
        .route("/api/me/opacity", patch(update_my_opacity))
        .route(
            "/api/admin/users",
            get(admin_list_users).post(admin_create_user),
        )
        .route(
            "/api/admin/users/{id}",
            patch(admin_patch_user).delete(admin_delete_user),
        )
        .route(
            "/api/admin/users/{id}/opacity",
            patch(admin_patch_user_opacity),
        )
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

async fn login(
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.login(
        &request.username,
        &request.password,
        now,
    )?))
}

async fn logout(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
) -> Result<Json<OkResponse>, ApiError> {
    let mut guard = lock_state(&state);
    guard.logout(&auth.token)?;
    Ok(Json(OkResponse { ok: true }))
}

async fn get_me(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
) -> Result<Json<SessionUserView>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.me(&auth, now)?))
}

async fn update_my_opacity(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<SelfOpacityPatchRequest>,
) -> Result<Json<SessionUserView>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.update_self_opacity(&auth, request, now)?))
}

async fn admin_list_users(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
) -> Result<Json<UsersResponse>, ApiError> {
    let now = now_unix_seconds();
    let guard = lock_state(&state);
    Ok(Json(guard.admin_list_users(&auth, now)?))
}

async fn admin_create_user(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<CreateUserRequest>,
) -> Result<Json<AdminUserView>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.admin_create_user(&auth, request, now)?))
}

async fn admin_patch_user(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateUserRequest>,
) -> Result<Json<AdminUserView>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.admin_update_user(&auth, &id, request, now)?))
}

async fn admin_delete_user(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Path(id): Path<String>,
) -> Result<Json<OkResponse>, ApiError> {
    let mut guard = lock_state(&state);
    guard.admin_delete_user(&auth, &id)?;
    Ok(Json(OkResponse { ok: true }))
}

async fn admin_patch_user_opacity(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Path(id): Path<String>,
    Json(request): Json<AdminOpacityPatchRequest>,
) -> Result<Json<AdminUserView>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(
        guard.admin_update_user_opacity(&auth, &id, request, now)?,
    ))
}

async fn send_message(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Json(request): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.send_message(&auth, request, now)?))
}

async fn get_messages(
    Authenticated(auth): Authenticated,
    AxumState(state): AxumState<SharedState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<MessagesResponse>, ApiError> {
    let now = now_unix_seconds();
    let mut guard = lock_state(&state);
    Ok(Json(guard.list_messages(&auth, query, now)?))
}

fn parse_after_id(raw: Option<&str>) -> Result<u64, ApiError> {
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

fn api_error(status: StatusCode, message: impl Into<String>) -> ApiError {
    (
        status,
        Json(ErrorResponse {
            error: message.into(),
        }),
    )
}

fn normalize_required(field: &str, value: &str, max_chars: usize) -> Result<String, ApiError> {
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

fn now_unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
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

    const TEST_ADMIN_USERNAME: &str = "admin";
    const TEST_ADMIN_PASSWORD: &str = "secret-admin-pass";

    fn test_app() -> Router {
        build_app(new_state(TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD))
    }

    async fn request_json(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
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

    async fn login(app: &Router, username: &str, password: &str) -> (String, Value) {
        let (status, body) = request_json(
            app,
            "POST",
            "/api/auth/login",
            Some(json!({"username": username, "password": password})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "login failed: {body}");
        let token = body["token"].as_str().expect("token").to_owned();
        (token, body["user"].clone())
    }

    async fn create_user(
        app: &Router,
        admin_token: &str,
        username: &str,
        display_name: &str,
        password: &str,
    ) -> Value {
        let (status, user) = request_json(
            app,
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": username,
                "display_name": display_name,
                "password": password
            })),
            Some(admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create user failed: {user}");
        user
    }

    #[tokio::test]
    async fn health_returns_service_metadata_and_cors_headers() {
        let app = test_app();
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
    async fn login_me_logout_and_removed_public_routes() {
        let app = test_app();
        let (status, body) = request_json(
            &app,
            "POST",
            "/api/auth/login",
            Some(json!({"username": "admin", "password": "wrong"})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].is_string());

        let (status, _body) = request_json(&app, "GET", "/api/me", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (token, user) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;
        assert_eq!(user["id"], "admin");
        assert_eq!(user["username"], "admin");
        assert_eq!(user["display_name"], "Admin");
        assert_eq!(user["role"], "admin");
        assert_eq!(user["app_opacity"], 1.0);
        assert_eq!(user["chat_opacity"], 1.0);
        assert_eq!(user["sync_opacity"], false);
        assert_eq!(user["opacity_locked"], false);

        let (status, me) = request_json(&app, "GET", "/api/me", None, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["id"], "admin");

        let (status, logged_out) =
            request_json(&app, "POST", "/api/auth/logout", None, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(logged_out["ok"], true);
        let (status, _) = request_json(&app, "GET", "/api/me", None, Some(&token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _) = request_json(&app, "GET", "/api/users", None, Some(&token)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = request_json(
            &app,
            "POST",
            "/api/users/register",
            Some(json!({"name": "x"})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admin_user_management_and_password_reset_sessions() {
        let state = new_state(TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD);
        let app = build_app(state.clone());
        let (admin_token, _) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;

        let alice = create_user(&app, &admin_token, "alice", "Alice", "alice-pass").await;
        let alice_id = alice["id"].as_str().unwrap().to_owned();
        assert_eq!(alice["username"], "alice");
        assert_eq!(alice["display_name"], "Alice");
        assert_eq!(alice["online"], false);
        assert_eq!(alice["last_seen"], 0);

        let (status, _) = request_json(
            &app,
            "POST",
            "/api/admin/users",
            Some(json!({"username": "ALICE", "display_name": "Dup", "password": "x"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&admin_token)).await;
        assert_eq!(status, StatusCode::OK);

        let (alice_token, alice_login) = login(&app, "alice", "alice-pass").await;
        assert_eq!(alice_login["role"], "user");
        let (status, _) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&alice_token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = request_json(
            &app,
            "POST",
            "/api/admin/users",
            Some(json!({"username": "bob", "display_name": "Bob", "password": "b"})),
            Some(&alice_token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, list) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&admin_token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["count"], 1);
        assert_eq!(list["users"][0]["id"], alice_id);
        assert_eq!(list["users"][0]["online"], true);
        assert_ne!(list["users"][0]["username"], "admin");

        {
            let mut guard = lock_state(&state);
            guard.users.get_mut(&alice_id).unwrap().last_seen = 0;
        }
        let (_, list) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&admin_token)).await;
        assert_eq!(list["users"][0]["online"], false);
        assert_eq!(list["count"], 1);

        let (status, updated) = request_json(
            &app,
            "PATCH",
            &format!("/api/admin/users/{alice_id}"),
            Some(json!({"display_name": "Alice Updated", "username": "alice2"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["display_name"], "Alice Updated");
        assert_eq!(updated["username"], "alice2");
        let (status, _) = request_json(&app, "GET", "/api/me", None, Some(&alice_token)).await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = request_json(
            &app,
            "PATCH",
            &format!("/api/admin/users/{alice_id}"),
            Some(json!({"password": "new-pass"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = request_json(&app, "GET", "/api/me", None, Some(&alice_token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let _ = login(&app, "alice2", "new-pass").await;

        let (status, _) = request_json(
            &app,
            "DELETE",
            &format!("/api/admin/users/{alice_id}"),
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = request_json(
            &app,
            "PATCH",
            &format!("/api/admin/users/{alice_id}"),
            Some(json!({"display_name": "gone"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, list) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&admin_token)).await;
        assert_eq!(list["count"], 0);
    }

    #[tokio::test]
    async fn hub_and_spoke_messaging_filters_and_updates_heartbeats() {
        let state = new_state(TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD);
        let app = build_app(state.clone());
        let (admin_token, _) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;
        let alice = create_user(&app, &admin_token, "alice", "Alice", "alice-pass").await;
        let bob = create_user(&app, &admin_token, "bob", "Bob", "bob-pass").await;
        let alice_id = alice["id"].as_str().unwrap().to_owned();
        let bob_id = bob["id"].as_str().unwrap().to_owned();
        let (alice_token, _) = login(&app, "alice", "alice-pass").await;
        let (bob_token, _) = login(&app, "bob", "bob-pass").await;

        let (status, sent) = request_json(
            &app,
            "POST",
            "/api/messages",
            Some(json!({"to_id": &bob_id, "message": "trying to bypass"})),
            Some(&alice_token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(sent["error"].is_string());

        let (status, sent) = request_json(
            &app,
            "POST",
            "/api/messages",
            Some(json!({"message": "Hello admin"})),
            Some(&alice_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(sent["ok"], true);
        assert_eq!(sent["message"]["id"], 1);
        assert_eq!(sent["message"]["from_id"], alice_id);
        assert_eq!(sent["message"]["to_id"], "admin");
        assert_eq!(sent["message"]["message"], "Hello admin");

        let (status, sent) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"to_id": "admin", "message": "Hi admin"})),
            Some(&bob_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(sent["message"]["id"], 2);

        let (status, _) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"message": "missing recipient"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, reply) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"to_id": &alice_id, "message": "Hello Alice"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["message"]["id"], 3);
        assert_eq!(reply["message"]["from_id"], "admin");
        assert_eq!(reply["message"]["to_id"], alice_id);

        let (_, bob_messages) = request_json(
            &app,
            "GET",
            &format!("/api/messages?peer_id={alice_id}&after_id=0"),
            None,
            Some(&bob_token),
        )
        .await;
        assert_eq!(bob_messages["count"], 1);
        assert_eq!(bob_messages["messages"][0]["message"], "Hi admin");

        let (_, alice_after) = request_json(
            &app,
            "GET",
            "/api/messages?after_id=1",
            None,
            Some(&alice_token),
        )
        .await;
        assert_eq!(alice_after["count"], 1);
        assert_eq!(alice_after["messages"][0]["id"], 3);

        let (status, missing_peer) = request_json(
            &app,
            "GET",
            "/api/messages?after_id=0",
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            missing_peer["error"]
                .as_str()
                .unwrap_or_default()
                .contains("peer_id")
        );

        let (_, admin_alice) = request_json(
            &app,
            "GET",
            &format!("/api/messages?peer_id={alice_id}&after_id=0"),
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(admin_alice["count"], 2);
        assert_eq!(admin_alice["messages"][0]["message"], "Hello admin");
        assert_eq!(admin_alice["messages"][1]["message"], "Hello Alice");

        {
            let mut guard = lock_state(&state);
            guard.users.get_mut(&alice_id).unwrap().last_seen = 0;
        }
        let (_, _) = request_json(
            &app,
            "GET",
            "/api/messages?after_id=0",
            None,
            Some(&alice_token),
        )
        .await;
        {
            let guard = lock_state(&state);
            assert!(guard.users.get(&alice_id).unwrap().last_seen > 0);
        }

        let (status, _) = request_json(
            &app,
            "POST",
            "/api/messages",
            Some(json!({"to_id": &alice_id, "message": "delete me"})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = request_json(
            &app,
            "DELETE",
            &format!("/api/admin/users/{alice_id}"),
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, admin_alice) = request_json(
            &app,
            "GET",
            &format!("/api/messages?peer_id={alice_id}&after_id=0"),
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(admin_alice["count"], 0);
    }

    #[tokio::test]
    async fn opacity_self_updates_clamp_sync_and_respect_admin_lock() {
        let app = test_app();
        let (admin_token, _) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;
        let user = create_user(&app, &admin_token, "carol", "Carol", "carol-pass").await;
        let user_id = user["id"].as_str().unwrap().to_owned();
        let (user_token, _) = login(&app, "carol", "carol-pass").await;

        let (status, updated) = request_json(
            &app,
            "PATCH",
            "/api/me/opacity",
            Some(json!({"app_opacity": 0.05, "chat_opacity": 1.5})),
            Some(&user_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["app_opacity"], 0.2);
        assert_eq!(updated["chat_opacity"], 1.0);

        let (status, updated) = request_json(
            &app,
            "PATCH",
            "/api/me/opacity",
            Some(json!({"sync_opacity": true, "app_opacity": 0.65})),
            Some(&user_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["sync_opacity"], true);
        assert_eq!(updated["app_opacity"], 0.65);
        assert_eq!(updated["chat_opacity"], 0.65);

        let (status, updated) = request_json(
            &app,
            "PATCH",
            &format!("/api/admin/users/{user_id}/opacity"),
            Some(json!({"opacity_locked": true, "chat_opacity": 0.4})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["opacity_locked"], true);
        assert_eq!(updated["app_opacity"], 0.4);
        assert_eq!(updated["chat_opacity"], 0.4);

        let (status, me) = request_json(&app, "GET", "/api/me", None, Some(&user_token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["opacity_locked"], true);
        assert_eq!(me["app_opacity"], 0.4);
        assert_eq!(me["chat_opacity"], 0.4);

        let (status, locked) = request_json(
            &app,
            "PATCH",
            "/api/me/opacity",
            Some(json!({"app_opacity": 0.9})),
            Some(&user_token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(locked["error"].is_string());

        let (_, list) =
            request_json(&app, "GET", "/api/admin/users", None, Some(&admin_token)).await;
        assert_eq!(list["users"][0]["app_opacity"], 0.4);
        assert_eq!(list["users"][0]["opacity_locked"], true);

        let (status, updated) = request_json(
            &app,
            "PATCH",
            "/api/admin/users/admin/opacity",
            Some(json!({"app_opacity": 0.75, "chat_opacity": 0.5, "sync_opacity": false})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["app_opacity"], 0.75);
        assert_eq!(updated["chat_opacity"], 0.5);

        let (status, admin_self) = request_json(
            &app,
            "PATCH",
            "/api/me/opacity",
            Some(json!({"app_opacity": 0.8})),
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(admin_self["app_opacity"], 0.8);
    }

    #[tokio::test]
    async fn invalid_messages_are_rejected_and_history_is_bounded() {
        let state = new_state(TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD);
        let app = build_app(state.clone());
        let (admin_token, _) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;
        let alice = create_user(&app, &admin_token, "alice", "Alice", "alice-pass").await;
        let alice_id = alice["id"].as_str().unwrap().to_owned();
        let (alice_token, _) = login(&app, "alice", "alice-pass").await;

        let (status, body) = request_json(
            &app,
            "POST",
            "/api/chat",
            Some(json!({"message": "   "})),
            Some(&alice_token),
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
                Some(json!({"to_id": &alice_id, "message": format!("msg {index}")})),
                Some(&admin_token),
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
        let app = test_app();
        let (admin_token, _) = login(&app, TEST_ADMIN_USERNAME, TEST_ADMIN_PASSWORD).await;
        let (status, body) = request_json(
            &app,
            "GET",
            "/api/messages?after_id=nope",
            None,
            Some(&admin_token),
        )
        .await;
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
        let app = test_app();
        let (status, telemetry) = request_json(
            &app,
            "POST",
            "/api/telemetry",
            Some(json!({"event": "overlay_show", "nested": [1, 2, 3]})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(telemetry, json!({"ok": true}));

        let (status, manifest) =
            request_json(&app, "GET", "/api/update/manifest", None, None).await;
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

    #[test]
    fn password_hashing_uses_random_salted_digests() {
        let (salt_one, hash_one) = password_record("same-pass");
        let (salt_two, hash_two) = password_record("same-pass");
        assert_ne!(salt_one, salt_two);
        assert_ne!(hash_one, hash_two);
        assert!(password_matches("same-pass", &salt_one, &hash_one));
        assert!(!password_matches("wrong-pass", &salt_one, &hash_one));
    }
}
