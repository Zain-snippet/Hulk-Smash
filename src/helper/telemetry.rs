//! Local event log, bounded NDJSON telemetry queue, batch upload, and
//! diagnostics history.
//!
//! Events append to `events.log` and `telemetry.ndjson` under the Hulk-Smash
//! data directory. Upload moves the active queue through
//! `telemetry.sending.ndjson`; failed batches remain in that file for retry,
//! while new events continue to accumulate in `telemetry.ndjson`.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::shared;

use super::net::{ApiClient, NetError};

static TELEMETRY_FILE_LOCK: Mutex<()> = Mutex::new(());
static TELEMETRY_UPLOAD_LOCK: Mutex<()> = Mutex::new(());
/// In-process cache of line counts for telemetry files. It avoids re-reading
/// the whole event log/queue on every recorded event (important for frequent
/// events such as `input_ok`) while still trimming from the actual file the
/// first time a path is seen or when a limit is exceeded.
static TELEMETRY_LINE_COUNTS: LazyLock<Mutex<HashMap<PathBuf, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One queued telemetry event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryEvent {
    pub name: String,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl TelemetryEvent {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            timestamp_ms: current_time_millis(),
            detail: None,
        }
    }

    pub fn with_detail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            timestamp_ms: current_time_millis(),
            detail: Some(detail.into()),
        }
    }
}

