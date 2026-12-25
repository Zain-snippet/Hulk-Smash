//! Wire-contract tests for Hulk-Smash's own service API.
//!
//! These tests start a loopback HTTP mock Hulk-Smash service and drive the
//! production WinHTTP transport, account/checkout client, update check, and
//! telemetry upload against it. They assert the observed route/field surface
//! and force/optional semantics without using any target domain.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hulk_smash::helper::auth::{
    self, AuthService, DeviceFingerprint, ValidateSessionRequest, verify_signature_hex,
};
use hulk_smash::helper::net::{ApiClient, WinHttpTransport};
use hulk_smash::helper::telemetry::TelemetryStore;
use hulk_smash::helper::update::{
    self, UpdateAction, UpdateDecision, UpdateManifest, UpdatePresenter,
};
use hulk_smash::shared;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Value,
    raw_body: String,
}

impl RecordedRequest {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

struct MockService {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockService {
    fn start<F>(mut handler: F) -> Self
    where
        F: FnMut(&RecordedRequest) -> (u16, String) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock service");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_for_thread = requests.clone();
        let handle = thread::spawn(move || {
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Accepted sockets inherit the listener's non-blocking
                        // mode on Windows; restore blocking I/O so reads wait
                        // for request data instead of failing with WouldBlock.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let request = match read_request(&mut stream) {
                            Ok(request) => request,
                            Err(error) => {
                                let _ = write_response(
                                    &mut stream,
                                    400,
                                    &json!({ "error": format!("bad request: {error}") })
                                        .to_string(),
                                );
                                continue;
                            }
                        };
                        requests_for_thread.lock().unwrap().push(request.clone());
                        let (status, body) = handler(&request);
                        let _ = write_response(&mut stream, status, &body);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            requests,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn finish(mut self) -> Vec<RecordedRequest> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.join().expect("mock service thread");
        }
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before request headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        if buffer.len() > 64 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
    };
    let headers_text = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = headers_text.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < header_end + content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let raw_body = String::from_utf8_lossy(&buffer[header_end..]).into_owned();
    let body = if raw_body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&raw_body).unwrap_or(Value::String(raw_body.clone()))
    };
    Ok(RecordedRequest {
        method,
        target,
        headers,
        body,
        raw_body,
    })
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    // Graceful close: send FIN first so WinHTTP sees a complete response,
    // then drain until the client closes. Dropping the socket without this
    // can emit a TCP RST that discards buffered response data on the client
    // (intermittent 0x80072F78 on loopback).
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let mut drain = [0u8; 1024];
    loop {
        match stream.read(&mut drain) {
            Ok(0) | Err(_) => break,
            Ok(_) => continue,
        }
    }
    Ok(())
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hulk-smash-wire-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fingerprint() -> DeviceFingerprint {
    DeviceFingerprint {
        guid: "wire-guid".to_owned(),
        cpu: "Wire CPU".to_owned(),
        board: "Wire Board".to_owned(),
        product: "Wire Product".to_owned(),
        volume_serial: 0x1234_abcd,
    }
}

