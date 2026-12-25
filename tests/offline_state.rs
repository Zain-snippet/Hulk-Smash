//! Offline state tests for keys, credentials, telemetry queues, and atomic
//! file update behavior.
//!
//! These tests exercise the public local-state surface with temporary
//! directories and never contact a real network service.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use hulk_smash::helper::auth::{self, Credentials, PendingSession, verify_signature};
use hulk_smash::helper::net::{ApiClient, HttpMethod, JsonResponse, JsonTransport, NetError};
use hulk_smash::helper::telemetry::{TelemetryError, TelemetryStore};
use hulk_smash::shared;
use serde_json::Value;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hulk-smash-offline-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn device_key_is_dpapi_protected_and_reloads_after_restart() {
    let dir = temp_dir("key");
    let key = auth::load_or_create_device_key(&dir).expect("create key");
    let key_path = auth::device_key_path(&dir);
    assert_eq!(key_path.file_name().unwrap(), shared::DEVICE_KEY_FILE_NAME);
    assert!(key_path.is_file());
    let raw = fs::read(&key_path).unwrap();
    assert!(raw.starts_with(b"HULKKEY1"));
    assert!(
        !raw.windows(key.private_blob().len())
            .any(|window| window == key.private_blob()),
        "private key bytes must not appear in plaintext on disk"
    );

    let signature = key.sign(b"offline-challenge").expect("sign");
    assert!(verify_signature(
        key.public_blob(),
        b"offline-challenge",
        &signature
    ));
    assert!(!verify_signature(key.public_blob(), b"other", &signature));

    let reloaded = auth::load_device_key(&dir)
        .expect("load key")
        .expect("key exists");
    assert_eq!(reloaded.public_key_hex(), key.public_key_hex());
    assert_eq!(reloaded.private_blob(), key.private_blob());
    assert!(verify_signature(
        reloaded.public_blob(),
        b"offline-challenge",
        &signature
    ));

    // Corrupt or wrong-header key files are reported and never overwritten.
    let mut corrupt = raw.clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0x7f;
    fs::write(&key_path, &corrupt).unwrap();
    assert!(auth::load_or_create_device_key(&dir).is_err());
    assert_eq!(fs::read(&key_path).unwrap(), corrupt);

    fs::write(&key_path, b"plain-text-key").unwrap();
    assert!(auth::load_or_create_device_key(&dir).is_err());
    assert_eq!(fs::read(&key_path).unwrap(), b"plain-text-key");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn credentials_are_dpapi_protected_and_replaced_atomically() {
    let dir = temp_dir("credentials");
    let credentials = Credentials {
        app_token: Some("secret-app-token".to_owned()),
        account_id: Some("account-1".to_owned()),
        device_id: Some("device-1".to_owned()),
        pending_session: Some(PendingSession {
            session_id: "session-1".to_owned(),
            poll_token: "poll-1".to_owned(),
            browser_url: Some("https://assistant.hulk-smash.invalid/sign-in".to_owned()),
        }),
    };
    auth::save_credentials(&dir, &credentials).expect("save credentials");
    let path = auth::credentials_path(&dir);
    assert_eq!(path.file_name().unwrap(), shared::CREDENTIALS_FILE_NAME);
    let raw = fs::read(&path).unwrap();
    assert!(raw.starts_with(b"HULKCRD1"));
    assert!(
        !raw.windows(b"secret-app-token".len())
            .any(|window| window == b"secret-app-token"),
        "account token must be DPAPI-protected on disk"
    );
    assert_eq!(auth::load_credentials(&dir).unwrap().unwrap(), credentials);

    let updated = Credentials {
        app_token: Some("secret-app-token-2".to_owned()),
        account_id: Some("account-2".to_owned()),
        device_id: credentials.device_id.clone(),
        pending_session: None,
    };
    auth::save_credentials(&dir, &updated).expect("replace credentials");
    assert_eq!(auth::load_credentials(&dir).unwrap().unwrap(), updated);
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![shared::CREDENTIALS_FILE_NAME.to_owned()]);
    assert!(!names.iter().any(|name| name.ends_with(".tmp")));

    // Existing corrupt credentials are reported and never silently replaced.
    let corrupt = b"not-a-dpapi-file".to_vec();
    fs::write(&path, &corrupt).unwrap();
    assert!(auth::load_credentials(&dir).is_err());
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn local_reset_removes_identity_and_saved_credentials_idempotently() {
    let dir = temp_dir("reset");
    let _ = auth::load_or_create_device_key(&dir).expect("create key");
    auth::save_credentials(&dir, &Credentials::default()).expect("save credentials");
    assert!(auth::device_key_path(&dir).is_file());
    assert!(auth::credentials_path(&dir).is_file());

    auth::reset_local_files(&dir).expect("reset files");
    assert!(!auth::device_key_path(&dir).exists());
    assert!(!auth::credentials_path(&dir).exists());
    auth::reset_local_files(&dir).expect("reset is idempotent");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn atomic_write_replaces_existing_file_without_leaving_temp_files() {
    let dir = temp_dir("atomic");
    let target = dir.join("state.dat");
    shared::atomic_write(&target, b"first").expect("initial atomic write");
    assert_eq!(fs::read(&target).unwrap(), b"first");

    shared::atomic_write(&target, b"second-version").expect("replace atomic write");
    assert_eq!(fs::read(&target).unwrap(), b"second-version");
    let entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["state.dat".to_owned()]);

    // Writing through a missing nested directory creates the parent.
    let nested = dir.join("nested").join("file.bin");
    shared::atomic_write(&nested, b"nested").expect("nested atomic write");
    assert_eq!(fs::read(&nested).unwrap(), b"nested");
    let _ = fs::remove_dir_all(&dir);
}

struct FlakyTransport {
    calls: AtomicUsize,
    uploaded_batches: Mutex<Vec<Vec<String>>>,
}

impl JsonTransport for FlakyTransport {
    fn send_json(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<&Value>,
    ) -> Result<JsonResponse, NetError> {
        assert_eq!(method, HttpMethod::Post);
        assert!(url.ends_with(shared::API_TELEMETRY_PATH));
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            return Err(NetError::Transport("offline".to_owned()));
        }
        let events = body
            .and_then(|body| body.get("events"))
            .and_then(Value::as_array)
            .expect("events array");
        let names: Vec<String> = events
            .iter()
            .map(|event| event["name"].as_str().unwrap().to_owned())
            .collect();
        self.uploaded_batches.lock().unwrap().push(names.clone());
        Ok(JsonResponse {
            status: 200,
            body: serde_json::json!({ "accepted": names.len() }),
        })
    }
}

