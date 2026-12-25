//! Device identity, CNG ECDSA P-256 keys, DPAPI-protected local account state,
//! and Hulk-Smash's own account/checkout/reset flow contract.
//!
//! The route and field surface follows `plan.md` section 1.3. The exact
//! state-transition ordering and response semantics are defined by
//! Hulk-Smash's own mock service contract implemented here; no undocumented
//! target behavior is assumed. Device fingerprints use the observed
//! `v2;guid=...;cpu=...;board=...;prod=...;vol=%08x` shape and `device_id` is
//! the lowercase SHA-256 hex digest of that fingerprint.

use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HLOCAL, LocalFree, NTSTATUS, STATUS_SUCCESS};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_ECCPRIVATE_BLOB, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM,
    BCRYPT_FLAGS, BCRYPT_KEY_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptExportKey, BCryptFinalizeKeyPair,
    BCryptGenerateKeyPair, BCryptHash, BCryptImportKeyPair, BCryptOpenAlgorithmProvider,
    BCryptSignHash, BCryptVerifySignature, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    CryptProtectData, CryptUnprotectData,
};

use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::PCWSTR;

use crate::shared;

use super::net::{ApiClient, NetError};

const DEVICE_KEY_MAGIC: &[u8; 8] = b"HULKKEY1";
const CREDENTIALS_MAGIC: &[u8; 8] = b"HULKCRD1";
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
const SHA256_LENGTH: usize = 32;

/// Device fingerprint inputs gathered from Windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFingerprint {
    pub guid: String,
    pub cpu: String,
    pub board: String,
    pub product: String,
    pub volume_serial: u32,
}

impl DeviceFingerprint {
    /// Collects the observed fingerprint inputs. Missing registry values are
    /// represented as empty components rather than aborting identity creation.
    pub fn collect() -> Self {
        let guid = read_hklm_string(
            shared::MACHINE_GUID_REGISTRY_SUBKEY,
            shared::MACHINE_GUID_VALUE_NAME,
        )
        .unwrap_or_default();
        let cpu = read_hklm_string(
            shared::CPU_INFO_REGISTRY_SUBKEY,
            shared::CPU_NAME_VALUE_NAME,
        )
        .unwrap_or_default();
        let board = read_hklm_string(
            shared::BIOS_INFO_REGISTRY_SUBKEY,
            shared::BASEBOARD_PRODUCT_VALUE_NAME,
        )
        .unwrap_or_default();
        let product = read_hklm_string(
            shared::BIOS_INFO_REGISTRY_SUBKEY,
            shared::SYSTEM_PRODUCT_VALUE_NAME,
        )
        .unwrap_or_default();
        let volume_serial = system_volume_serial();
        Self {
            guid,
            cpu,
            board,
            product,
            volume_serial,
        }
    }

    /// Formats the observed `v2;guid=...;cpu=...;board=...;prod=...;vol=%08x`
    /// fingerprint string. Field separators/control characters are folded to
    /// spaces so components cannot inject extra fields.
    pub fn formatted(&self) -> String {
        format!(
            "{};guid={};cpu={};board={};prod={};vol={:08x}",
            shared::DEVICE_FINGERPRINT_PREFIX,
            sanitize_component(&self.guid),
            sanitize_component(&self.cpu),
            sanitize_component(&self.board),
            sanitize_component(&self.product),
            self.volume_serial
        )
    }

    /// Stable device identifier derived from the formatted fingerprint.
    pub fn device_id(&self) -> String {
        sha256_hex(self.formatted().as_bytes())
    }
}

fn sanitize_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character == ';' || character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn system_volume_serial() -> u32 {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let mut root = system_drive.trim_end_matches('\\').to_owned();
    root.push('\\');
    let root_wide = wide_null(&root);
    let mut serial = 0u32;
    unsafe {
        let _ = GetVolumeInformationW(
            PCWSTR(root_wide.as_ptr()),
            None,
            Some(&mut serial),
            None,
            None,
            None,
        );
    }
    serial
}

fn read_hklm_string(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_wide = wide_null(subkey);
    let value_wide = wide_null(value_name);
    let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_SZ.0);
    unsafe {
        let mut size = 0u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_wide.as_ptr()),
            PCWSTR(value_wide.as_ptr()),
            flags,
            None,
            None,
            Some(&mut size),
        );
        if status.0 != 0 || size < 2 {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut size_bytes = (buffer.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_wide.as_ptr()),
            PCWSTR(value_wide.as_ptr()),
            flags,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size_bytes),
        );
        if status.0 != 0 {
            return None;
        }
        let length = (size_bytes as usize / 2).min(buffer.len());
        let end = buffer[..length]
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(length);
        Some(String::from_utf16_lossy(&buffer[..end]))
    }
}

/// ECDSA P-256 device key stored as a DPAPI-protected CNG private blob.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceKey {
    private_blob: Vec<u8>,
    public_blob: Vec<u8>,
}

impl DeviceKey {
    /// Generates a new CNG ECDSA P-256 key pair.
    pub fn generate() -> Result<Self, String> {
        let algorithm = open_algorithm(BCRYPT_ECDSA_P256_ALGORITHM)?;
        let mut key = BCRYPT_KEY_HANDLE(ptr::null_mut());
        let status = unsafe { BCryptGenerateKeyPair(algorithm.0, &mut key, 256, 0) };
        check_nt(status, "BCryptGenerateKeyPair")?;
        let key = KeyHandle(key);
        let status = unsafe { BCryptFinalizeKeyPair(key.0, 0) };
        check_nt(status, "BCryptFinalizeKeyPair")?;
        let public_blob = export_key(algorithm.0, key.0, BCRYPT_ECCPUBLIC_BLOB)?;
        let private_blob = export_key(algorithm.0, key.0, BCRYPT_ECCPRIVATE_BLOB)?;
        Ok(Self {
            private_blob,
            public_blob,
        })
    }