fn mock_handler(request: &RecordedRequest) -> (u16, String) {
    let path = request.path();
    if request.method == shared::HTTP_METHOD_GET && path == shared::API_UPDATE_MANIFEST_PATH {
        // No download_url: apply_update must fail fast with "manifest has no
        // download_url" instead of fetching a URL that cannot resolve in the
        // wire test sandbox.
        return (
            200,
            json!({
                "version": "99.0.0",
                "force": "force=1",
                "notes": "wire test"
            })
            .to_string(),
        );
    }
    match (request.method.as_str(), path) {
        (shared::HTTP_METHOD_POST, shared::API_DEVICE_SESSIONS_START_PATH) => (
            200,
            json!({
                "session_id": "wire-session",
                "poll_token": "wire-poll",
                "browser_url": "https://assistant.hulk-smash.invalid/sign-in"
            })
            .to_string(),
        ),
        (shared::HTTP_METHOD_POST, shared::API_DEVICE_SESSIONS_POLL_PATH) => (
            200,
            json!({
                "status": "ready",
                "app_token": "wire-app-token",
                "account_id": "wire-account"
            })
            .to_string(),
        ),
        (shared::HTTP_METHOD_POST, shared::API_APP_CHALLENGE_PATH) => {
            let purpose = request
                .body
                .get("purpose")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            (
                200,
                json!({
                    "challenge_id": format!("challenge-{purpose}"),
                    "nonce": format!("nonce-{purpose}")
                })
                .to_string(),
            )
        }
        (shared::HTTP_METHOD_POST, shared::API_APP_VALIDATE_SESSION_PATH) => (
            200,
            json!({
                "status": "ready",
                "account_id": "wire-account",
                "app_token": "wire-app-token"
            })
            .to_string(),
        ),
        (shared::HTTP_METHOD_POST, shared::API_APP_CHECKOUT_LINK_PATH) => (
            200,
            json!({ "checkout_url": "https://assistant.hulk-smash.invalid/checkout" }).to_string(),
        ),
        (shared::HTTP_METHOD_POST, shared::API_TELEMETRY_PATH) => {
            let accepted = request
                .body
                .get("events")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            (200, json!({ "accepted": accepted }).to_string())
        }
        _ => (
            404,
            json!({ "error": format!("unexpected route {} {}", request.method, path) }).to_string(),
        ),
    }
}

struct RecordingPresenter {
    offered: Vec<String>,
    forced: Vec<String>,
}

impl UpdatePresenter for RecordingPresenter {
    fn offer_optional(&mut self, manifest: &UpdateManifest) -> bool {
        self.offered.push(manifest.version.clone());
        true
    }

    fn require_forced(&mut self, manifest: &UpdateManifest) {
        self.forced.push(manifest.version.clone());
    }
}

