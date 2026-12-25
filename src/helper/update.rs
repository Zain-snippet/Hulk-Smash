//! Update manifest query, semantic version comparison, and force/optional
//! handling for Hulk-Smash's own service.
//!
//! The manifest contract is owned by Hulk-Smash: a JSON object with `version`,
//! `force`, optional `download_url`, optional `sha256`, and optional `notes`.
//! The exact download/apply mechanics were not statically established
//! (`plan.md` section 1.5), so [`apply_update`] is an explicitly documented
//! stub that records the attempt and returns
//! [`UpdateApplyError::NotStaticallyEstablished`].

use std::cmp::Ordering;
use std::env;
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use crate::shared;

use super::auth;
use super::net::{ApiClient, NetError, url_encode};
use super::telemetry::TelemetryStore;

/// Update manifest returned by `/api/update/manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default, deserialize_with = "deserialize_force")]
    pub force: bool,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

/// Accepts boolean, numeric, or observed `force=1`/`force=0` string markers.
fn deserialize_force<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::Bool(flag) => Ok(flag),
        serde_json::Value::Number(number) => Ok(number.as_i64().unwrap_or(0) != 0),
        serde_json::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | shared::UPDATE_FORCE_TRUE => Ok(true),
            "0" | "false" | "no" | "" | shared::UPDATE_FORCE_FALSE => Ok(false),
            other => Err(de::Error::custom(format!("invalid force marker: {other}"))),
        },
        _ => Err(de::Error::custom("invalid force marker type")),
    }
}

/// Result of comparing the current package version with a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDecision {
    UpToDate,
    Optional(UpdateManifest),
    Forced(UpdateManifest),
}

impl UpdateDecision {
    pub fn is_update_available(&self) -> bool {
        !matches!(self, UpdateDecision::UpToDate)
    }

    pub fn is_forced(&self) -> bool {
        matches!(self, UpdateDecision::Forced(_))
    }

    pub fn manifest(&self) -> Option<&UpdateManifest> {
        match self {
            UpdateDecision::UpToDate => None,
            UpdateDecision::Optional(manifest) | UpdateDecision::Forced(manifest) => Some(manifest),
        }
    }
}

/// Errors from checking the update manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Network(NetError),
    InvalidVersion(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Network(error) => write!(formatter, "{error}"),
            UpdateError::InvalidVersion(detail) => write!(formatter, "invalid version: {detail}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<NetError> for UpdateError {
    fn from(error: NetError) -> Self {
        UpdateError::Network(error)
    }
}

/// Builds the manifest request path including `platform=windows&version=...`.
pub fn manifest_path(version: &str) -> String {
    format!(
        "{}?platform={}&version={}",
        shared::API_UPDATE_MANIFEST_PATH,
        url_encode(shared::UPDATE_MANIFEST_PLATFORM),
        url_encode(version)
    )
}

/// Parses dot-separated numeric release versions (`1`, `1.2`, `1.2.3`, ...).
pub fn parse_version(version: &str) -> Result<Vec<u64>, String> {
    let trimmed = version.trim();
    let trimmed = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if trimmed.is_empty() {
        return Err("version is empty".to_owned());
    }
    let mut parts = Vec::new();
    for segment in trimmed.split('.') {
        if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("invalid version segment in {version:?}"));
        }
        parts.push(
            segment
                .parse::<u64>()
                .map_err(|_| format!("version segment overflows in {version:?}"))?,
        );
    }
    Ok(parts)
}

/// Compares two dotted numeric versions, treating missing trailing segments as
/// zero (`1.2` equals `1.2.0`).
pub fn compare_versions(left: &str, right: &str) -> Result<Ordering, String> {
    let mut left_parts = parse_version(left)?;
    let mut right_parts = parse_version(right)?;
    let length = left_parts.len().max(right_parts.len());
    left_parts.resize(length, 0);
    right_parts.resize(length, 0);
    Ok(left_parts.cmp(&right_parts))
}