#[test]
fn offline_telemetry_queue_retains_failed_batch_and_retries_later() {
    let dir = temp_dir("telemetry");
    let store = TelemetryStore::new(&dir);
    assert_eq!(
        store.event_log_path().file_name().unwrap(),
        shared::EVENTS_LOG_FILE_NAME
    );
    assert_eq!(
        store.queue_path().file_name().unwrap(),
        shared::TELEMETRY_QUEUE_FILE_NAME
    );
    assert_eq!(
        store.sending_path().file_name().unwrap(),
        shared::TELEMETRY_SENDING_FILE_NAME
    );

    store.record_event("app_launch").unwrap();
    store
        .record_event_with_detail("overlay_show", "bounded detail")
        .unwrap();
    let log = fs::read_to_string(store.event_log_path()).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("app_launch"));
    assert!(log.contains("overlay_show"));
    let queue_text = fs::read_to_string(store.queue_path()).unwrap();
    assert_eq!(queue_text.lines().count(), 2);
    for line in queue_text.lines() {
        let parsed: Value = serde_json::from_str(line).expect("NDJSON event");
        assert!(parsed["name"].is_string());
        assert!(parsed["timestamp_ms"].as_u64().is_some());
    }
    assert_eq!(store.pending_count().unwrap(), 2);

    let transport = Arc::new(FlakyTransport {
        calls: AtomicUsize::new(0),
        uploaded_batches: Mutex::new(Vec::new()),
    });
    let api = ApiClient::new("http://127.0.0.1:9", transport.clone());

    let first = store.upload_pending(&api).unwrap_err();
    assert!(matches!(first, TelemetryError::Network(_)));
    assert!(store.sending_path().is_file());
    assert!(!store.queue_path().exists());
    assert_eq!(
        fs::read_to_string(store.sending_path())
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(store.pending_count().unwrap(), 2);

    // New events accumulate in the active queue while the failed batch awaits
    // retry in telemetry.sending.ndjson.
    store.record_event("app_quit").unwrap();
    assert!(store.queue_path().is_file());
    assert_eq!(store.pending_count().unwrap(), 3);

    let upload = store.upload_pending(&api).expect("retry upload");
    assert_eq!(upload.uploaded_events, 3);
    assert_eq!(upload.remaining_events, 0);
    assert_eq!(store.pending_count().unwrap(), 0);
    assert!(!store.sending_path().exists());
    assert!(!store.queue_path().exists());

    let batches = transport.uploaded_batches.lock().unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0], vec!["app_launch", "overlay_show"]);
    assert_eq!(batches[1], vec!["app_quit"]);
    let _ = fs::remove_dir_all(&dir);
}