#[test]
fn mock_service_contract_covers_auth_checkout_update_and_telemetry() {
    let service = MockService::start(mock_handler);
    let dir = temp_dir("flow");
    let fp = fingerprint();
    let expected_device_id = fp.device_id();
    let telemetry = TelemetryStore::new(&dir);

    // Pre-create the real DPAPI-protected CNG device key so the mock service
    // sees the same public key that signs later challenges.
    let seeded_key = auth::load_or_create_device_key(&dir).expect("seed device key");
    let expected_public_key = seeded_key.public_key_hex();

    let api = ApiClient::new(service.base_url(), Arc::new(WinHttpTransport::new()));
    let accounts = AuthService::with_fingerprint(&api, &dir, fp).with_telemetry(telemetry.clone());

    let sign_in = accounts.sign_in();
    assert_eq!(
        sign_in.result,
        shared::AUTH_RESULT_WAITING_SIGN_IN,
        "sign_in detail: {:?}",
        sign_in.detail
    );
    assert_eq!(sign_in.status, shared::STATUS_SIGN_IN_PENDING);
    assert_eq!(
        sign_in.open_url.as_deref(),
        Some("https://assistant.hulk-smash.invalid/sign-in")
    );

    let first_check = accounts.check_account();
    assert_eq!(
        first_check.result,
        shared::AUTH_RESULT_READY,
        "first_check detail: {:?}",
        first_check.detail
    );
    assert_eq!(first_check.status, shared::STATUS_READY);
    let credentials = auth::load_credentials(&dir)
        .expect("load credentials")
        .expect("credentials exist");
    assert_eq!(credentials.app_token.as_deref(), Some("wire-app-token"));
    assert_eq!(credentials.account_id.as_deref(), Some("wire-account"));
    assert_eq!(
        credentials.device_id.as_deref(),
        Some(expected_device_id.as_str())
    );
    assert!(credentials.pending_session.is_none());

    let second_check = accounts.check_account();
    assert_eq!(
        second_check.result,
        shared::AUTH_RESULT_READY,
        "second_check detail: {:?}",
        second_check.detail
    );
    assert_eq!(second_check.status, shared::STATUS_READY);

    let checkout = accounts.add_time();
    assert_eq!(
        checkout.result,
        shared::AUTH_RESULT_READY,
        "checkout detail: {:?}",
        checkout.detail
    );
    assert_eq!(checkout.status, shared::STATUS_READY);
    assert_eq!(
        checkout.open_url.as_deref(),
        Some("https://assistant.hulk-smash.invalid/checkout")
    );

    let decision = update::check_for_update(&api, shared::PACKAGE_VERSION, Some(&telemetry))
        .expect("update manifest");
    let manifest = match &decision {
        UpdateDecision::Forced(manifest) => manifest.clone(),
        other => panic!("expected forced update decision, got {other:?}"),
    };
    assert_eq!(manifest.version, "99.0.0");
    assert!(manifest.force);
    let mut presenter = RecordingPresenter {
        offered: Vec::new(),
        forced: Vec::new(),
    };
    let action = update::handle_update_decision(decision, &mut presenter);
    assert_eq!(action, UpdateAction::Forced(manifest.clone()));
    assert_eq!(presenter.forced, vec!["99.0.0"]);
    assert!(presenter.offered.is_empty());
    assert_eq!(
        update::apply_update(&manifest, Some(&telemetry)),
        Err(update::UpdateApplyError::Io(
            "manifest has no download_url".to_owned()
        ))
    );

    let upload = telemetry.upload_pending(&api).expect("upload telemetry");
    assert!(upload.uploaded_events >= 10);
    assert_eq!(upload.remaining_events, 0);
    assert_eq!(telemetry.pending_count().unwrap(), 0);

    let requests = service.finish();
    assert_eq!(requests.len(), 8, "unexpected request count: {requests:?}");

    for request in &requests {
        assert_eq!(
            request.header("user-agent"),
            Some(shared::user_agent().as_str()),
            "User-Agent mismatch on {} {}",
            request.method,
            request.target
        );
        if request.method == shared::HTTP_METHOD_POST {
            assert_eq!(
                request.header("content-type"),
                Some(shared::HTTP_CONTENT_TYPE_JSON),
                "Content-Type mismatch on {}",
                request.path()
            );
            assert!(
                !request.raw_body.trim().is_empty(),
                "POST {} has no JSON body",
                request.path()
            );
        } else {
            assert_eq!(request.header("content-type"), None);
        }
    }

    // 0: /api/device-sessions/start
    assert_eq!(requests[0].method, shared::HTTP_METHOD_POST);
    assert_eq!(requests[0].path(), shared::API_DEVICE_SESSIONS_START_PATH);
    assert_eq!(requests[0].body["device_id"], expected_device_id);
    assert_eq!(requests[0].body["public_key"], expected_public_key);
    assert_eq!(requests[0].body["app_version"], shared::PACKAGE_VERSION);
    assert_eq!(
        requests[0].body["platform"],
        shared::UPDATE_MANIFEST_PLATFORM
    );

    // 1: /api/device-sessions/poll
    assert_eq!(requests[1].method, shared::HTTP_METHOD_POST);
    assert_eq!(requests[1].path(), shared::API_DEVICE_SESSIONS_POLL_PATH);
    assert_eq!(requests[1].body["session_id"], "wire-session");
    assert_eq!(requests[1].body["poll_token"], "wire-poll");

    // 2: account-check challenge
    assert_eq!(requests[2].path(), shared::API_APP_CHALLENGE_PATH);
    assert_eq!(
        requests[2].body["app_token"],
        shared::SERVICE_CLIENT_APP_TOKEN
    );
    assert_eq!(
        requests[2].body["purpose"],
        shared::SERVICE_PURPOSE_ACCOUNT_CHECK
    );

    // 3: /api/app/validate-session
    assert_eq!(requests[3].path(), shared::API_APP_VALIDATE_SESSION_PATH);
    let validated: ValidateSessionRequest =
        serde_json::from_value(requests[3].body.clone()).expect("validate payload fields");
    assert_eq!(validated.app_token, "wire-app-token");
    assert_eq!(validated.challenge_id, "challenge-account_check");
    assert_eq!(validated.device_id, expected_device_id);
    assert_eq!(validated.app_version, shared::PACKAGE_VERSION);
    assert_eq!(validated.platform, shared::UPDATE_MANIFEST_PLATFORM);
    assert_eq!(validated.product_id, shared::SERVICE_PRODUCT_ID);
    assert_eq!(
        validated.text_checksum,
        auth::sha256_hex(b"nonce-account_check")
    );
    assert!(verify_signature_hex(
        &expected_public_key,
        b"nonce-account_check",
        &validated.signature
    ));
    assert!(!verify_signature_hex(
        &expected_public_key,
        b"nonce-account_check-mutated",
        &validated.signature
    ));

    // 4: checkout challenge
    assert_eq!(requests[4].path(), shared::API_APP_CHALLENGE_PATH);
    assert_eq!(
        requests[4].body["purpose"],
        shared::SERVICE_PURPOSE_CHECKOUT
    );

    // 5: /api/checkout-link
    assert_eq!(requests[5].path(), shared::API_APP_CHECKOUT_LINK_PATH);
    let checkout_body = &requests[5].body;
    assert_eq!(checkout_body["app_token"], "wire-app-token");
    assert_eq!(checkout_body["challenge_id"], "challenge-checkout");
    assert_eq!(checkout_body["device_id"], expected_device_id);
    assert_eq!(checkout_body["account_id"], "wire-account");
    assert!(verify_signature_hex(
        &expected_public_key,
        b"nonce-checkout",
        checkout_body["signature"].as_str().unwrap()
    ));

    // 6: update manifest GET
    assert_eq!(requests[6].method, shared::HTTP_METHOD_GET);
    assert_eq!(
        requests[6].target,
        format!(
            "{}?platform=windows&version={}",
            shared::API_UPDATE_MANIFEST_PATH,
            shared::PACKAGE_VERSION
        )
    );

    // 7: telemetry upload
    assert_eq!(requests[7].path(), shared::API_TELEMETRY_PATH);
    let events = requests[7].body["events"].as_array().expect("events array");
    let names: Vec<&str> = events
        .iter()
        .filter_map(|event| event["name"].as_str())
        .collect();
    for required in [
        shared::DIAG_EVENT_AUTH_SIGN_IN,
        shared::DIAG_EVENT_AUTH_SESSION_START,
        shared::DIAG_EVENT_AUTH_SESSION_POLL,
        shared::DIAG_EVENT_AUTH_CHALLENGE,
        shared::DIAG_EVENT_AUTH_VALIDATE,
        shared::DIAG_EVENT_AUTH_ADD_TIME,
        shared::DIAG_EVENT_AUTH_CHECKOUT,
        shared::DIAG_EVENT_UPDATE_CHECK,
        shared::DIAG_EVENT_UPDATE_AVAILABLE,
        shared::DIAG_EVENT_UPDATE_FORCED,
        shared::DIAG_EVENT_UPDATE_DOWNLOAD_START,
    ] {
        assert!(
            names.contains(&required),
            "telemetry batch missing {required}: {names:?}"
        );
    }
    for event in events {
        assert!(event["timestamp_ms"].as_u64().is_some());
    }

    // Local reset deletes DPAPI/device-key files after the wire flow.
    let reset = accounts.reset_local_account();
    assert_eq!(reset.result, shared::AUTH_RESULT_SIGN_IN_REQUIRED);
    assert_eq!(reset.status, shared::STATUS_SIGN_IN_REQUIRED);
    assert!(!auth::device_key_path(&dir).exists());
    assert!(!auth::credentials_path(&dir).exists());
    let _ = std::fs::remove_dir_all(&dir);
}