    /// Validates and imports an existing private blob.
    pub fn from_private_blob(private_blob: Vec<u8>) -> Result<Self, String> {
        let algorithm = open_algorithm(BCRYPT_ECDSA_P256_ALGORITHM)?;
        let key = import_key(algorithm.0, BCRYPT_ECCPRIVATE_BLOB, &private_blob)?;
        let public_blob = export_key(algorithm.0, key.0, BCRYPT_ECCPUBLIC_BLOB)?;
        Ok(Self {
            private_blob,
            public_blob,
        })
    }

    pub fn private_blob(&self) -> &[u8] {
        &self.private_blob
    }

    pub fn public_blob(&self) -> &[u8] {
        &self.public_blob
    }

    pub fn public_key_hex(&self) -> String {
        hex_encode(&self.public_blob)
    }

    /// Signs SHA-256(`data`) with CNG ECDSA P-256 and returns the raw
    /// `r || s` signature bytes.
    pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        let hash = sha256(data)?;
        let algorithm = open_algorithm(BCRYPT_ECDSA_P256_ALGORITHM)?;
        let key = import_key(algorithm.0, BCRYPT_ECCPRIVATE_BLOB, &self.private_blob)?;
        let mut length = 0u32;
        let status =
            unsafe { BCryptSignHash(key.0, None, &hash, None, &mut length, BCRYPT_FLAGS(0)) };
        if status.0 < 0 && status.0 != STATUS_BUFFER_TOO_SMALL {
            return Err(format!("BCryptSignHash size failed: {status:?}"));
        }
        if length == 0 {
            return Err("BCryptSignHash returned an empty length".to_owned());
        }
        let mut signature = vec![0u8; length as usize];
        let status = unsafe {
            BCryptSignHash(
                key.0,
                None,
                &hash,
                Some(signature.as_mut_slice()),
                &mut length,
                BCRYPT_FLAGS(0),
            )
        };
        check_nt(status, "BCryptSignHash")?;
        signature.truncate(length as usize);
        Ok(signature)
    }

    pub fn sign_hex(&self, data: &[u8]) -> Result<String, String> {
        Ok(hex_encode(&self.sign(data)?))
    }
}

/// Verifies a raw `r || s` CNG ECDSA P-256 signature over `data`.
pub fn verify_signature(public_blob: &[u8], data: &[u8], signature: &[u8]) -> bool {
    let Ok(hash) = sha256(data) else {
        return false;
    };
    let Ok(algorithm) = open_algorithm(BCRYPT_ECDSA_P256_ALGORITHM) else {
        return false;
    };
    let Ok(key) = import_key(algorithm.0, BCRYPT_ECCPUBLIC_BLOB, public_blob) else {
        return false;
    };
    let status = unsafe { BCryptVerifySignature(key.0, None, &hash, signature, BCRYPT_FLAGS(0)) };
    status.0 >= 0
}

/// Hex-oriented verification helper for mock service and test contracts.
pub fn verify_signature_hex(public_key_hex: &str, data: &[u8], signature_hex: &str) -> bool {
    let Ok(public_blob) = hex_decode(public_key_hex) else {
        return false;
    };
    let Ok(signature) = hex_decode(signature_hex) else {
        return false;
    };
    verify_signature(&public_blob, data, &signature)
}

struct AlgorithmProvider(BCRYPT_ALG_HANDLE);

impl Drop for AlgorithmProvider {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
}

struct KeyHandle(BCRYPT_KEY_HANDLE);

impl Drop for KeyHandle {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = BCryptDestroyKey(self.0);
            }
        }
    }
}

fn open_algorithm(name: PCWSTR) -> Result<AlgorithmProvider, String> {
    let mut handle = BCRYPT_ALG_HANDLE(ptr::null_mut());
    let status = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut handle,
            name,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    check_nt(status, "BCryptOpenAlgorithmProvider")?;
    if handle.0.is_null() {
        return Err("BCryptOpenAlgorithmProvider returned a null handle".to_owned());
    }
    Ok(AlgorithmProvider(handle))
}

fn import_key(
    algorithm: BCRYPT_ALG_HANDLE,
    blob_type: PCWSTR,
    blob: &[u8],
) -> Result<KeyHandle, String> {
    let mut handle = BCRYPT_KEY_HANDLE(ptr::null_mut());
    let status = unsafe { BCryptImportKeyPair(algorithm, None, blob_type, &mut handle, blob, 0) };
    check_nt(status, "BCryptImportKeyPair")?;
    if handle.0.is_null() {
        return Err("BCryptImportKeyPair returned a null handle".to_owned());
    }
    Ok(KeyHandle(handle))
}

fn export_key(
    algorithm: BCRYPT_ALG_HANDLE,
    key: BCRYPT_KEY_HANDLE,
    blob_type: PCWSTR,
) -> Result<Vec<u8>, String> {
    let mut length = 0u32;
    let status = unsafe { BCryptExportKey(key, None, blob_type, None, &mut length, 0) };
    if status.0 < 0 && status.0 != STATUS_BUFFER_TOO_SMALL {
        return Err(format!("BCryptExportKey size failed: {status:?}"));
    }
    if length == 0 {
        return Err("BCryptExportKey returned an empty length".to_owned());
    }
    let mut blob = vec![0u8; length as usize];
    let status = unsafe {
        BCryptExportKey(
            key,
            None,
            blob_type,
            Some(blob.as_mut_slice()),
            &mut length,
            0,
        )
    };
    check_nt(status, "BCryptExportKey")?;
    let _ = algorithm;
    blob.truncate(length as usize);
    Ok(blob)
}

fn check_nt(status: NTSTATUS, operation: &str) -> Result<(), String> {
    if status == STATUS_SUCCESS || status.0 >= 0 {
        Ok(())
    } else {
        Err(format!("{operation} failed with NTSTATUS {:#x}", status.0))
    }
}