fn current_time_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Telemetry upload payload posted to `/api/telemetry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBatch {
    pub events: Vec<TelemetryEvent>,
}

/// Response accepted by Hulk-Smash's own `/api/telemetry` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TelemetryBatchResponse {
    #[serde(default)]
    pub accepted: usize,
}

/// Result summary of one upload pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryUpload {
    pub uploaded_events: usize,
    pub remaining_events: usize,
}

/// Storage or network failure during telemetry operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelemetryError {
    Storage(String),
    Network(NetError),
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TelemetryError::Storage(detail) => write!(formatter, "telemetry storage: {detail}"),
            TelemetryError::Network(error) => write!(formatter, "telemetry network: {error}"),
        }
    }
}

impl std::error::Error for TelemetryError {}

impl From<String> for TelemetryError {
    fn from(error: String) -> Self {
        TelemetryError::Storage(error)
    }
}

impl From<NetError> for TelemetryError {
    fn from(error: NetError) -> Self {
        TelemetryError::Network(error)
    }
}

/// File-backed telemetry store under the Hulk-Smash data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryStore {
    data_dir: PathBuf,
}

impl TelemetryStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn event_log_path(&self) -> PathBuf {
        self.data_dir.join(shared::EVENTS_LOG_FILE_NAME)
    }

    pub fn queue_path(&self) -> PathBuf {
        self.data_dir.join(shared::TELEMETRY_QUEUE_FILE_NAME)
    }

    pub fn sending_path(&self) -> PathBuf {
        self.data_dir.join(shared::TELEMETRY_SENDING_FILE_NAME)
    }

    /// Appends a telemetry event to the event log and NDJSON queue, applying
    /// bounded cleanup to both files.
    pub fn record_event(&self, event: &str) -> Result<(), String> {
        let event = TelemetryEvent::new(event);
        self.record(event)
    }

    pub fn record_event_with_detail(&self, event: &str, detail: &str) -> Result<(), String> {
        let event = TelemetryEvent::with_detail(event, detail);
        self.record(event)
    }

    fn record(&self, event: TelemetryEvent) -> Result<(), String> {
        let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
        fs::create_dir_all(&self.data_dir).map_err(|error| {
            format!(
                "failed to create telemetry directory {}: {error}",
                self.data_dir.display()
            )
        })?;

        let log_line = format!(
            "{} {}\n",
            event.timestamp_ms,
            sanitize_log_text(&event.name)
        );
        let log_path = self.event_log_path();
        let log_before = tracked_line_count(&log_path)?;
        append_bytes(&log_path, log_line.as_bytes())?;
        set_tracked_line_count(&log_path, log_before.saturating_add(1));
        self.trim_event_log_unlocked()?;

        let mut ndjson = serde_json::to_vec(&event)
            .map_err(|error| format!("failed to serialize telemetry event: {error}"))?;
        ndjson.push(b'\n');
        let queue_path = self.queue_path();
        let queue_before = tracked_line_count(&queue_path)?;
        append_bytes(&queue_path, &ndjson)?;
        set_tracked_line_count(&queue_path, queue_before.saturating_add(1));
        self.trim_queue_unlocked()?;
        Ok(())
    }

    /// Returns the most recent persisted diagnostic log lines, oldest first.
    pub fn recent_events(&self, limit: usize) -> Result<Vec<String>, String> {
        let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
        let limit = limit.min(shared::TELEMETRY_EVENT_LOG_LIMIT);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let contents = match fs::read_to_string(self.event_log_path()) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(format!(
                    "failed to read {}: {error}",
                    self.event_log_path().display()
                ));
            }
        };
        let lines: Vec<&str> = contents.lines().collect();
        let start = lines.len().saturating_sub(limit);
        Ok(lines[start..]
            .iter()
            .map(|line| (*line).to_owned())
            .collect())
    }

    /// Number of events waiting in the active and sending queue files.
    pub fn pending_count(&self) -> Result<usize, String> {
        let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
        let active = read_events_unlocked(&self.queue_path())?;
        let sending = read_events_unlocked(&self.sending_path())?;
        Ok(active.len() + sending.len())
    }

    /// Uploads queued batches to `/api/telemetry`. Failed batches remain in
    /// `telemetry.sending.ndjson` for retry while new events stay in
    /// `telemetry.ndjson`.
    pub fn upload_pending(&self, api: &ApiClient) -> Result<TelemetryUpload, TelemetryError> {
        let _upload_guard = lock_unpoisoned(&TELEMETRY_UPLOAD_LOCK);
        let mut uploaded_events = 0usize;

        loop {
            // Ensure the retry file exists before selecting a batch. File
            // locking is released during network I/O so UI event recording
            // never blocks on the network.
            {
                let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
                fs::create_dir_all(&self.data_dir)
                    .map_err(|error| TelemetryError::Storage(error.to_string()))?;
                let sending_events = read_events_unlocked(&self.sending_path())?;
                if sending_events.is_empty() {
                    if self.sending_path().exists() {
                        remove_if_exists(&self.sending_path())?;
                    }
                    let active_events = read_events_unlocked(&self.queue_path())?;
                    if active_events.is_empty() {
                        if self.queue_path().exists() {
                            remove_if_exists(&self.queue_path())?;
                        }
                        return Ok(TelemetryUpload {
                            uploaded_events,
                            remaining_events: 0,
                        });
                    }
                    fs::rename(self.queue_path(), self.sending_path()).map_err(|error| {
                        TelemetryError::Storage(format!(
                            "failed to move telemetry queue {} to {}: {error}",
                            self.queue_path().display(),
                            self.sending_path().display()
                        ))
                    })?;
                    set_tracked_line_count(&self.queue_path(), 0);
                    set_tracked_line_count(&self.sending_path(), active_events.len());
                }
            }

            let batch = {
                let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
                let events = read_events_unlocked(&self.sending_path())?;
                if events.is_empty() {
                    remove_if_exists(&self.sending_path())?;
                    continue;
                }
                let count = events.len().min(shared::TELEMETRY_BATCH_SIZE);
                events[..count].to_vec()
            };

            let request = TelemetryBatch {
                events: batch.clone(),
            };
            let response: TelemetryBatchResponse =
                api.post(shared::API_TELEMETRY_PATH, &request)?;
            let accepted = if response.accepted == 0 {
                batch.len()
            } else {
                response.accepted.min(batch.len())
            };
            // Contract is batch-atomic: a successful response acknowledges the
            // whole batch. `accepted` is validated above but never causes a
            // partial batch to be dropped.
            let consumed = batch.len();

            {
                let _guard = lock_unpoisoned(&TELEMETRY_FILE_LOCK);
                let mut events = read_events_unlocked(&self.sending_path())?;
                let remove_count = consumed.min(events.len());
                events.drain(..remove_count);
                if events.is_empty() {
                    remove_if_exists(&self.sending_path())?;
                } else {
                    write_ndjson_unlocked(&self.sending_path(), &events)?;
                }
            }
            uploaded_events += consumed;
            let _ = accepted;
        }
    }

    fn trim_event_log_unlocked(&self) -> Result<(), String> {
        let path = self.event_log_path();
        if tracked_line_count(&path)? <= shared::TELEMETRY_EVENT_LOG_LIMIT {
            return Ok(());
        }
        let contents = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let lines: Vec<&str> = contents.lines().collect();
        if lines.len() <= shared::TELEMETRY_EVENT_LOG_LIMIT {
            set_tracked_line_count(&path, lines.len());
            return Ok(());
        }
        let keep = &lines[lines.len() - shared::TELEMETRY_EVENT_LOG_LIMIT..];
        let mut output = keep.join("\n");
        output.push('\n');
        shared::atomic_write(&path, output.as_bytes())?;
        set_tracked_line_count(&path, keep.len());
        Ok(())
    }

    fn trim_queue_unlocked(&self) -> Result<(), String> {
        let path = self.queue_path();
        if tracked_line_count(&path)? <= shared::TELEMETRY_QUEUE_LIMIT {
            return Ok(());
        }
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                set_tracked_line_count(&path, 0);
                return Ok(());
            }
            Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
        };
        let mut events = parse_ndjson(&contents);
        if events.len() <= shared::TELEMETRY_QUEUE_LIMIT {
            set_tracked_line_count(&path, events.len());
            return Ok(());
        }
        let start = events.len().saturating_sub(shared::TELEMETRY_QUEUE_LIMIT);
        events.drain(..start);
        write_ndjson_unlocked(&path, &events)
    }
}

fn tracked_line_count(path: &Path) -> Result<usize, String> {
    {
        let counts = TELEMETRY_LINE_COUNTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = counts.get(path) {
            return Ok(*count);
        }
    }
    let count = match fs::read_to_string(path) {
        Ok(contents) => contents.lines().count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    set_tracked_line_count(path, count);
    Ok(count)
}

fn set_tracked_line_count(path: &Path, count: usize) {
    let mut counts = TELEMETRY_LINE_COUNTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    counts.insert(path.to_path_buf(), count);
}

fn append_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("failed to open {}: {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("failed to append {}: {error}", path.display()))
}

fn read_events_unlocked(path: &Path) -> Result<Vec<TelemetryEvent>, String> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    Ok(parse_ndjson(&contents))
}

fn parse_ndjson(contents: &str) -> Vec<TelemetryEvent> {
    contents
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<TelemetryEvent>(trimmed).ok()
            }
        })
        .collect()
}

fn write_ndjson_unlocked(path: &Path, events: &[TelemetryEvent]) -> Result<(), String> {
    let mut output = Vec::new();
    for event in events {
        serde_json::to_writer(&mut output, event)
            .map_err(|error| format!("failed to serialize telemetry event: {error}"))?;
        output.push(b'\n');
    }
    shared::atomic_write(path, &output)?;
    set_tracked_line_count(path, events.len());
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    let result = match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to remove {}: {error}", path.display())),
    };
    if result.is_ok() {
        set_tracked_line_count(path, 0);
    }
    result
}

fn sanitize_log_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character == '\r' || character == '\n' || character == '\t' {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn lock_unpoisoned<T>(lock: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hulk-smash-telemetry-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn events_append_to_log_and_ndjson_queue() {
        let dir = temp_dir("append");
        let store = TelemetryStore::new(&dir);
        store.record_event("app_launch").unwrap();
        store
            .record_event_with_detail("overlay_show", "detail")
            .unwrap();
        let log = fs::read_to_string(store.event_log_path()).unwrap();
        assert_eq!(log.lines().count(), 2);
        assert!(log.contains("app_launch"));
        assert!(log.contains("overlay_show"));
        let events = read_events_unlocked(&store.queue_path()).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].name, "app_launch");
        assert_eq!(events[1].detail.as_deref(), Some("detail"));
        assert_eq!(store.recent_events(1).unwrap().len(), 1);
        assert_eq!(store.pending_count().unwrap(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_cleanup_keeps_latest_events() {
        let dir = temp_dir("bounded");
        let store = TelemetryStore::new(&dir);
        // Temporarily exceed bounds through direct NDJSON/log writes, then
        // record one event to trigger cleanup.
        let mut log = String::new();
        let mut queue = String::new();
        for index in 0..(shared::TELEMETRY_QUEUE_LIMIT + 5) {
            log.push_str(&format!("{index} evt\n"));
            queue.push_str(&format!(
                "{}\n",
                json!({"name": "evt", "timestamp_ms": index})
            ));
        }
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.event_log_path(), log).unwrap();
        fs::write(store.queue_path(), queue).unwrap();
        store.record_event("latest").unwrap();
        let log_lines = fs::read_to_string(store.event_log_path()).unwrap();
        assert_eq!(log_lines.lines().count(), shared::TELEMETRY_EVENT_LOG_LIMIT);
        assert!(log_lines.lines().last().unwrap().ends_with("latest"));
        let queued = read_events_unlocked(&store.queue_path()).unwrap();
        assert_eq!(queued.len(), shared::TELEMETRY_QUEUE_LIMIT);
        assert_eq!(queued.last().unwrap().name, "latest");
        let _ = fs::remove_dir_all(&dir);
    }

    struct FailThenSucceed {
        calls: Mutex<usize>,
        fail_first: bool,
        seen_requests: Mutex<Vec<serde_json::Value>>,
    }

    impl super::super::net::JsonTransport for FailThenSucceed {
        fn send_json(
            &self,
            _method: super::super::net::HttpMethod,
            url: &str,
            body: Option<&serde_json::Value>,
        ) -> Result<super::super::net::JsonResponse, NetError> {
            assert!(url.ends_with(shared::API_TELEMETRY_PATH));
            self.seen_requests
                .lock()
                .unwrap()
                .push(body.unwrap().clone());
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            if self.fail_first && *calls == 1 {
                return Err(NetError::Transport("offline".to_owned()));
            }
            let events = body.unwrap()["events"].as_array().unwrap().len();
            Ok(super::super::net::JsonResponse {
                status: 200,
                body: json!({ "accepted": events }),
            })
        }
    }

    #[test]
    fn failed_upload_keeps_sending_queue_for_retry_and_new_events_stay_active() {
        let dir = temp_dir("upload");
        let store = TelemetryStore::new(&dir);
        store.record_event("one").unwrap();
        store.record_event("two").unwrap();
        let transport = std::sync::Arc::new(FailThenSucceed {
            calls: Mutex::new(0),
            fail_first: true,
            seen_requests: Mutex::new(Vec::new()),
        });
        let api = ApiClient::new("https://api.hulk-smash.invalid", transport.clone());
        let error = store.upload_pending(&api).unwrap_err();
        assert!(matches!(error, TelemetryError::Network(_)));
        assert!(store.sending_path().is_file());
        assert!(!store.queue_path().exists());

        store.record_event("three").unwrap();
        assert!(store.queue_path().is_file());
        assert_eq!(store.pending_count().unwrap(), 3);

        let uploaded = store.upload_pending(&api).unwrap();
        assert_eq!(uploaded.uploaded_events, 3);
        assert_eq!(uploaded.remaining_events, 0);
        assert!(!store.sending_path().exists());
        assert!(!store.queue_path().exists());
        let requests = transport.seen_requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1]["events"][0]["name"], "one");
        assert_eq!(requests[2]["events"][0]["name"], "three");
        let _ = fs::remove_dir_all(&dir);
    }
}