pub fn is_update_available(current_version: &str, latest_version: &str) -> Result<bool, String> {
    Ok(compare_versions(current_version, latest_version)? == Ordering::Less)
}

/// Applies force/optional rules to a fetched manifest.
pub fn evaluate_manifest(
    current_version: &str,
    manifest: UpdateManifest,
) -> Result<UpdateDecision, String> {
    if is_update_available(current_version, &manifest.version)? {
        if manifest.force {
            Ok(UpdateDecision::Forced(manifest))
        } else {
            Ok(UpdateDecision::Optional(manifest))
        }
    } else {
        Ok(UpdateDecision::UpToDate)
    }
}

/// Queries the manifest and records update telemetry events when available.
pub fn check_for_update(
    api: &ApiClient,
    current_version: &str,
    telemetry: Option<&TelemetryStore>,
) -> Result<UpdateDecision, UpdateError> {
    if let Some(store) = telemetry {
        let _ = store.record_event(shared::DIAG_EVENT_UPDATE_CHECK);
    }
    let path = manifest_path(current_version);
    let manifest: UpdateManifest = api.get(&path)?;
    let decision =
        evaluate_manifest(current_version, manifest).map_err(UpdateError::InvalidVersion)?;
    if let Some(store) = telemetry {
        if decision.is_update_available() {
            let _ = store.record_event(shared::DIAG_EVENT_UPDATE_AVAILABLE);
        }
        if decision.is_forced() {
            let _ = store.record_event(shared::DIAG_EVENT_UPDATE_FORCED);
        }
    }
    Ok(decision)
}

/// UI branch boundary for optional/forced update decisions.
pub trait UpdatePresenter {
    /// Shows the optional update prompt and returns whether the user accepted.
    fn offer_optional(&mut self, manifest: &UpdateManifest) -> bool;
    /// Notifies the user that an update is required.
    fn require_forced(&mut self, manifest: &UpdateManifest);
}

/// Branch selected for a decision after consulting the presenter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    None,
    OptionalDismissed,
    OptionalAccepted(UpdateManifest),
    Forced(UpdateManifest),
}

/// Runs the force/optional UI branch. Download/apply remains isolated behind
/// [`apply_update`].
pub fn handle_update_decision(
    decision: UpdateDecision,
    presenter: &mut dyn UpdatePresenter,
) -> UpdateAction {
    match decision {
        UpdateDecision::UpToDate => UpdateAction::None,
        UpdateDecision::Optional(manifest) => {
            if presenter.offer_optional(&manifest) {
                UpdateAction::OptionalAccepted(manifest)
            } else {
                UpdateAction::OptionalDismissed
            }
        }
        UpdateDecision::Forced(manifest) => {
            presenter.require_forced(&manifest);
            UpdateAction::Forced(manifest)
        }
    }
}

/// Errors from applying an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateApplyError {
    Io(String),
    VerificationFailed,
    SpawnFailed(i32),
}

impl fmt::Display for UpdateApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateApplyError::Io(msg) => write!(formatter, "IO error: {msg}"),
            UpdateApplyError::VerificationFailed => {
                write!(formatter, "SHA-256 verification failed")
            }
            UpdateApplyError::SpawnFailed(code) => {
                write!(
                    formatter,
                    "Failed to launch update helper (exit code {code})"
                )
            }
        }
    }
}

impl std::error::Error for UpdateApplyError {}

/// Maximum update download size (100 MiB).
const MAX_DOWNLOAD_SIZE: usize = 100 * 1024 * 1024;

/// Computes the SHA-256 hex digest of a file using Windows CNG.
fn sha256_file_hex(path: &Path) -> Result<String, UpdateApplyError> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(|e| UpdateApplyError::Io(e.to_string()))?
        .read_to_end(&mut data)
        .map_err(|e| UpdateApplyError::Io(e.to_string()))?;
    Ok(auth::sha256_hex(&data))
}