/// SHA-256 digest via CNG.
pub fn sha256(data: &[u8]) -> Result<[u8; SHA256_LENGTH], String> {
    let algorithm = open_algorithm(BCRYPT_SHA256_ALGORITHM)?;
    let mut digest = [0u8; SHA256_LENGTH];
    let status = unsafe { BCryptHash(algorithm.0, None, data, &mut digest) };
    check_nt(status, "BCryptHash")?;
    Ok(digest)
}

pub fn sha256_hex(data: &[u8]) -> String {
    sha256(data)
        .map(|digest| hex_encode(&digest))
        .unwrap_or_default()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("hex input has an odd length".to_owned());
    }
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let high = hex_nibble(chunk[0])?;
        let low = hex_nibble(chunk[1])?;
        output.push((high << 4) | low);
    }
    Ok(output)
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("hex input contains a non-hex character".to_owned()),
    }
}

fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| "data is too large for DPAPI".to_owned())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(|error| format!("CryptProtectData failed: {error}"))?;
    let result = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() }
    };
    if !output.pbData.is_null() {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
    }
    Ok(result)
}

fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err("DPAPI blob is empty".to_owned());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| "data is too large for DPAPI".to_owned())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(|error| format!("CryptUnprotectData failed: {error}"))?;
    let result = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() }
    };
    if !output.pbData.is_null() {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
    }
    Ok(result)
}

fn protect_file_blob(magic: &[u8; 8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let encrypted = dpapi_protect(plaintext)?;
    if encrypted.is_empty() {
        return Err("DPAPI produced an empty protected blob".to_owned());
    }
    let mut blob = Vec::with_capacity(magic.len() + encrypted.len());
    blob.extend_from_slice(magic);
    blob.extend_from_slice(&encrypted);
    Ok(blob)
}

fn unprotect_file_blob(magic: &[u8; 8], blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() <= magic.len() || &blob[..magic.len()] != magic {
        return Err("protected file has an invalid header".to_owned());
    }
    dpapi_unprotect(&blob[magic.len()..])
}

/// `device.key` path under the helper data directory.
pub fn device_key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(shared::DEVICE_KEY_FILE_NAME)
}

/// `credentials.dat` path under the helper data directory.
pub fn credentials_path(data_dir: &Path) -> PathBuf {
    data_dir.join(shared::CREDENTIALS_FILE_NAME)
}

/// Loads `device.key` if present, otherwise generates and atomically stores a
/// new DPAPI-protected CNG P-256 key. Corrupt key files are never overwritten.
pub fn load_or_create_device_key(data_dir: &Path) -> Result<DeviceKey, String> {
    if let Some(key) = load_device_key(data_dir)? {
        return Ok(key);
    }
    let key = DeviceKey::generate()?;
    let blob = protect_file_blob(DEVICE_KEY_MAGIC, key.private_blob())?;
    shared::atomic_write(&device_key_path(data_dir), &blob)?;
    Ok(key)
}

pub fn load_device_key(data_dir: &Path) -> Result<Option<DeviceKey>, String> {
    let path = device_key_path(data_dir);
    let blob = match fs::read(&path) {
        Ok(blob) => blob,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let private_blob = unprotect_file_blob(DEVICE_KEY_MAGIC, &blob)?;
    DeviceKey::from_private_blob(private_blob).map(Some)
}

/// Saved account token/account id plus an optional pending browser sign-in
/// session. Serialized as JSON and protected with per-user DPAPI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub app_token: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub pending_session: Option<PendingSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSession {
    pub session_id: String,
    pub poll_token: String,
    #[serde(default)]
    pub browser_url: Option<String>,
}