/// Downloads the new `hulk-setup.exe` over HTTPS, verifies its SHA-256 hash
/// when the manifest provides one, writes it atomically to `%TEMP%`, spawns it
/// with `/quiet`, and cleans up the temporary file on failure.
///
/// The caller is responsible for exiting the helper process after a successful
/// spawn so the installed update can take over.
pub fn apply_update(
    manifest: &UpdateManifest,
    telemetry: Option<&TelemetryStore>,
) -> Result<(), UpdateApplyError> {
    if let Some(store) = telemetry {
        let _ = store.record_event(shared::DIAG_EVENT_UPDATE_DOWNLOAD_START);
    }

    let temp_dir = env::var("TEMP").map_err(|e| UpdateApplyError::Io(e.to_string()))?;
    let tmp_path = Path::new(&temp_dir).join("hulk-setup.exe.tmp");
    let final_path = Path::new(&temp_dir).join("hulk-setup.exe");

    // Remove any leftover temp files from a previous failed attempt.
    let _ = std::fs::remove_file(&tmp_path);
    let _ = std::fs::remove_file(&final_path);

    let download_url = manifest
        .download_url
        .as_deref()
        .ok_or_else(|| UpdateApplyError::Io("manifest has no download_url".to_owned()))?;

    // Download the binary over HTTPS with a bounded size.
    let client = ApiClient::production();
    let bytes = client
        .download_bytes(download_url, MAX_DOWNLOAD_SIZE)
        .map_err(|e| UpdateApplyError::Io(e.to_string()))?;

    // Write to a temporary file first (atomic staging).
    {
        let mut file = File::create(&tmp_path).map_err(|e| UpdateApplyError::Io(e.to_string()))?;
        file.write_all(&bytes)
            .map_err(|e| UpdateApplyError::Io(e.to_string()))?;
        file.sync_all()
            .map_err(|e| UpdateApplyError::Io(e.to_string()))?;
    }

    // Verify SHA-256 when the manifest supplies it.
    if let Some(expected_hash) = &manifest.sha256 {
        let actual_hash = sha256_file_hex(&tmp_path)?;
        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
            let _ = std::fs::remove_file(&tmp_path);
            if let Some(store) = telemetry {
                let _ = store.record_event(shared::DIAG_EVENT_UPDATE_FAILURE);
            }
            return Err(UpdateApplyError::VerificationFailed);
        }
    }

    // Rename temp file to final name.
    std::fs::rename(&tmp_path, &final_path).map_err(|e| UpdateApplyError::Io(e.to_string()))?;

    // Spawn the update helper with /quiet (silent install).
    let status = Command::new(&final_path)
        .arg(shared::SWITCH_QUIET)
        .status()
        .map_err(|e| UpdateApplyError::Io(e.to_string()))?;

    if !status.success() {
        let _ = std::fs::remove_file(&final_path);
        if let Some(store) = telemetry {
            let _ = store.record_event(shared::DIAG_EVENT_UPDATE_FAILURE);
        }
        return Err(UpdateApplyError::SpawnFailed(status.code().unwrap_or(-1)));
    }

    if let Some(store) = telemetry {
        let _ = store.record_event(shared::DIAG_EVENT_UPDATE_INSTALL_SUCCESS);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct RecordingPresenter {
        optional_answer: bool,
        offered: Vec<String>,
        forced: Vec<String>,
    }

    impl UpdatePresenter for RecordingPresenter {
        fn offer_optional(&mut self, manifest: &UpdateManifest) -> bool {
            self.offered.push(manifest.version.clone());
            self.optional_answer
        }

        fn require_forced(&mut self, manifest: &UpdateManifest) {
            self.forced.push(manifest.version.clone());
        }
    }

    #[test]
    fn version_comparison_handles_padding_and_rejects_bad_shapes() {
        assert_eq!(compare_versions("0.1.0", "0.1.0").unwrap(), Ordering::Equal);
        assert_eq!(compare_versions("0.1", "0.1.0").unwrap(), Ordering::Equal);
        assert_eq!(compare_versions("0.1.9", "0.2.0").unwrap(), Ordering::Less);
        assert_eq!(
            compare_versions("1.10.0", "1.9.9").unwrap(),
            Ordering::Greater
        );
        assert!(is_update_available("0.1.0", "0.1.1").unwrap());
        assert!(!is_update_available("0.1.0", "0.1.0").unwrap());
        assert!(!is_update_available("0.2.0", "0.1.9").unwrap());
        assert!(parse_version("1..2").is_err());
        assert!(parse_version("1.2-beta").is_err());
        assert!(parse_version("").is_err());
    }

    #[test]
    fn force_markers_accept_observed_and_json_forms() {
        let bool_manifest: UpdateManifest =
            serde_json::from_value(json!({"version": "0.2.0", "force": true})).unwrap();
        assert!(bool_manifest.force);
        let one_manifest: UpdateManifest =
            serde_json::from_value(json!({"version": "0.2.0", "force": 1})).unwrap();
        assert!(one_manifest.force);
        let marker_manifest: UpdateManifest =
            serde_json::from_value(json!({"version": "0.2.0", "force": "force=1"})).unwrap();
        assert!(marker_manifest.force);
        let zero_manifest: UpdateManifest =
            serde_json::from_value(json!({"version": "0.2.0", "force": "force=0"})).unwrap();
        assert!(!zero_manifest.force);
        assert!(
            serde_json::from_value::<UpdateManifest>(json!({"version": "0.2.0", "force": "maybe"}))
                .is_err()
        );
    }

    #[test]
    fn evaluate_manifest_selects_optional_forced_or_up_to_date() {
        let manifest = |force| UpdateManifest {
            version: "0.2.0".to_owned(),
            force,
            download_url: None,
            sha256: None,
            notes: None,
        };
        assert_eq!(
            evaluate_manifest("0.1.0", manifest(false)).unwrap(),
            UpdateDecision::Optional(manifest(false))
        );
        assert_eq!(
            evaluate_manifest("0.1.0", manifest(true)).unwrap(),
            UpdateDecision::Forced(manifest(true))
        );
        assert_eq!(
            evaluate_manifest("0.2.0", manifest(true)).unwrap(),
            UpdateDecision::UpToDate
        );
    }

    #[test]
    fn manifest_path_encodes_platform_and_package_version() {
        assert_eq!(
            manifest_path("0.1.0"),
            "/api/update/manifest?platform=windows&version=0.1.0"
        );
        assert_eq!(
            manifest_path("1.0.0+x"),
            "/api/update/manifest?platform=windows&version=1.0.0%2Bx"
        );
    }

    #[test]
    fn optional_and_forced_branches_invoke_correct_prompt() {
        let manifest = UpdateManifest {
            version: "9.9.9".to_owned(),
            force: true,
            download_url: None,
            sha256: None,
            notes: None,
        };
        let mut forced_presenter = RecordingPresenter {
            optional_answer: false,
            offered: Vec::new(),
            forced: Vec::new(),
        };
        let action = handle_update_decision(
            UpdateDecision::Forced(manifest.clone()),
            &mut forced_presenter,
        );
        assert_eq!(action, UpdateAction::Forced(manifest.clone()));
        assert_eq!(forced_presenter.forced, vec!["9.9.9"]);
        assert!(forced_presenter.offered.is_empty());

        let mut optional_presenter = RecordingPresenter {
            optional_answer: true,
            offered: Vec::new(),
            forced: Vec::new(),
        };
        let action = handle_update_decision(
            UpdateDecision::Optional(manifest.clone()),
            &mut optional_presenter,
        );
        assert_eq!(action, UpdateAction::OptionalAccepted(manifest.clone()));
        assert_eq!(optional_presenter.offered, vec!["9.9.9"]);
        assert!(optional_presenter.forced.is_empty());

        let action = apply_update(&manifest, None);
        assert!(matches!(
            action,
            Err(UpdateApplyError::Io(_)) | Err(UpdateApplyError::SpawnFailed(_))
        ));
    }
}