pub fn load_credentials(data_dir: &Path) -> Result<Option<Credentials>, String> {
    let path = credentials_path(data_dir);
    let blob = match fs::read(&path) {
        Ok(blob) => blob,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let plaintext = unprotect_file_blob(CREDENTIALS_MAGIC, &blob)?;
    if plaintext.is_empty() {
        return Err("credentials file is empty".to_owned());
    }
    serde_json::from_slice(&plaintext)
        .map(Some)
        .map_err(|error| format!("failed to parse credentials: {error}"))
}

pub fn save_credentials(data_dir: &Path, credentials: &Credentials) -> Result<(), String> {
    let plaintext = serde_json::to_vec(credentials)
        .map_err(|error| format!("failed to serialize credentials: {error}"))?;
    let blob = protect_file_blob(CREDENTIALS_MAGIC, &plaintext)?;
    shared::atomic_write(&credentials_path(data_dir), &blob)
}

/// Deletes the local device key and credentials files.
pub fn reset_local_files(data_dir: &Path) -> Result<(), String> {
    let mut first_error = None;
    for path in [credentials_path(data_dir), device_key_path(data_dir)] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(format!("failed to delete {}: {error}", path.display()));
                }
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Typed API contract for Hulk-Smash's own service.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeRequest {
    pub app_token: String,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub challenge_id: String,
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSessionStartRequest {
    pub device_id: String,
    pub public_key: String,
    pub app_version: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSessionStartResponse {
    pub session_id: String,
    pub poll_token: String,
    pub browser_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSessionPollRequest {
    pub session_id: String,
    pub poll_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSessionPollResponse {
    pub status: String,
    #[serde(default)]
    pub app_token: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateSessionRequest {
    pub app_token: String,
    pub challenge_id: String,
    pub signature: String,
    pub device_id: String,
    pub app_version: String,
    pub text_checksum: String,
    pub product_id: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateSessionResponse {
    pub status: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub app_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutLinkRequest {
    pub app_token: String,
    pub challenge_id: String,
    pub signature: String,
    pub device_id: String,
    pub account_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutLinkResponse {
    #[serde(alias = "url", alias = "browser_url")]
    pub checkout_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthOutcome {
    pub result: String,
    pub status: &'static str,
    pub open_url: Option<String>,
    pub detail: Option<String>,
}

impl AuthOutcome {
    fn new(result: &str, open_url: Option<String>) -> Self {
        let result = canonical_result(result);
        Self {
            status: status_for_result(&result),
            result,
            open_url,
            detail: None,
        }
    }

    fn with_status(result: &str, status: &'static str, open_url: Option<String>) -> Self {
        Self {
            result: canonical_result(result),
            status,
            open_url,
            detail: None,
        }
    }

    fn from_failure(failure: AuthFailure) -> Self {
        match failure {
            AuthFailure::Files(detail) => {
                let mut outcome = Self::new(shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE, None);
                outcome.detail = Some(detail);
                outcome
            }
            AuthFailure::Net(error) => {
                let result = match &error {
                    NetError::HttpStatus {
                        message: Some(message),
                        ..
                    } if is_known_result(message) => canonical_result(message),
                    NetError::InvalidResponse(_) => shared::AUTH_RESULT_INVALID_RESPONSE.to_owned(),
                    _ => shared::AUTH_RESULT_NETWORK_ERROR.to_owned(),
                };
                let mut outcome = Self::new(&result, None);
                outcome.detail = Some(error.to_string());
                outcome
            }
            AuthFailure::SignInRequired => Self::new(shared::AUTH_RESULT_SIGN_IN_REQUIRED, None),
        }
    }
}

enum AuthFailure {
    Files(String),
    Net(NetError),
    SignInRequired,
}

impl From<String> for AuthFailure {
    fn from(error: String) -> Self {
        AuthFailure::Files(error)
    }
}

fn canonical_result(value: &str) -> String {
    let trimmed = value.trim();
    if matches!(trimmed, "ready" | "Ready")
        || trimmed == shared::AUTH_RESULT_READY
        || trimmed == shared::STATUS_READY
    {
        shared::AUTH_RESULT_READY.to_owned()
    } else if trimmed == "sign_in_required" || trimmed == shared::AUTH_RESULT_SIGN_IN_REQUIRED {
        shared::AUTH_RESULT_SIGN_IN_REQUIRED.to_owned()
    } else if trimmed == "waiting_for_sign_in" || trimmed == shared::AUTH_RESULT_WAITING_SIGN_IN {
        shared::AUTH_RESULT_WAITING_SIGN_IN.to_owned()
    } else if trimmed == "network_error" || trimmed == shared::AUTH_RESULT_NETWORK_ERROR {
        shared::AUTH_RESULT_NETWORK_ERROR.to_owned()
    } else if trimmed == "payment_required" || trimmed == shared::AUTH_RESULT_PAYMENT_REQUIRED {
        shared::AUTH_RESULT_PAYMENT_REQUIRED.to_owned()
    } else if trimmed == "build_revoked" || trimmed == shared::AUTH_RESULT_BUILD_REVOKED {
        shared::AUTH_RESULT_BUILD_REVOKED.to_owned()
    } else if trimmed == "device_mismatch" || trimmed == shared::AUTH_RESULT_DEVICE_MISMATCH {
        shared::AUTH_RESULT_DEVICE_MISMATCH.to_owned()
    } else if trimmed == "invalid_response" || trimmed == shared::AUTH_RESULT_INVALID_RESPONSE {
        shared::AUTH_RESULT_INVALID_RESPONSE.to_owned()
    } else if trimmed == "invalid_signature" || trimmed == shared::AUTH_RESULT_INVALID_SIGNATURE {
        shared::AUTH_RESULT_INVALID_SIGNATURE.to_owned()
    } else if trimmed == "sign_in_expired"
        || trimmed == shared::AUTH_RESULT_SIGN_IN_EXPIRED
        || trimmed == shared::DEVICE_SESSION_STATUS_EXPIRED
        || trimmed == shared::DEVICE_SESSION_STATUS_CONSUMED
    {
        shared::AUTH_RESULT_SIGN_IN_EXPIRED.to_owned()
    } else if trimmed == "account_files_unavailable"
        || trimmed == shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE
    {
        shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn is_known_result(value: &str) -> bool {
    matches!(
        canonical_result(value).as_str(),
        shared::AUTH_RESULT_READY
            | shared::AUTH_RESULT_SIGN_IN_REQUIRED
            | shared::AUTH_RESULT_WAITING_SIGN_IN
            | shared::AUTH_RESULT_NETWORK_ERROR
            | shared::AUTH_RESULT_PAYMENT_REQUIRED
            | shared::AUTH_RESULT_BUILD_REVOKED
            | shared::AUTH_RESULT_DEVICE_MISMATCH
            | shared::AUTH_RESULT_INVALID_RESPONSE
            | shared::AUTH_RESULT_INVALID_SIGNATURE
            | shared::AUTH_RESULT_SIGN_IN_EXPIRED
            | shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE
    )
}

/// Maps an account/session result string to the tray/overlay status
/// vocabulary.
pub fn status_for_result(result: &str) -> &'static str {
    match canonical_result(result).as_str() {
        shared::AUTH_RESULT_READY => shared::STATUS_READY,
        shared::AUTH_RESULT_SIGN_IN_REQUIRED => shared::STATUS_SIGN_IN_REQUIRED,
        shared::AUTH_RESULT_WAITING_SIGN_IN => shared::STATUS_SIGN_IN_PENDING,
        shared::AUTH_RESULT_NETWORK_ERROR | shared::AUTH_RESULT_INVALID_RESPONSE => {
            shared::STATUS_ACCOUNT_CHECK_UNAVAILABLE
        }
        shared::AUTH_RESULT_PAYMENT_REQUIRED => shared::STATUS_NO_ACTIVE_TIME,
        shared::AUTH_RESULT_BUILD_REVOKED
        | shared::AUTH_RESULT_DEVICE_MISMATCH
        | shared::AUTH_RESULT_INVALID_SIGNATURE => shared::STATUS_ACCESS_PAUSED,
        shared::AUTH_RESULT_SIGN_IN_EXPIRED => shared::STATUS_SIGN_IN_REQUIRED,
        shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE => shared::STATUS_ACCOUNT_FILES_UNAVAILABLE,
        _ => shared::STATUS_ACCOUNT_CHECK_UNAVAILABLE,
    }
}

/// Account/checkout client bound to one data directory and service endpoint.
pub struct AuthService<'a> {
    api: &'a ApiClient,
    data_dir: PathBuf,
    fingerprint: DeviceFingerprint,
    telemetry: Option<super::telemetry::TelemetryStore>,
}

impl<'a> AuthService<'a> {
    pub fn new(api: &'a ApiClient, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            api,
            data_dir: data_dir.into(),
            fingerprint: DeviceFingerprint::collect(),
            telemetry: None,
        }
    }

    pub fn with_fingerprint(
        api: &'a ApiClient,
        data_dir: impl Into<PathBuf>,
        fingerprint: DeviceFingerprint,
    ) -> Self {
        Self {
            api,
            data_dir: data_dir.into(),
            fingerprint,
            telemetry: None,
        }
    }

    /// Attaches a telemetry store for auth_* event recording.
    pub fn with_telemetry(mut self, telemetry: super::telemetry::TelemetryStore) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    fn record_event(&self, event: &str) {
        if let Some(telemetry) = &self.telemetry {
            let _ = telemetry.record_event(event);
        }
    }

    pub fn fingerprint(&self) -> &DeviceFingerprint {
        &self.fingerprint
    }

    pub fn device_id(&self) -> String {
        self.fingerprint.device_id()
    }

    pub fn ensure_device_key(&self) -> Result<DeviceKey, String> {
        load_or_create_device_key(&self.data_dir)
    }

    pub fn load_credentials(&self) -> Result<Option<Credentials>, String> {
        load_credentials(&self.data_dir)
    }

    pub fn save_credentials(&self, credentials: &Credentials) -> Result<(), String> {
        save_credentials(&self.data_dir, credentials)
    }

    /// Request a challenge nonce for a purpose (`sign_in`, `account_check`,
    /// or `checkout`).
    pub fn request_challenge(&self, purpose: &str) -> Result<ChallengeResponse, NetError> {
        self.api.post(
            shared::API_APP_CHALLENGE_PATH,
            &ChallengeRequest {
                app_token: shared::SERVICE_CLIENT_APP_TOKEN.to_owned(),
                purpose: purpose.to_owned(),
            },
        )
    }

    /// Start a browser sign-in device session for the device public key.
    pub fn start_device_session(
        &self,
        key: &DeviceKey,
    ) -> Result<DeviceSessionStartResponse, NetError> {
        self.api.post(
            shared::API_DEVICE_SESSIONS_START_PATH,
            &DeviceSessionStartRequest {
                device_id: self.device_id(),
                public_key: key.public_key_hex(),
                app_version: shared::PACKAGE_VERSION.to_owned(),
                platform: shared::UPDATE_MANIFEST_PLATFORM.to_owned(),
            },
        )
    }

    /// Poll a pending device session.
    pub fn poll_device_session(
        &self,
        session: &PendingSession,
    ) -> Result<DeviceSessionPollResponse, NetError> {
        self.api.post(
            shared::API_DEVICE_SESSIONS_POLL_PATH,
            &DeviceSessionPollRequest {
                session_id: session.session_id.clone(),
                poll_token: session.poll_token.clone(),
            },
        )
    }

    /// Signs the challenge nonce and validates the current session token.
    pub fn validate_session(
        &self,
        app_token: &str,
        challenge: &ChallengeResponse,
        key: &DeviceKey,
    ) -> Result<ValidateSessionResponse, NetError> {
        let signature = key
            .sign_hex(challenge.nonce.as_bytes())
            .map_err(NetError::InvalidResponse)?;
        let text_checksum = sha256_hex(challenge.nonce.as_bytes());
        self.api.post(
            shared::API_APP_VALIDATE_SESSION_PATH,
            &ValidateSessionRequest {
                app_token: app_token.to_owned(),
                challenge_id: challenge.challenge_id.clone(),
                signature,
                device_id: self.device_id(),
                app_version: shared::PACKAGE_VERSION.to_owned(),
                text_checksum,
                product_id: shared::SERVICE_PRODUCT_ID.to_owned(),
                platform: shared::UPDATE_MANIFEST_PLATFORM.to_owned(),
            },
        )
    }

    /// Requests a checkout link after signing a checkout challenge.
    pub fn request_checkout_link(
        &self,
        app_token: &str,
        account_id: &str,
        key: &DeviceKey,
    ) -> Result<CheckoutLinkResponse, NetError> {
        let challenge = self.request_challenge(shared::SERVICE_PURPOSE_CHECKOUT)?;
        let signature = key
            .sign_hex(challenge.nonce.as_bytes())
            .map_err(NetError::InvalidResponse)?;
        self.api.post(
            shared::API_APP_CHECKOUT_LINK_PATH,
            &CheckoutLinkRequest {
                app_token: app_token.to_owned(),
                challenge_id: challenge.challenge_id,
                signature,
                device_id: self.device_id(),
                account_id: account_id.to_owned(),
            },
        )
    }

    /// Begins browser sign-in: starts a device session, persists the pending
    /// session, and returns the browser URL to open.
    pub fn sign_in(&self) -> AuthOutcome {
        match self.sign_in_inner() {
            Ok(outcome) => outcome,
            Err(failure) => AuthOutcome::from_failure(failure),
        }
    }

    fn sign_in_inner(&self) -> Result<AuthOutcome, AuthFailure> {
        let key = self.ensure_device_key()?;
        self.record_event(shared::DIAG_EVENT_AUTH_SIGN_IN);
        let session = self.start_device_session(&key).map_err(AuthFailure::Net)?;
        self.record_event(shared::DIAG_EVENT_AUTH_SESSION_START);
        let mut credentials = self.load_credentials()?.unwrap_or_default();
        credentials.device_id = Some(self.device_id());
        credentials.pending_session = Some(PendingSession {
            session_id: session.session_id,
            poll_token: session.poll_token,
            browser_url: Some(session.browser_url.clone()),
        });
        self.save_credentials(&credentials)?;
        Ok(AuthOutcome::new(
            shared::AUTH_RESULT_WAITING_SIGN_IN,
            Some(session.browser_url),
        ))
    }

    /// Checks account state. A pending browser session is polled first;
    /// otherwise the stored app token is validated with a signed challenge.
    pub fn check_account(&self) -> AuthOutcome {
        match self.check_account_inner() {
            Ok(outcome) => outcome,
            Err(failure) => AuthOutcome::from_failure(failure),
        }
    }

    fn check_account_inner(&self) -> Result<AuthOutcome, AuthFailure> {
        let key = self.ensure_device_key()?;
        let mut credentials = self.load_credentials()?.unwrap_or_default();
        self.record_event(shared::DIAG_EVENT_AUTH_CHECK);

        if let Some(pending) = credentials.pending_session.clone() {
            let polled = self
                .poll_device_session(&pending)
                .map_err(AuthFailure::Net)?;
            self.record_event(shared::DIAG_EVENT_AUTH_SESSION_POLL);
            let result = canonical_result(&polled.status);
            match result.as_str() {
                shared::AUTH_RESULT_READY => {
                    credentials.app_token = polled.app_token.or(credentials.app_token);
                    credentials.account_id = polled.account_id.or(credentials.account_id);
                    credentials.pending_session = None;
                    self.save_credentials(&credentials)?;
                    return Ok(AuthOutcome::new(shared::AUTH_RESULT_READY, None));
                }
                shared::AUTH_RESULT_WAITING_SIGN_IN => {
                    return Ok(AuthOutcome::new(
                        shared::AUTH_RESULT_WAITING_SIGN_IN,
                        pending.browser_url,
                    ));
                }
                shared::AUTH_RESULT_SIGN_IN_EXPIRED => {
                    credentials.pending_session = None;
                    self.save_credentials(&credentials)?;
                    return Ok(AuthOutcome::new(shared::AUTH_RESULT_SIGN_IN_EXPIRED, None));
                }
                _ => {
                    return Ok(AuthOutcome::new(&result, None));
                }
            }
        }

        if let Some(app_token) = credentials.app_token.clone() {
            let challenge = self
                .request_challenge(shared::SERVICE_PURPOSE_ACCOUNT_CHECK)
                .map_err(AuthFailure::Net)?;
            self.record_event(shared::DIAG_EVENT_AUTH_CHALLENGE);
            let validated = self
                .validate_session(&app_token, &challenge, &key)
                .map_err(AuthFailure::Net)?;
            self.record_event(shared::DIAG_EVENT_AUTH_VALIDATE);
            let result = canonical_result(&validated.status);
            if result == shared::AUTH_RESULT_DEVICE_MISMATCH {
                self.record_event(shared::DIAG_EVENT_DEVICE_MISMATCH);
            }
            if result == shared::AUTH_RESULT_READY {
                if let Some(token) = validated.app_token {
                    credentials.app_token = Some(token);
                }
                if let Some(account_id) = validated.account_id {
                    credentials.account_id = Some(account_id);
                }
                credentials.device_id = Some(self.device_id());
                self.save_credentials(&credentials)?;
                return Ok(AuthOutcome::new(shared::AUTH_RESULT_READY, None));
            }
            if matches!(
                result.as_str(),
                shared::AUTH_RESULT_SIGN_IN_REQUIRED | shared::AUTH_RESULT_SIGN_IN_EXPIRED
            ) {
                credentials.app_token = None;
                credentials.pending_session = None;
                self.save_credentials(&credentials)?;
            }
            return Ok(AuthOutcome::new(&result, None));
        }

        Err(AuthFailure::SignInRequired)
    }

    /// Requests a checkout link for the signed-in account.
    pub fn add_time(&self) -> AuthOutcome {
        match self.add_time_inner() {
            Ok(outcome) => outcome,
            Err(failure) => {
                let mut outcome = AuthOutcome::from_failure(failure);
                if outcome.result != shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE
                    && outcome.result != shared::AUTH_RESULT_SIGN_IN_REQUIRED
                {
                    outcome.result = shared::AUTH_RESULT_NETWORK_ERROR.to_owned();
                    outcome.status = shared::STATUS_CHECKOUT_UNAVAILABLE;
                }
                outcome
            }
        }
    }

    fn add_time_inner(&self) -> Result<AuthOutcome, AuthFailure> {
        let key = self.ensure_device_key()?;
        let credentials = self.load_credentials()?.unwrap_or_default();
        let Some(app_token) = credentials.app_token else {
            return Err(AuthFailure::SignInRequired);
        };
        let Some(account_id) = credentials.account_id else {
            return Err(AuthFailure::SignInRequired);
        };
        let checkout = self
            .request_checkout_link(&app_token, &account_id, &key)
            .map_err(AuthFailure::Net)?;
        self.record_event(shared::DIAG_EVENT_AUTH_ADD_TIME);
        self.record_event(shared::DIAG_EVENT_AUTH_CHECKOUT);
        Ok(AuthOutcome::new(
            shared::AUTH_RESULT_READY,
            Some(checkout.checkout_url),
        ))
    }

    /// Deletes the local device key and credentials and returns to the
    /// signed-out state.
    pub fn reset_local_account(&self) -> AuthOutcome {
        match reset_local_files(&self.data_dir) {
            Ok(()) => {
                self.record_event(shared::DIAG_EVENT_AUTH_RESET);
                AuthOutcome::with_status(
                    shared::AUTH_RESULT_SIGN_IN_REQUIRED,
                    shared::STATUS_SIGN_IN_REQUIRED,
                    None,
                )
            }
            Err(detail) => {
                let mut outcome =
                    AuthOutcome::new(shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE, None);
                outcome.detail = Some(detail);
                outcome
            }
        }
    }
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::helper::net::{HttpMethod, JsonResponse, JsonTransport};

    type Responder =
        Box<dyn Fn(HttpMethod, &str, Option<&serde_json::Value>) -> JsonResponse + Send + Sync>;

    struct RecordingTransport {
        requests: Mutex<Vec<(HttpMethod, String, Option<serde_json::Value>)>>,
        responder: Responder,
    }

    impl JsonTransport for RecordingTransport {
        fn send_json(
            &self,
            method: HttpMethod,
            url: &str,
            body: Option<&serde_json::Value>,
        ) -> Result<JsonResponse, NetError> {
            self.requests
                .lock()
                .unwrap()
                .push((method, url.to_owned(), body.cloned()));
            Ok((self.responder)(method, url, body))
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hulk-smash-auth-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fingerprint() -> DeviceFingerprint {
        DeviceFingerprint {
            guid: "guid-1".to_owned(),
            cpu: "CPU".to_owned(),
            board: "Board".to_owned(),
            product: "Product".to_owned(),
            volume_serial: 0x1234_abcd,
        }
    }

    #[test]
    fn fingerprint_format_and_id_are_stable() {
        let fp = fingerprint();
        assert_eq!(
            fp.formatted(),
            "v2;guid=guid-1;cpu=CPU;board=Board;prod=Product;vol=1234abcd"
        );
        assert_eq!(fp.device_id().len(), 64);
        assert_eq!(fp.device_id(), fp.device_id());
        assert_ne!(fp.device_id(), DeviceFingerprint::collect().device_id());
    }

    #[test]
    fn fingerprint_sanitizes_separators_and_controls() {
        let fp = DeviceFingerprint {
            guid: "a;b".to_owned(),
            cpu: "x\r\ny".to_owned(),
            board: " board ".to_owned(),
            product: "prod".to_owned(),
            volume_serial: 1,
        };
        let formatted = fp.formatted();
        assert_eq!(
            formatted,
            "v2;guid=a b;cpu=x  y;board=board;prod=prod;vol=00000001"
        );
    }

    #[test]
    fn cng_p256_signs_and_verifies_roundtrip() {
        let key = DeviceKey::generate().expect("generate P-256 key");
        let signature = key.sign(b"challenge nonce").expect("sign");
        assert!(!signature.is_empty());
        let public = key.public_blob();
        assert!(verify_signature(public, b"challenge nonce", &signature));
        assert!(verify_signature_hex(
            &key.public_key_hex(),
            b"challenge nonce",
            &hex_encode(&signature)
        ));
        assert!(!verify_signature(public, b"other nonce", &signature));
        assert!(!verify_signature(public, b"challenge nonce", &[0u8; 64]));
    }

    #[test]
    fn device_key_roundtrips_through_dpapi_file() {
        let dir = temp_dir("key");
        let first = load_or_create_device_key(&dir).expect("create key");
        assert!(device_key_path(&dir).is_file());
        let raw = fs::read(device_key_path(&dir)).unwrap();
        assert!(raw.starts_with(DEVICE_KEY_MAGIC));
        assert!(
            !raw.windows(first.private_blob().len())
                .any(|w| w == first.private_blob())
        );
        let second = load_or_create_device_key(&dir).expect("reload key");
        assert_eq!(first.public_key_hex(), second.public_key_hex());
        assert_eq!(first.private_blob(), second.private_blob());

        // Tampered key file is reported and never overwritten by a new key.
        let mut corrupted = raw.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0xff;
        fs::write(device_key_path(&dir), &corrupted).unwrap();
        assert!(load_or_create_device_key(&dir).is_err());
        assert_eq!(fs::read(device_key_path(&dir)).unwrap(), corrupted);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn credentials_are_dpapi_protected_and_atomic() {
        let dir = temp_dir("creds");
        let credentials = Credentials {
            app_token: Some("token".to_owned()),
            account_id: Some("account".to_owned()),
            device_id: Some("device".to_owned()),
            pending_session: None,
        };
        save_credentials(&dir, &credentials).expect("save credentials");
        let raw = fs::read(credentials_path(&dir)).unwrap();
        assert!(raw.starts_with(CREDENTIALS_MAGIC));
        assert!(!raw.windows(b"token".len()).any(|w| w == b"token"));
        let loaded = load_credentials(&dir).expect("load").expect("present");
        assert_eq!(loaded, credentials);
        let files: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].file_name().to_string_lossy().ends_with(".dat"));
        assert!(!files[0].file_name().to_string_lossy().contains(".tmp"));

        // Replacing credentials atomically leaves a readable file.
        let mut updated = credentials.clone();
        updated.account_id = Some("account-2".to_owned());
        save_credentials(&dir, &updated).expect("replace credentials");
        assert_eq!(load_credentials(&dir).unwrap().unwrap(), updated);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_credentials_are_reported() {
        let dir = temp_dir("bad-creds");
        fs::write(credentials_path(&dir), b"not a dpapi file").unwrap();
        assert!(load_credentials(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_deletes_key_and_credentials_and_tolerates_missing() {
        let dir = temp_dir("reset");
        let _ = load_or_create_device_key(&dir).unwrap();
        save_credentials(&dir, &Credentials::default()).unwrap();
        assert!(device_key_path(&dir).is_file());
        assert!(credentials_path(&dir).is_file());
        reset_local_files(&dir).expect("reset");
        assert!(!device_key_path(&dir).exists());
        assert!(!credentials_path(&dir).exists());
        reset_local_files(&dir).expect("reset is idempotent");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sign_in_check_account_checkout_flow_uses_own_contract() {
        let dir = temp_dir("flow");
        let fp = fingerprint();
        let key_placeholder = load_or_create_device_key(&dir).unwrap();
        let public_key = key_placeholder.public_key_hex();
        let device_id = fp.device_id();
        let nonce = "nonce-1";
        let saw_checkout = Arc::new(AtomicBool::new(false));
        let saw_checkout_for_responder = saw_checkout.clone();
        let transport = Arc::new(RecordingTransport {
            requests: Mutex::new(Vec::new()),
            responder: Box::new(move |_method, url, body| {
                if url.ends_with(shared::API_DEVICE_SESSIONS_START_PATH) {
                    let body = body.unwrap();
                    assert_eq!(body["device_id"], device_id);
                    assert_eq!(body["public_key"], public_key);
                    assert_eq!(body["platform"], "windows");
                    JsonResponse {
                        status: 200,
                        body: json!({
                            "session_id": "session-1",
                            "poll_token": "poll-1",
                            "browser_url": "https://assistant.hulk-smash.invalid/sign-in"
                        }),
                    }
                } else if url.ends_with(shared::API_DEVICE_SESSIONS_POLL_PATH) {
                    assert_eq!(body.unwrap()["session_id"], "session-1");
                    JsonResponse {
                        status: 200,
                        body: json!({
                            "status": "ready",
                            "app_token": "app-token-1",
                            "account_id": "account-1"
                        }),
                    }
                } else if url.ends_with(shared::API_APP_CHALLENGE_PATH) {
                    let purpose = body.unwrap()["purpose"].as_str().unwrap().to_owned();
                    JsonResponse {
                        status: 200,
                        body: json!({
                            "challenge_id": format!("challenge-{purpose}"),
                            "nonce": nonce
                        }),
                    }
                } else if url.ends_with(shared::API_APP_VALIDATE_SESSION_PATH) {
                    let body = body.unwrap();
                    assert_eq!(body["app_token"], "app-token-1");
                    assert_eq!(body["device_id"], device_id);
                    assert_eq!(body["platform"], "windows");
                    assert_eq!(body["product_id"], "hulk-smash");
                    assert_eq!(body["app_version"], shared::PACKAGE_VERSION);
                    assert!(verify_signature_hex(
                        &public_key,
                        nonce.as_bytes(),
                        body["signature"].as_str().unwrap()
                    ));
                    assert_eq!(body["text_checksum"], sha256_hex(nonce.as_bytes()));
                    JsonResponse {
                        status: 200,
                        body: json!({ "status": "ready", "account_id": "account-1" }),
                    }
                } else if url.ends_with(shared::API_APP_CHECKOUT_LINK_PATH) {
                    saw_checkout_for_responder.store(true, Ordering::SeqCst);
                    let body = body.unwrap();
                    assert_eq!(body["app_token"], "app-token-1");
                    assert_eq!(body["account_id"], "account-1");
                    assert_eq!(body["device_id"], device_id);
                    assert!(verify_signature_hex(
                        &public_key,
                        nonce.as_bytes(),
                        body["signature"].as_str().unwrap()
                    ));
                    JsonResponse {
                        status: 200,
                        body: json!({ "checkout_url": "https://assistant.hulk-smash.invalid/checkout" }),
                    }
                } else {
                    panic!("unexpected URL {url}");
                }
            }),
        });
        let api = ApiClient::new("https://api.hulk-smash.invalid", transport.clone());
        let service = AuthService::with_fingerprint(&api, &dir, fp);

        let sign_in = service.sign_in();
        assert_eq!(sign_in.result, shared::AUTH_RESULT_WAITING_SIGN_IN);
        assert_eq!(sign_in.status, shared::STATUS_SIGN_IN_PENDING);
        assert_eq!(
            sign_in.open_url.as_deref(),
            Some("https://assistant.hulk-smash.invalid/sign-in")
        );
        assert!(credentials_path(&dir).is_file());

        let checked = service.check_account();
        assert_eq!(checked.result, shared::AUTH_RESULT_READY);
        assert_eq!(checked.status, shared::STATUS_READY);
        let credentials = load_credentials(&dir).unwrap().unwrap();
        assert_eq!(credentials.app_token.as_deref(), Some("app-token-1"));
        assert_eq!(credentials.account_id.as_deref(), Some("account-1"));
        assert!(credentials.pending_session.is_none());

        let checked_again = service.check_account();
        assert_eq!(checked_again.result, shared::AUTH_RESULT_READY);
        assert!(!saw_checkout.load(Ordering::SeqCst));

        let checkout = service.add_time();
        assert!(saw_checkout.load(Ordering::SeqCst));
        assert_eq!(checkout.result, shared::AUTH_RESULT_READY);
        assert_eq!(
            checkout.open_url.as_deref(),
            Some("https://assistant.hulk-smash.invalid/checkout")
        );

        let reset = service.reset_local_account();
        assert_eq!(reset.status, shared::STATUS_SIGN_IN_REQUIRED);
        assert!(!device_key_path(&dir).exists());
        assert!(!credentials_path(&dir).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_mapping_matches_status_vocabulary() {
        assert_eq!(
            status_for_result(shared::AUTH_RESULT_NETWORK_ERROR),
            shared::STATUS_ACCOUNT_CHECK_UNAVAILABLE
        );
        assert_eq!(
            status_for_result(shared::AUTH_RESULT_PAYMENT_REQUIRED),
            shared::STATUS_NO_ACTIVE_TIME
        );
        assert_eq!(
            status_for_result(shared::AUTH_RESULT_BUILD_REVOKED),
            shared::STATUS_ACCESS_PAUSED
        );
        assert_eq!(
            status_for_result(shared::AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE),
            shared::STATUS_ACCOUNT_FILES_UNAVAILABLE
        );
    }
}
