//! Central Hulk-Smash configuration, Windows host boundary, and shared
//! uninstall routine.
//!
//! Every Hulk-Smash-specific runtime name, path component, registry location,
//! resource ID, switch, hotkey, and backend endpoint lives here. Setup and the
//! helper both go through the same stop/uninstall implementation.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::slice;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
    ERROR_SUCCESS_REBOOT_INITIATED, ERROR_SUCCESS_REBOOT_REQUIRED, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{
    FindResourceW, LoadResource, LockResource, SizeofResource,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegDeleteValueW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MessageBoxW,
    PostMessageW, SW_SHOWNORMAL,
};
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

/// Product and display name owned by Hulk-Smash.
pub const PRODUCT_NAME: &str = "Hulk-Smash";

/// The package version. `Cargo.toml` is the only version source.
pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Setup and helper executable names.
pub const SETUP_EXE_NAME: &str = "hulk-setup.exe";
pub const HELPER_EXE_NAME: &str = "hulk-helper.exe";

/// Opaque WebView2 loader deployed beside the helper and loaded from there.
pub const WEBVIEW2_LOADER_FILE_NAME: &str = "WebView2Loader.dll";

/// WebView2 loader exports loaded dynamically from the deployed loader DLL.
pub const WEBVIEW2_LOADER_EXPORT_VERSION: &str = "GetAvailableCoreWebView2BrowserVersionString";
pub const WEBVIEW2_LOADER_EXPORT_CREATE_ENVIRONMENT: &str =
    "CreateCoreWebView2EnvironmentWithOptions";

/// WebView2 browser profile directory under the Hulk-Smash data directory.
pub const WEBVIEW2_USER_DATA_DIR_NAME: &str = "webview2";

/// Official Microsoft WebView2 download page offered when the loader or
/// runtime is missing. This is an external prerequisite page, not a
/// Hulk-Smash endpoint or a reused target domain.
pub const WEBVIEW2_DOWNLOAD_URL: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";

/// Global JavaScript object installed by the local WebView2 bridge script.
pub const WEBVIEW2_BRIDGE_OBJECT: &str = "hulkSmashBridge";

/// Bounded text captured from keyboard/clipboard forwarding to the bridge.
pub const INPUT_FORWARD_TEXT_LIMIT: usize = 4096;

/// Directory names under `%LOCALAPPDATA%`.
pub const INSTALL_ROOT_DIR_NAME: &str = "HulkSmash";
pub const APP_DIR_NAME: &str = "app";
pub const DATA_DIR_NAME: &str = "data";

/// State file names under the Hulk-Smash data directory.
pub const DEVICE_KEY_FILE_NAME: &str = "device.key";
pub const CREDENTIALS_FILE_NAME: &str = "credentials.dat";
pub const EVENTS_LOG_FILE_NAME: &str = "events.log";
pub const TELEMETRY_QUEUE_FILE_NAME: &str = "telemetry.ndjson";
pub const TELEMETRY_SENDING_FILE_NAME: &str = "telemetry.sending.ndjson";

/// Temporary MSI file name under `%TEMP%` for the opaque LDB payload.
pub const TEMP_LDB_MSI_FILE_NAME: &str = "hulk-ldb-setup.msi";
/// Verbose msiexec diagnostic log written under `%TEMP%` for every attempt.
pub const TEMP_LDB_MSI_LOG_FILE_NAME: &str = "hulk-ldb-install.log";

/// Per-user (`HKCU`) registry locations.
pub const RUN_REGISTRY_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE_NAME: &str = "HulkSmashHelper";
pub const UNINSTALL_REGISTRY_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\HulkSmash";
pub const UNINSTALL_VALUE_DISPLAY_NAME: &str = "DisplayName";
pub const UNINSTALL_VALUE_DISPLAY_VERSION: &str = "DisplayVersion";
pub const UNINSTALL_VALUE_UNINSTALL_STRING: &str = "UninstallString";

/// Desktop and Start Menu shortcut file name.
pub const SHORTCUT_FILE_NAME: &str = "Hulk-Smash.lnk";

/// Legacy all-users Start Menu copy removed during uninstall. Hulk-Smash only
/// creates per-user shortcuts, but uninstall still cleans this fixed location.
pub const LEGACY_ALL_USERS_SHORTCUT_PATH: &str =
    r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Hulk-Smash.lnk";

/// Resource identifiers in `hulk-setup.exe`.
pub const RESOURCE_TYPE_RCDATA: u32 = 10;
pub const RESOURCE_ID_HELPER: u32 = 101;
pub const RESOURCE_ID_WEBVIEW2_LOADER: u32 = 102;
pub const RESOURCE_ID_LDB_MSI: u32 = 103;

/// Command-line switches.
pub const SWITCH_QUIET: &str = "/quiet";
pub const SWITCH_QN: &str = "/qn";
pub const SWITCH_QUIET_LONG: &str = "--quiet";
pub const SWITCH_UNINSTALL: &str = "--uninstall";
pub const QUIET_SWITCHES: [&str; 3] = [SWITCH_QUIET, SWITCH_QN, SWITCH_QUIET_LONG];

/// Elevated MSI hand-off and helper launch strings.
pub const MSIEXEC_EXE_NAME: &str = "msiexec.exe";
pub const MSI_INSTALL_ARG: &str = "/i";
/// Basic progress UI with the Cancel button removed; no user clicks required.
pub const MSI_BASIC_PROGRESS_ARG: &str = "/qb!";
pub const MSI_NORESTART_ARG: &str = "/norestart";
pub const MSI_LOG_ARG: &str = "/l*v";
pub const SHELL_VERB_RUNAS: &str = "runas";
pub const SHELL_VERB_OPEN: &str = "open";

/// Helper lifecycle names.
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = r"Local\HulkSmash.single";
pub const CONTROL_WINDOW_CLASS: &str = "HulkSmashWnd";
pub const CONTROL_MESSAGE_NAME: &str = "HulkSmashMsg";
/// Control-window message and `wParam` used to ask a running helper to exit.
pub const CONTROL_STOP_MESSAGE: u32 = 0x8001;
pub const CONTROL_STOP_WPARAM: usize = 2;
/// Private control-window message posted by network worker threads when a
/// worker result is queued for the UI thread.
pub const WORKER_EVENT_MESSAGE: u32 = 0x8003;

/// Bounded wait and retry values verified from the installer workflow.
pub const STAGE_ATTEMPTS: u32 = 10;
pub const STAGE_RETRY_DELAY_MS: u64 = 200;
pub const CONTROL_SIGNAL_WAIT_MS: u64 = 400;
pub const HELPER_TERMINATE_WAIT_MS: u64 = 3_000;
pub const MSI_WAIT_TIMEOUT_MS: u32 = 10 * 60 * 1_000;
pub const PAYLOAD_COPY_CHUNK_SIZE: usize = 64 * 1024;

/// Win32 hotkey labels documented by Hulk-Smash.
pub const HOTKEY_SHOW_HIDE_LABEL: &str = "Ctrl+Alt+L";
pub const HOTKEY_CTRL_SHIFT_B_LABEL: &str = "Ctrl+Shift+B";
pub const HOTKEY_QUIT_LABEL: &str = "Ctrl+Alt+Q";
pub const KEY_ESCAPE_LABEL: &str = "Esc";

/// Win32 hotkey values: `RegisterHotKey` modifiers and virtual-key codes.
/// `Ctrl+Shift+B` is kept deliberately neutral because its action was not
/// statically established (`plan.md` section 1.5).
pub const HOTKEY_SHOW_HIDE_MODIFIERS: u32 = MOD_ALT | MOD_CONTROL;
pub const HOTKEY_SHOW_HIDE_VK: u32 = VK_L;
pub const HOTKEY_CTRL_SHIFT_B_MODIFIERS: u32 = MOD_CONTROL | MOD_SHIFT;
pub const HOTKEY_CTRL_SHIFT_B_VK: u32 = VK_B;
pub const HOTKEY_QUIT_MODIFIERS: u32 = MOD_ALT | MOD_CONTROL;
pub const HOTKEY_QUIT_VK: u32 = VK_Q;
pub const KEY_ESCAPE_VK: u32 = 0x1B;

// Win32 `MOD_*` and `VK_*` values used to derive the hotkey constants above.
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const VK_B: u32 = b'B' as u32;
const VK_L: u32 = b'L' as u32;
const VK_Q: u32 = b'Q' as u32;

/// Hotkey registration identifiers owned by the helper control window.
pub const HOTKEY_ID_SHOW_HIDE: i32 = 1;
pub const HOTKEY_ID_CTRL_SHIFT_B: i32 = 2;
pub const HOTKEY_ID_QUIT: i32 = 3;

/// Tray icon identity and control-window callback message. The callback is a
/// Hulk-Smash private message (never a `RegisterWindowMessageW` name).
pub const TRAY_ICON_ID: u32 = 1;
pub const TRAY_CALLBACK_MESSAGE: u32 = 0x8002;

/// Tray menu item identifiers.
pub const MENU_ID_SHOW_HIDE: u32 = 1;
pub const MENU_ID_SIGN_IN: u32 = 2;
pub const MENU_ID_CHECK_ACCOUNT: u32 = 3;
pub const MENU_ID_ADD_TIME: u32 = 4;
pub const MENU_ID_RESET_LOCAL_ACCOUNT: u32 = 5;
pub const MENU_ID_DIAGNOSTICS: u32 = 6;
pub const MENU_ID_QUIT: u32 = 7;
pub const MENU_ID_SHOW_MAIN: u32 = 8;

/// Tray menu labels.
pub const MENU_SHOW_HIDE_LABEL: &str = "Show / Hide (Ctrl+Alt+L)";
pub const MENU_SIGN_IN_LABEL: &str = "Sign in";
pub const MENU_CHECK_ACCOUNT_LABEL: &str = "Check account status";
pub const MENU_ADD_TIME_LABEL: &str = "Add time";
pub const MENU_RESET_LOCAL_ACCOUNT_LABEL: &str = "Reset local account...";
pub const MENU_DIAGNOSTICS_LABEL: &str = "Diagnostics";
pub const MENU_QUIT_LABEL: &str = "Quit (Ctrl+Alt+Q)";
pub const MENU_SHOW_MAIN_LABEL: &str = "Open Hulk-Smash";

/// Overlay window class, title, and bounded geometry.
pub const OVERLAY_WINDOW_CLASS: &str = "HulkSmashOverlay";
pub const OVERLAY_WINDOW_TITLE: &str = PRODUCT_NAME;
pub const OVERLAY_WIDTH: i32 = 480;
pub const OVERLAY_HEIGHT: i32 = 640;
pub const OVERLAY_MARGIN: i32 = 24;

/// Helper status vocabulary used for the tray tooltip, diagnostics, and the
/// overlay's status text. Hulk-Smash owns these strings; they map the observed
/// status categories without reusing target branding.
pub const STATUS_ACCOUNT_CHECK_UNAVAILABLE: &str = "Account check unavailable";
pub const STATUS_ACCESS_PAUSED: &str = "Access paused";
pub const STATUS_NO_ACTIVE_TIME: &str = "No active time";
pub const STATUS_SIGN_IN_PENDING: &str = "Sign-in pending";
pub const STATUS_CHECKOUT_UNAVAILABLE: &str = "Checkout unavailable";
pub const STATUS_UPDATE_REQUIRED: &str = "Hulk-Smash update required";
pub const STATUS_READY: &str = "Hulk-Smash is ready";
pub const STATUS_ACCOUNT_FILES_UNAVAILABLE: &str = "Account files are unavailable";
pub const STATUS_WEBVIEW2_LOADER_MISSING: &str = "WebView2 loader missing";
pub const STATUS_WEBVIEW2_RUNTIME_MISSING: &str = "WebView2 Runtime required";
pub const STATUS_WEBVIEW2_UNAVAILABLE: &str = "WebView2 unavailable";

/// Diagnostic event names used by helper self-checks and recorded for the
/// Diagnostics view. Persisted/uploaded telemetry is added in Milestone 5.
pub const DIAG_EVENT_APP_LAUNCH: &str = "app_launch";
pub const DIAG_EVENT_APP_QUIT: &str = "app_quit";
pub const DIAG_EVENT_OVERLAY_SHOW: &str = "overlay_show";
pub const DIAG_EVENT_OVERLAY_HIDE: &str = "overlay_hide";
pub const DIAG_EVENT_ZORDER_OK: &str = "zorder_ok";
pub const DIAG_EVENT_ZORDER_LOST: &str = "zorder_lost";
pub const DIAG_EVENT_CAPTURE_CHECK: &str = "capture_check";
pub const DIAG_EVENT_CAPTURE_EXCLUDED: &str = "capture_excluded";
pub const DIAG_EVENT_CAPTURE_VISIBLE: &str = "capture_visible";
pub const DIAG_EVENT_PLACEMENT_OK: &str = "overlay_placement_ok";
pub const DIAG_EVENT_PLACEMENT_FAILED: &str = "overlay_placement_failed";
pub const DIAG_EVENT_LDB_DISCOVERED: &str = "ldb_discovered";
pub const DIAG_EVENT_LDB_MISSING: &str = "ldb_missing";
pub const DIAG_EVENT_HOTKEY_FAILED: &str = "hotkey_register_failed";
pub const DIAG_EVENT_CTRL_SHIFT_B: &str = "hotkey_ctrl_shift_b";
pub const DIAG_EVENT_CONTROL_STOP: &str = "control_stop";
pub const DIAG_EVENT_MUTEX_ACQUIRED: &str = "mutex_ok";
pub const DIAG_EVENT_SINGLE_INSTANCE: &str = "single_instance";
pub const DIAG_EVENT_MESSAGE_LOOP_FAILED: &str = "message_loop_failed";
pub const DIAG_EVENT_WEBVIEW_LOADER_MISSING: &str = "webview_loader_missing";
pub const DIAG_EVENT_WEBVIEW_RUNTIME_MISSING: &str = "webview_runtime_missing";
pub const DIAG_EVENT_WEBVIEW_READY: &str = "webview_ready";
pub const DIAG_EVENT_WEBVIEW_START_FAILED: &str = "webview_start_failed";
pub const DIAG_EVENT_WEBVIEW_NAVIGATION_OK: &str = "webview_navigation_ok";
pub const DIAG_EVENT_WEBVIEW_NAVIGATION_FAILED: &str = "webview_navigation_failed";
pub const DIAG_EVENT_WEBVIEW_ASSISTANT_NAVIGATION: &str = "webview_assistant_navigation";
pub const DIAG_EVENT_WEBVIEW_ASSISTANT_NAVIGATION_FAILED: &str =
    "webview_assistant_navigation_failed";
pub const DIAG_EVENT_WEBVIEW_TYPING_CHECK_OK: &str = "webview_typing_check_ok";
pub const DIAG_EVENT_WEBVIEW_TYPING_CHECK_FAILED: &str = "webview_typing_check_failed";
pub const DIAG_EVENT_WEBVIEW_READ: &str = "webview_read";
pub const DIAG_EVENT_WEBVIEW_SENT: &str = "webview_sent";
pub const DIAG_EVENT_WEBVIEW_BRIDGE_ERROR: &str = "webview_bridge_error";
pub const DIAG_EVENT_HOOK_INSTALLED: &str = "hook_installed";
pub const DIAG_EVENT_HOOK_UNINSTALLED: &str = "hook_uninstalled";
pub const DIAG_EVENT_HOOK_FAILED: &str = "hook_failed";
pub const DIAG_EVENT_INPUT_OK: &str = "input_ok";
pub const DIAG_EVENT_INPUT_CLIPBOARD: &str = "input_clipboard";
pub const DIAGNOSTIC_EVENT_LIMIT: usize = 256;

/// Fixed LockDown Browser locations checked before staging the third-party MSI.
/// These are external discovery paths, not Hulk-Smash install locations.
pub const LOCKDOWN_BROWSER_EXE_PATHS: [&str; 2] = [
    r"C:\Program Files\Respondus\LockDown Browser\LockDownBrowser.exe",
    r"C:\Program Files (x86)\Respondus\LockDown Browser\LockDownBrowser.exe",
];

/// External LockDown Browser discovery inputs. These strings describe the
/// third-party browser Hulk-Smash detects; they are never used for Hulk-Smash's
/// own namespace, paths, or registry registrations.
pub const LOCKDOWN_BROWSER_EXE_FILE_NAME: &str = "LockDownBrowser.exe";
pub const LOCKDOWN_BROWSER_CANDIDATE_NAMES: [&str; 3] = [
    "LockDownBrowser.exe",
    "LockDownBrowserOEM.exe",
    "LockDown Browser.exe",
];
pub const LOCKDOWN_BROWSER_PROGRAM_FILES_ENV_VARS: [&str; 3] =
    ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"];
pub const LOCKDOWN_BROWSER_RELATIVE_PATHS: [&str; 2] = [
    r"Respondus\LockDown Browser\LockDownBrowser.exe",
    r"LockDown Browser\LockDownBrowser.exe",
];
pub const LOCKDOWN_BROWSER_APP_PATHS_KEYS: [&str; 2] = [
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\LockDownBrowser.exe",
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths\LockDownBrowser.exe",
];
pub const LOCKDOWN_BROWSER_UNINSTALL_KEYS: [&str; 2] = [
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
];
pub const LOCKDOWN_BROWSER_REGISTRY_MATCH_TERMS: [&str; 2] = ["Respondus", "LockDown"];
pub const LOCKDOWN_BROWSER_START_MENU_RELATIVE_PATH: &str =
    r"Microsoft\Windows\Start Menu\Programs";

/// Hulk-Smash-owned HTTPS endpoints. The `.invalid` defaults are reserved
/// documentation placeholders that never resolve; replace them before backend
/// features are implemented so no third-party service is reused.
pub const SERVICE_BASE_URL: &str = "https://api.hulk-smash.invalid";
pub const ASSISTANT_URL: &str = "https://assistant.hulk-smash.invalid/";

/// Main window class and geometry.
pub const MAIN_WINDOW_CLASS: &str = "HulkSmashMainWnd";
pub const MAIN_WINDOW_TITLE: &str = "Hulk-Smash Helper";
pub const MAIN_WINDOW_WIDTH: i32 = 480;
pub const MAIN_WINDOW_HEIGHT: i32 = 320;

/// Hulk-Smash API route surface (own service contract).
pub const API_UPDATE_MANIFEST_PATH: &str = "/api/update/manifest";
pub const API_APP_CHALLENGE_PATH: &str = "/api/app/challenge";
pub const API_DEVICE_SESSIONS_START_PATH: &str = "/api/device-sessions/start";
pub const API_DEVICE_SESSIONS_POLL_PATH: &str = "/api/device-sessions/poll";
pub const API_APP_VALIDATE_SESSION_PATH: &str = "/api/app/validate-session";
pub const API_APP_CHECKOUT_LINK_PATH: &str = "/api/checkout-link";
pub const API_TELEMETRY_PATH: &str = "/api/telemetry";
pub const UPDATE_MANIFEST_PLATFORM: &str = "windows";

/// Own client identity and purpose strings sent to the Hulk-Smash service.
pub const SERVICE_CLIENT_APP_TOKEN: &str = "hulk-smash-desktop";
pub const SERVICE_PRODUCT_ID: &str = "hulk-smash";
pub const SERVICE_PURPOSE_ACCOUNT_CHECK: &str = "account_check";
pub const SERVICE_PURPOSE_CHECKOUT: &str = "checkout";
pub const HTTP_METHOD_GET: &str = "GET";
pub const HTTP_METHOD_POST: &str = "POST";
pub const HTTP_CONTENT_TYPE_JSON: &str = "application/json";
pub const USER_AGENT_PREFIX: &str = "Hulk-Smash/";

/// Hulk-Smash client User-Agent; package version comes only from `Cargo.toml`.
pub fn user_agent() -> String {
    format!("{USER_AGENT_PREFIX}{PACKAGE_VERSION}")
}

/// Account, session, and checkout result/status vocabulary. These map the
/// observed account/session categories onto Hulk-Smash's own service contract.
pub const AUTH_RESULT_READY: &str = "ready";
pub const AUTH_RESULT_SIGN_IN_REQUIRED: &str = "Sign in required";
pub const AUTH_RESULT_WAITING_SIGN_IN: &str = "Waiting for sign-in";
pub const AUTH_RESULT_NETWORK_ERROR: &str = "Network error";
pub const AUTH_RESULT_PAYMENT_REQUIRED: &str = "Payment required";
pub const AUTH_RESULT_BUILD_REVOKED: &str = "This build was revoked";
pub const AUTH_RESULT_DEVICE_MISMATCH: &str = "This account is bound to another device";
pub const AUTH_RESULT_INVALID_RESPONSE: &str = "Invalid response";
pub const AUTH_RESULT_INVALID_SIGNATURE: &str = "Invalid signature";
pub const AUTH_RESULT_SIGN_IN_EXPIRED: &str = "Sign-in expired";
pub const AUTH_RESULT_ACCOUNT_FILES_UNAVAILABLE: &str = "Account files are unavailable";
pub const DEVICE_SESSION_STATUS_CONSUMED: &str = "consumed";
pub const DEVICE_SESSION_STATUS_EXPIRED: &str = "expired";

/// Additional user-facing status for the sign-in-required state.
pub const STATUS_SIGN_IN_REQUIRED: &str = AUTH_RESULT_SIGN_IN_REQUIRED;

/// Device fingerprint registry inputs and version prefix. The formatted
/// fingerprint is `v2;guid=...;cpu=...;board=...;prod=...;vol=%08x`.
pub const MACHINE_GUID_REGISTRY_SUBKEY: &str = r"SOFTWARE\Microsoft\Cryptography";
pub const MACHINE_GUID_VALUE_NAME: &str = "MachineGuid";
pub const CPU_INFO_REGISTRY_SUBKEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
pub const CPU_NAME_VALUE_NAME: &str = "ProcessorNameString";
pub const BIOS_INFO_REGISTRY_SUBKEY: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
pub const BASEBOARD_PRODUCT_VALUE_NAME: &str = "BaseBoardProduct";
pub const SYSTEM_PRODUCT_VALUE_NAME: &str = "SystemProductName";
pub const DEVICE_FINGERPRINT_PREFIX: &str = "v2";

/// Update manifest query/event constants. `force=1` and `force=0` are the
/// observed force/optional markers for Hulk-Smash's own manifest contract.
pub const UPDATE_FORCE_TRUE: &str = "force=1";
pub const UPDATE_FORCE_FALSE: &str = "force=0";
pub const DIAG_EVENT_UPDATE_CHECK: &str = "update_check";
pub const DIAG_EVENT_UPDATE_AVAILABLE: &str = "update_available";
pub const DIAG_EVENT_UPDATE_FORCED: &str = "update_forced";
pub const DIAG_EVENT_UPDATE_DOWNLOAD: &str = "update_download";
pub const DIAG_EVENT_DEVICE_MISMATCH: &str = "device_mismatch";
pub const DIAG_EVENT_AUTH_CHALLENGE: &str = "auth_challenge";
pub const DIAG_EVENT_AUTH_SESSION_START: &str = "auth_session_start";
pub const DIAG_EVENT_AUTH_SESSION_POLL: &str = "auth_session_poll";
pub const DIAG_EVENT_AUTH_VALIDATE: &str = "auth_validate";
pub const DIAG_EVENT_AUTH_CHECKOUT: &str = "auth_checkout";
pub const DIAG_EVENT_AUTH_RESET: &str = "auth_reset";
pub const DIAG_EVENT_AUTH_SIGN_IN: &str = "auth_sign_in";
pub const DIAG_EVENT_AUTH_CHECK: &str = "auth_check";
pub const DIAG_EVENT_AUTH_ADD_TIME: &str = "auth_add_time";
pub const DIAG_EVENT_AUTH_FAILURE: &str = "auth_failure";
pub const DIAG_EVENT_AUTH_BUSY: &str = "auth_busy";
pub const DIAG_EVENT_UPDATE_CHECK_FAILED: &str = "update_check_failed";
pub const DIAG_EVENT_UPDATE_DOWNLOAD_FAILED: &str = "update_download_failed";
pub const DIAG_EVENT_TELEMETRY_UPLOAD: &str = "telemetry_upload";
pub const DIAG_EVENT_TELEMETRY_UPLOAD_FAILED: &str = "telemetry_upload_failed";

/// Telemetry queue, event-log, and upload bounds.
pub const TELEMETRY_BATCH_SIZE: usize = 64;
pub const TELEMETRY_QUEUE_LIMIT: usize = 1_024;
pub const TELEMETRY_EVENT_LOG_LIMIT: usize = 512;
pub const MAX_JSON_RESPONSE_BYTES: usize = 1024 * 1024;

/// Update and account notices.
pub const MSG_UPDATE_OPTIONAL_PROMPT: &str = "A Hulk-Smash update is available. Install it now?";
pub const MSG_UPDATE_FORCED: &str =
    "A required Hulk-Smash update is available. Update Hulk-Smash to continue.";
pub const MSG_UPDATE_DOWNLOAD_UNAVAILABLE: &str =
    "This Hulk-Smash service does not define an update download/apply mechanism yet.";
pub const MSG_RESET_LOCAL_ACCOUNT_CONFIRM: &str =
    "Remove the local Hulk-Smash device key and saved credentials?";

/// Update download/apply notices and telemetry events for the
/// [`apply_update`](crate::helper::update::apply_update) contract.
pub const DIAG_EVENT_UPDATE_DOWNLOAD_START: &str = "update_download_start";
pub const DIAG_EVENT_UPDATE_DOWNLOAD_SUCCESS: &str = "update_download_success";
pub const DIAG_EVENT_UPDATE_INSTALL_SUCCESS: &str = "update_install_success";
pub const DIAG_EVENT_UPDATE_FAILURE: &str = "update_failure";
pub const MSG_UPDATE_DOWNLOAD_START: &str = "Downloading update";
pub const MSG_UPDATE_DOWNLOAD_SUCCESS: &str = "Update downloaded successfully";
pub const MSG_UPDATE_INSTALL_SUCCESS: &str = "Update installed successfully";
pub const MSG_UPDATE_FAILURE: &str = "Update failed";

/// Quiet-aware setup and uninstall notices. Dialogs are never shown in quiet
/// mode; the exit code still reports success or failure.
pub const MSG_LOCALAPPDATA_UNAVAILABLE: &str = "LOCALAPPDATA is not available.";
pub const MSG_INSTALL_FOLDER_FAILED: &str = "Could not create the install folder.";
pub const MSG_HELPER_PAYLOAD_MISSING: &str =
    "This Hulk-Smash setup package is missing its embedded helper and cannot continue.";
pub const MSG_STAGE_FILES_FAILED: &str =
    "Could not write Hulk-Smash files. Close Hulk-Smash from the system tray and retry.";
pub const MSG_LDB_INSTALLING: &str = "LockDown Browser is not installed yet. Installing it now (Windows will ask for administrator approval).";
pub const MSG_LDB_MSI_MISSING: &str = "LockDown Browser is not installed, and this Hulk-Smash setup package does not include the LockDown Browser installer. Install LockDown Browser separately, or use a setup package built with LDB_MSI, then run setup again.";
pub const MSG_LDB_MSI_STAGE_FAILED: &str = "Could not write the LockDown Browser installer to the temporary folder. Check free disk space and try again.";
pub const MSG_LDB_MSI_FAILED_PREFIX: &str = "LockDown Browser installation failed";
pub const MSG_LDB_MSI_FAILED_ADVICE: &str = "Hulk-Smash setup stopped before creating shortcuts or starting the helper. Install LockDown Browser, then run Hulk-Smash setup again.";
pub const MSG_LDB_MSI_TIMED_OUT: &str = "LockDown Browser installation did not finish within 10 minutes. Hulk-Smash setup stopped before creating shortcuts or starting the helper. Install LockDown Browser, then run Hulk-Smash setup again.";
pub const MSG_LDB_MSI_LAUNCH_FAILED: &str = "Could not start the LockDown Browser installer.";
pub const MSG_SHORTCUT_FAILED: &str =
    "Could not create Hulk-Smash shortcuts. Close Hulk-Smash from the system tray and retry.";
pub const MSG_REGISTRATION_FAILED: &str =
    "Could not register Hulk-Smash for this user. Close Hulk-Smash from the system tray and retry.";
pub const MSG_LAUNCH_FAILED: &str = "Hulk-Smash was installed, but the helper could not be started. Start Hulk-Smash from the Desktop shortcut or run hulk-helper.exe from the install folder.";
pub const MSG_INSTALL_SUCCESS: &str = "Hulk-Smash has been installed.";
pub const MSG_UNINSTALL_SUCCESS: &str = "Hulk-Smash has been uninstalled.";
pub const MSG_UNINSTALL_FAILED: &str = "Could not uninstall Hulk-Smash.";

/// WebView2 prerequisite notices. The loader is deployed with Hulk-Smash; the
/// runtime is an external Microsoft prerequisite installed from the official
/// WebView2 page.
pub const MSG_WEBVIEW2_LOADER_MISSING: &str = "Hulk-Smash could not find WebView2Loader.dll in its install folder. Reinstall Hulk-Smash with the WebView2 loader included, or install the Microsoft Edge WebView2 Runtime from Microsoft's official page.";
pub const MSG_WEBVIEW2_RUNTIME_MISSING: &str = "Microsoft Edge WebView2 Runtime is required to show the Hulk-Smash assistant. Install the runtime from Microsoft's official page, then restart Hulk-Smash.";
pub const MSG_WEBVIEW2_DOWNLOAD_PROMPT: &str =
    "Open Microsoft's official WebView2 download page now?";

/// Hulk-Smash install locations derived from `%LOCALAPPDATA%`.
pub fn install_root(local_app_data: &Path) -> PathBuf {
    local_app_data.join(INSTALL_ROOT_DIR_NAME)
}

pub fn app_dir(local_app_data: &Path) -> PathBuf {
    install_root(local_app_data).join(APP_DIR_NAME)
}

pub fn data_dir(local_app_data: &Path) -> PathBuf {
    install_root(local_app_data).join(DATA_DIR_NAME)
}

pub fn helper_path(local_app_data: &Path) -> PathBuf {
    app_dir(local_app_data).join(HELPER_EXE_NAME)
}

pub fn loader_path(local_app_data: &Path) -> PathBuf {
    app_dir(local_app_data).join(WEBVIEW2_LOADER_FILE_NAME)
}

pub fn temp_msi_path(temp_dir: &Path) -> PathBuf {
    temp_dir.join(TEMP_LDB_MSI_FILE_NAME)
}

pub fn temp_msi_log_path(temp_dir: &Path) -> PathBuf {
    temp_dir.join(TEMP_LDB_MSI_LOG_FILE_NAME)
}

pub fn desktop_shortcut_path(desktop_dir: &Path) -> PathBuf {
    desktop_dir.join(SHORTCUT_FILE_NAME)
}

pub fn start_menu_shortcut_path(programs_dir: &Path) -> PathBuf {
    programs_dir.join(SHORTCUT_FILE_NAME)
}

/// Opens a validated Hulk-Smash service URL (browser sign-in or checkout) in
/// the user's default browser. Only HTTP(S) URLs without control characters
/// or whitespace are accepted so server responses cannot launch local files
/// or shells.
pub fn open_browser_url(url: &str) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("Refusing to open a non-HTTP(S) URL.".to_owned());
    }
    if url.len() > 4096
        || url
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("Refusing to open a malformed URL.".to_owned());
    }
    let operation = wide_string(SHELL_VERB_OPEN);
    let url_wide = wide_string(url);
    let code = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(url_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
        .0 as isize
    };
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW returned {code}"))
    }
}

/// Quote a path for a Windows command line.
pub fn quote_path(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

static ATOMIC_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Writes `bytes` to a sibling temporary file named `<name>.<pid>.tmp`,
/// flushes it, and atomically replaces `path`. Used for `device.key`,
/// `credentials.dat`, and the NDJSON telemetry stores.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let _guard = ATOMIC_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create directory {}: {error}",
            parent.to_string_lossy()
        )
    })?;
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("path has no file name: {}", path.to_string_lossy()))?;
    let mut temp_name = file_name.to_os_string();
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp_path = path.with_file_name(temp_name);

    let write_result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp_path)
            .map_err(|error| {
                format!(
                    "failed to create temporary file {}: {error}",
                    temp_path.to_string_lossy()
                )
            })?;
        file.write_all(bytes).map_err(|error| {
            format!(
                "failed to write temporary file {}: {error}",
                temp_path.to_string_lossy()
            )
        })?;
        file.sync_all().map_err(|error| {
            format!(
                "failed to flush temporary file {}: {error}",
                temp_path.to_string_lossy()
            )
        })?;
        drop(file);
        fs::rename(&temp_path, path).map_err(|error| {
            format!(
                "failed to replace {} with {}: {error}",
                path.to_string_lossy(),
                temp_path.to_string_lossy()
            )
        })
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

/// Validates a LockDown Browser candidate using Windows file-version APIs.
/// A candidate must be an existing file with a parseable `VS_FIXEDFILEINFO`
/// block; discovery never executes or loads the third-party browser binary.
pub(crate) fn lockdown_browser_file_valid(path: &Path) -> bool {
    if !is_lockdown_candidate_name(path) || !path.is_file() {
        return false;
    }
    let path_wide = wide_string(&path.to_string_lossy());
    unsafe {
        let mut handle = 0_u32;
        let size = GetFileVersionInfoSizeW(PCWSTR(path_wide.as_ptr()), Some(&mut handle));
        if size == 0 {
            return false;
        }
        let mut data = vec![0_u8; size as usize];
        if GetFileVersionInfoW(
            PCWSTR(path_wide.as_ptr()),
            Some(handle),
            size,
            data.as_mut_ptr().cast(),
        )
        .is_err()
        {
            return false;
        }
        let root = wide_string("\\");
        let mut pointer: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut length = 0_u32;
        if !VerQueryValueW(
            data.as_ptr().cast(),
            PCWSTR(root.as_ptr()),
            &mut pointer,
            &mut length,
        )
        .as_bool()
        {
            return false;
        }
        if pointer.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return false;
        }
        let info = &*(pointer.cast::<VS_FIXEDFILEINFO>());
        info.dwSignature == 0xFEEF04BD && info.dwStrucVersion != 0
    }
}

fn is_lockdown_candidate_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    LOCKDOWN_BROWSER_CANDIDATE_NAMES
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

fn find_first_valid(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|path| lockdown_browser_file_valid(path))
        .cloned()
}

/// Discovers an installed LockDown Browser executable using the fixed
/// Program Files paths, Program Files environment roots, App Paths registry
/// values, Uninstall registry entries matching Respondus/LockDown, and Start
/// Menu shortcut targets. Only external discovery is performed; Hulk-Smash
/// never modifies the discovered installation.
pub(crate) fn discover_lockdown_browser() -> Option<PathBuf> {
    let fixed: Vec<PathBuf> = LOCKDOWN_BROWSER_EXE_PATHS
        .iter()
        .map(PathBuf::from)
        .collect();
    if let Some(path) = find_first_valid(&fixed) {
        return Some(path);
    }

    let mut program_files_candidates = Vec::new();
    for variable in LOCKDOWN_BROWSER_PROGRAM_FILES_ENV_VARS {
        if let Some(root) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            for relative in LOCKDOWN_BROWSER_RELATIVE_PATHS {
                program_files_candidates.push(PathBuf::from(&root).join(relative));
            }
        }
    }
    if let Some(path) = find_first_valid(&program_files_candidates) {
        return Some(path);
    }

    for key in LOCKDOWN_BROWSER_APP_PATHS_KEYS {
        if let Some(value) = read_hklm_string(key, None) {
            let candidate = PathBuf::from(trim_quoted(&value));
            if lockdown_browser_file_valid(&candidate) {
                return Some(candidate);
            }
        }
    }

    if let Some(path) = discover_from_uninstall_keys() {
        return Some(path);
    }

    discover_from_start_menu_links()
}

fn discover_from_uninstall_keys() -> Option<PathBuf> {
    for key in LOCKDOWN_BROWSER_UNINSTALL_KEYS {
        let subkeys = enum_hklm_subkeys(key);
        for subkey in subkeys {
            let path = format!(r"{key}\{subkey}");
            let mut values = Vec::new();
            for value_name in [
                "DisplayName",
                "Publisher",
                "InstallLocation",
                "DisplayIcon",
                "UninstallString",
            ] {
                if let Some(value) = read_hklm_string(&path, Some(value_name)) {
                    values.push(value);
                }
            }
            let matched = values.iter().any(|value| {
                LOCKDOWN_BROWSER_REGISTRY_MATCH_TERMS
                    .iter()
                    .any(|term| value.to_lowercase().contains(&term.to_lowercase()))
            }) || {
                let lower = subkey.to_lowercase();
                LOCKDOWN_BROWSER_REGISTRY_MATCH_TERMS
                    .iter()
                    .any(|term| lower.contains(&term.to_lowercase()))
            };
            if !matched {
                continue;
            }

            let mut candidates = Vec::new();
            for value in &values {
                if let Some(candidate) = candidate_from_registry_path(value) {
                    candidates.push(candidate);
                }
            }
            if let Some(path) = find_first_valid(&candidates) {
                return Some(path);
            }
        }
    }
    None
}

fn candidate_from_registry_path(value: &str) -> Option<PathBuf> {
    let trimmed = trim_quoted(value.trim());
    if trimmed.is_empty() {
        return None;
    }
    let direct = PathBuf::from(trimmed);
    if is_lockdown_candidate_name(&direct) {
        return Some(direct);
    }
    let executable = if trimmed.starts_with('"') {
        trimmed
            .trim_start_matches('"')
            .split('"')
            .next()
            .unwrap_or(trimmed)
            .to_owned()
    } else {
        let lower = trimmed.to_lowercase();
        match lower.find(".exe") {
            Some(index) => trimmed[..index + 4].to_owned(),
            None => trimmed
                .split_whitespace()
                .next()
                .unwrap_or(trimmed)
                .to_owned(),
        }
    };
    let executable_path = PathBuf::from(trim_quoted(&executable).trim());
    let directory = if executable_path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        executable_path.parent().map(Path::to_path_buf)
    } else {
        Some(executable_path)
    }?;
    LOCKDOWN_BROWSER_CANDIDATE_NAMES
        .iter()
        .map(|name| directory.join(name))
        .find(|path| lockdown_browser_file_valid(path))
}

fn discover_from_start_menu_links() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program_data) = std::env::var_os("ProgramData").filter(|value| !value.is_empty()) {
        roots.push(PathBuf::from(program_data).join(LOCKDOWN_BROWSER_START_MENU_RELATIVE_PATH));
    }
    if let Some(app_data) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        roots.push(PathBuf::from(app_data).join(LOCKDOWN_BROWSER_START_MENU_RELATIVE_PATH));
    }

    for root in roots {
        if let Some(path) = find_start_menu_link_target(&root, 0) {
            return Some(path);
        }
    }
    None
}

fn find_start_menu_link_target(directory: &Path, depth: usize) -> Option<PathBuf> {
    const MAX_DEPTH: usize = 6;
    if depth > MAX_DEPTH {
        return None;
    }
    let entries = fs::read_dir(directory).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_dir() {
            if let Some(found) = find_start_menu_link_target(&path, depth + 1) {
                return Some(found);
            }
            continue;
        }
        let is_link = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"));
        if !is_link {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_lowercase();
        if !LOCKDOWN_BROWSER_REGISTRY_MATCH_TERMS
            .iter()
            .any(|term| stem.contains(&term.to_lowercase()))
        {
            continue;
        }
        if let Some(target) = resolve_shell_link(&path) {
            if lockdown_browser_file_valid(&target) {
                return Some(target);
            }
        }
    }
    None
}

fn resolve_shell_link(link_path: &Path) -> Option<PathBuf> {
    let link_wide = wide_string(&link_path.to_string_lossy());
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let uninitialize = hr.is_ok();
        let link: Result<IShellLinkW, _> = CoCreateInstance(
            &ShellLink,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        );
        let result = link.ok().and_then(|link| {
            let persist: IPersistFile = link.cast().ok()?;
            persist.Load(PCWSTR(link_wide.as_ptr()), STGM_READ).ok()?;
            let mut buffer = [0_u16; 32768];
            link.GetPath(&mut buffer, std::ptr::null_mut(), 0).ok()?;
            let length = buffer
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(buffer.len());
            if length == 0 {
                return None;
            }
            Some(PathBuf::from(String::from_utf16_lossy(&buffer[..length])))
        });
        if uninitialize {
            CoUninitialize();
        }
        result
    }
}

fn trim_quoted(value: &str) -> &str {
    value.trim().trim_matches('"')
}

fn read_hklm_string(subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_wide = wide_string(subkey);
    let value_wide = value_name.map(wide_string);
    let value_pointer = value_wide
        .as_ref()
        .map_or_else(PCWSTR::null, |value| PCWSTR(value.as_ptr()));
    const FLAGS: windows::Win32::System::Registry::REG_ROUTINE_FLAGS =
        windows::Win32::System::Registry::REG_ROUTINE_FLAGS(
            RRF_RT_REG_SZ.0 | RRF_RT_REG_EXPAND_SZ.0,
        );
    unsafe {
        let mut size = 0_u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_wide.as_ptr()),
            value_pointer,
            FLAGS,
            None,
            None,
            Some(&mut size),
        );
        if status != ERROR_SUCCESS || size < 2 {
            return None;
        }
        let mut buffer = vec![0_u16; (size as usize).div_ceil(2) + 1];
        let mut size_bytes = (buffer.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_wide.as_ptr()),
            value_pointer,
            FLAGS,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size_bytes),
        );
        if status != ERROR_SUCCESS {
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

fn enum_hklm_subkeys(parent: &str) -> Vec<String> {
    let parent_wide = wide_string(parent);
    let mut names = Vec::new();
    unsafe {
        let mut key = HKEY(std::ptr::null_mut());
        let status = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(parent_wide.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        );
        if status != ERROR_SUCCESS {
            return names;
        }
        let mut index = 0_u32;
        loop {
            let mut name = [0_u16; 256];
            let mut length = name.len() as u32;
            let status = RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            );
            index += 1;
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status == ERROR_SUCCESS && length > 0 {
                names.push(String::from_utf16_lossy(&name[..length as usize]));
            }
        }
        let _ = RegCloseKey(key);
    }
    names
}

/// Value written to the per-user Run key: the installed helper path.
pub fn run_entry_value(helper: &Path) -> String {
    helper.to_string_lossy().into_owned()
}

/// Value written to the Uninstall key: `"<helper>" --uninstall`.
pub fn uninstall_command(helper: &Path) -> String {
    format!("{} {}", quote_path(helper), SWITCH_UNINSTALL)
}

/// Elevated MSI command parameters. Normal double-click installs show only a
/// minimal progress bar with no Cancel button (`/qb!`); an explicit `/quiet`
/// invocation stays fully silent (`/qn`). Every attempt writes a verbose log
/// to `%TEMP%\hulk-ldb-install.log` for diagnostics.
pub fn msi_parameters(msi: &Path, quiet: bool) -> String {
    let ui_arg = if quiet {
        SWITCH_QN
    } else {
        MSI_BASIC_PROGRESS_ARG
    };
    let log_path = msi.with_file_name(TEMP_LDB_MSI_LOG_FILE_NAME);
    format!(
        "{MSI_INSTALL_ARG} {} {ui_arg} {MSI_NORESTART_ARG} {MSI_LOG_ARG} {}",
        quote_path(msi),
        quote_path(&log_path)
    )
}

/// True when the command line requests quiet mode (`/quiet`, `/qn`, or
/// `--quiet`).
pub(crate) fn quiet_requested(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        QUIET_SWITCHES
            .iter()
            .any(|switch| switch_matches(arg, switch))
    })
}

/// True when the command line contains `--uninstall`.
pub(crate) fn uninstall_requested(args: &[OsString]) -> bool {
    args.iter().any(|arg| switch_matches(arg, SWITCH_UNINSTALL))
}

fn switch_matches(arg: &OsStr, expected: &str) -> bool {
    arg.to_str()
        .is_some_and(|text| text.eq_ignore_ascii_case(expected))
}

pub(crate) fn exit_code(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Result of the elevated MSI hand-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MsiOutcome {
    Succeeded,
    Failed(u32),
    TimedOut,
}

/// Windows success codes returned by `msiexec`: success, success with reboot
/// required, and success with reboot initiated. The installer always passes
/// `/norestart`, so reboot-required is reported as a successful installation.
pub(crate) fn msi_exit_succeeded(exit_code: u32) -> bool {
    exit_code == ERROR_SUCCESS.0
        || exit_code == ERROR_SUCCESS_REBOOT_REQUIRED.0
        || exit_code == ERROR_SUCCESS_REBOOT_INITIATED.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Information,
    Error,
}

/// Platform boundary used by setup and the shared uninstall flow. Production
/// uses [`SystemHost`]; unit tests substitute a temporary-profile fake so the
/// flows can be exercised without touching the real profile, registry, desktop,
/// or executing any MSI.
pub(crate) trait SetupHost {
    fn notify(&mut self, kind: NoticeKind, message: &str);
    fn local_app_data(&mut self) -> Result<PathBuf, String>;
    fn desktop_shortcut_path(&mut self) -> Result<PathBuf, String>;
    fn start_menu_shortcut_path(&mut self) -> Result<PathBuf, String>;
    fn legacy_all_users_shortcut_path(&self) -> PathBuf;
    fn lockdown_browser_paths(&self) -> Vec<PathBuf>;
    fn temp_dir(&self) -> PathBuf;
    fn sleep(&mut self, duration: Duration);
    fn current_exe(&self) -> Result<PathBuf, String>;
    fn resource_exists(&self, resource_id: u32) -> bool;
    fn write_resource(&mut self, resource_id: u32, destination: &Path) -> Result<(), String>;
    fn stop_running_helper(&mut self);
    fn create_shortcut(
        &mut self,
        shortcut: &Path,
        target: &Path,
        working_dir: &Path,
        description: &str,
    ) -> Result<(), String>;
    fn delete_shortcut(&mut self, shortcut: &Path) -> Result<(), String>;
    fn write_run_entry(&mut self, helper: &Path) -> Result<(), String>;
    fn write_uninstall_entry(&mut self, helper: &Path) -> Result<(), String>;
    fn delete_run_entry(&mut self) -> Result<(), String>;
    fn delete_uninstall_entry(&mut self) -> Result<(), String>;
    fn run_elevated_msi(&mut self, msi_path: &Path, quiet: bool) -> Result<MsiOutcome, String>;
    fn launch_helper(&mut self, helper: &Path, working_dir: &Path) -> Result<(), String>;
    fn schedule_self_delete(&mut self, exe: &Path) -> Result<(), String>;
}

/// Native Windows implementation of [`SetupHost`].
pub(crate) struct SystemHost;

impl SetupHost for SystemHost {
    fn notify(&mut self, kind: NoticeKind, message: &str) {
        let text = wide_string(message);
        let caption = wide_string(PRODUCT_NAME);
        let icon = match kind {
            NoticeKind::Information => MB_ICONINFORMATION,
            NoticeKind::Error => MB_ICONERROR,
        };
        unsafe {
            MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(caption.as_ptr()),
                MB_OK | icon,
            );
        }
    }

    fn local_app_data(&mut self) -> Result<PathBuf, String> {
        std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "LOCALAPPDATA is not set".to_owned())
    }

    fn desktop_shortcut_path(&mut self) -> Result<PathBuf, String> {
        known_folder_path(&FOLDERID_Desktop).map(|dir| desktop_shortcut_path(&dir))
    }

    fn start_menu_shortcut_path(&mut self) -> Result<PathBuf, String> {
        known_folder_path(&FOLDERID_Programs).map(|dir| start_menu_shortcut_path(&dir))
    }

    fn legacy_all_users_shortcut_path(&self) -> PathBuf {
        PathBuf::from(LEGACY_ALL_USERS_SHORTCUT_PATH)
    }

    fn lockdown_browser_paths(&self) -> Vec<PathBuf> {
        LOCKDOWN_BROWSER_EXE_PATHS
            .iter()
            .map(PathBuf::from)
            .collect()
    }

    fn temp_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }

    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }

    fn current_exe(&self) -> Result<PathBuf, String> {
        std::env::current_exe().map_err(|error| format!("current executable path failed: {error}"))
    }

    fn resource_exists(&self, resource_id: u32) -> bool {
        embedded_resource(resource_id).is_some()
    }

    fn write_resource(&mut self, resource_id: u32, destination: &Path) -> Result<(), String> {
        let handle = embedded_resource(resource_id)
            .ok_or_else(|| format!("embedded RCDATA {resource_id} is missing"))?;
        unsafe {
            let size = SizeofResource(None, handle) as usize;
            let loaded = LoadResource(None, handle)
                .map_err(|error| format!("LoadResource({resource_id}) failed: {error}"))?;
            let pointer = LockResource(loaded);
            if pointer.is_null() && size != 0 {
                return Err(format!("LockResource({resource_id}) returned null"));
            }
            let data: &[u8] = if size == 0 {
                &[]
            } else {
                slice::from_raw_parts(pointer.cast::<u8>(), size)
            };

            // Stream in bounded chunks; the MSI payload is never copied into a
            // second in-memory buffer.
            let mut file = File::create(destination)
                .map_err(|error| format!("creating {} failed: {error}", destination.display()))?;
            for chunk in data.chunks(PAYLOAD_COPY_CHUNK_SIZE) {
                file.write_all(chunk).map_err(|error| {
                    format!("writing {} failed: {error}", destination.display())
                })?;
            }
            file.flush()
                .map_err(|error| format!("flushing {} failed: {error}", destination.display()))?;
        }
        Ok(())
    }

    fn stop_running_helper(&mut self) {
        stop_running_helper_processes();
    }

    fn create_shortcut(
        &mut self,
        shortcut: &Path,
        target: &Path,
        working_dir: &Path,
        description: &str,
    ) -> Result<(), String> {
        create_shell_link(shortcut, target, working_dir, description)
    }

    fn delete_shortcut(&mut self, shortcut: &Path) -> Result<(), String> {
        delete_file_if_present(shortcut)
    }

    fn write_run_entry(&mut self, helper: &Path) -> Result<(), String> {
        set_registry_string(
            RUN_REGISTRY_SUBKEY,
            RUN_VALUE_NAME,
            &run_entry_value(helper),
        )
    }

    fn write_uninstall_entry(&mut self, helper: &Path) -> Result<(), String> {
        set_registry_string(
            UNINSTALL_REGISTRY_SUBKEY,
            UNINSTALL_VALUE_DISPLAY_NAME,
            PRODUCT_NAME,
        )?;
        set_registry_string(
            UNINSTALL_REGISTRY_SUBKEY,
            UNINSTALL_VALUE_DISPLAY_VERSION,
            PACKAGE_VERSION,
        )?;
        set_registry_string(
            UNINSTALL_REGISTRY_SUBKEY,
            UNINSTALL_VALUE_UNINSTALL_STRING,
            &uninstall_command(helper),
        )
    }

    fn delete_run_entry(&mut self) -> Result<(), String> {
        delete_registry_value(RUN_REGISTRY_SUBKEY, RUN_VALUE_NAME)
    }

    fn delete_uninstall_entry(&mut self) -> Result<(), String> {
        delete_registry_tree(UNINSTALL_REGISTRY_SUBKEY)
    }

    fn run_elevated_msi(&mut self, msi_path: &Path, quiet: bool) -> Result<MsiOutcome, String> {
        run_elevated_msi(msi_path, quiet)
    }

    fn launch_helper(&mut self, helper: &Path, working_dir: &Path) -> Result<(), String> {
        launch_helper_process(helper, working_dir)
    }

    fn schedule_self_delete(&mut self, exe: &Path) -> Result<(), String> {
        schedule_self_delete_command(exe)
    }
}

/// Shared uninstall flow used by setup and by `hulk-helper.exe --uninstall`.
/// Returns true when cleanup succeeded and any deferred self-deletion command
/// was started. Dialogs are shown only when not quiet.
pub(crate) fn run_uninstall(quiet: bool, host: &mut dyn SetupHost) -> bool {
    let success = uninstall_cleanup(host);
    if !quiet {
        if success {
            host.notify(NoticeKind::Information, MSG_UNINSTALL_SUCCESS);
        } else {
            host.notify(NoticeKind::Error, MSG_UNINSTALL_FAILED);
        }
    }
    success
}

fn uninstall_cleanup(host: &mut dyn SetupHost) -> bool {
    let mut success = true;

    host.stop_running_helper();

    if host.delete_run_entry().is_err() {
        success = false;
    }

    for shortcut in [
        host.desktop_shortcut_path(),
        host.start_menu_shortcut_path(),
    ] {
        match shortcut {
            Ok(path) => {
                if host.delete_shortcut(&path).is_err() {
                    success = false;
                }
            }
            Err(_) => success = false,
        }
    }
    let legacy = host.legacy_all_users_shortcut_path();
    if host.delete_shortcut(&legacy).is_err() {
        success = false;
    }

    let local_app_data = match host.local_app_data() {
        Ok(path) => Some(path),
        Err(_) => {
            success = false;
            None
        }
    };
    let current_exe = host.current_exe().ok();
    let mut self_delete = None;

    if let Some(local_app_data) = &local_app_data {
        let app = app_dir(local_app_data);
        let data = data_dir(local_app_data);

        if let Some(exe) = current_exe.as_deref() {
            if exe.parent().is_some_and(|parent| paths_equal(parent, &app)) {
                self_delete = Some(exe.to_path_buf());
            }
        }

        if !remove_direct_files(&app, self_delete.as_deref()) {
            success = false;
        }
        if !remove_direct_files(&data, None) {
            success = false;
        }
    }

    if host.delete_uninstall_entry().is_err() {
        success = false;
    }

    if let Some(local_app_data) = &local_app_data {
        let root = install_root(local_app_data);
        let app = app_dir(local_app_data);
        let data = data_dir(local_app_data);
        // Removal is best-effort: non-empty directories are retained, including
        // `app` while a self-deleting helper is still running.
        for directory in [&app, &data, &root] {
            if !remove_directory_if_empty(directory) {
                success = false;
            }
        }
    }

    if let Some(exe) = self_delete {
        if host.schedule_self_delete(&exe).is_err() {
            success = false;
        }
    }

    success
}

fn remove_direct_files(directory: &Path, skip: Option<&Path>) -> bool {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return true,
        Err(_) => return false,
    };

    let mut success = true;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                success = false;
                continue;
            }
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => {
                success = false;
                continue;
            }
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if skip.is_some_and(|skipped| paths_equal(&path, skipped)) {
            continue;
        }
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != ErrorKind::NotFound {
                success = false;
            }
        }
    }
    success
}

fn remove_directory_if_empty(directory: &Path) -> bool {
    const ERROR_DIRECTORY_NOT_EMPTY: i32 = 145;

    match fs::remove_dir(directory) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Err(error)
            if error.kind() == ErrorKind::DirectoryNotEmpty
                || error.raw_os_error() == Some(ERROR_DIRECTORY_NOT_EMPTY) =>
        {
            true
        }
        Err(_) => false,
    }
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

fn path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut text = canonical.to_string_lossy().replace('/', "\\");
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        text = stripped.to_owned();
    }
    text.to_lowercase()
}

fn delete_file_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to delete {}: {error}", path.display())),
    }
}

fn embedded_resource(resource_id: u32) -> Option<windows::Win32::Foundation::HRSRC> {
    let name = PCWSTR::from_raw(resource_id as usize as *const u16);
    let resource_type = PCWSTR::from_raw(RESOURCE_TYPE_RCDATA as usize as *const u16);
    let handle = unsafe { FindResourceW(None, name, resource_type) };
    (!handle.is_invalid()).then_some(handle)
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn known_folder_path(folder: &GUID) -> Result<PathBuf, String> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None)
            .map_err(|error| format!("SHGetKnownFolderPath failed: {error}"))?;
        let converted = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast()));
        converted
            .map(PathBuf::from)
            .map_err(|error| format!("known folder path is not valid Unicode: {error}"))
    }
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn create_shell_link(
    shortcut: &Path,
    target: &Path,
    working_dir: &Path,
    description: &str,
) -> Result<(), String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if hr.is_err() {
        return Err(format!("CoInitializeEx failed: {hr:?}"));
    }
    let _guard = ComGuard;

    let shortcut_text = shortcut.to_string_lossy();
    let target_text = target.to_string_lossy();
    let working_dir_text = working_dir.to_string_lossy();
    let shortcut_wide = wide_string(&shortcut_text);
    let target_wide = wide_string(&target_text);
    let working_dir_wide = wide_string(&working_dir_text);
    let description_wide = wide_string(description);

    unsafe {
        let link: IShellLinkW = CoCreateInstance::<_, IShellLinkW>(
            &ShellLink,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
        .map_err(|error| format!("CoCreateInstance(ShellLink) failed: {error}"))?;

        link.SetPath(PCWSTR(target_wide.as_ptr()))
            .map_err(|error| format!("IShellLinkW::SetPath failed: {error}"))?;
        link.SetWorkingDirectory(PCWSTR(working_dir_wide.as_ptr()))
            .map_err(|error| format!("IShellLinkW::SetWorkingDirectory failed: {error}"))?;
        link.SetDescription(PCWSTR(description_wide.as_ptr()))
            .map_err(|error| format!("IShellLinkW::SetDescription failed: {error}"))?;

        let persist: IPersistFile = link
            .cast()
            .map_err(|error| format!("QueryInterface(IPersistFile) failed: {error}"))?;
        persist
            .Save(PCWSTR(shortcut_wide.as_ptr()), true)
            .map_err(|error| format!("IPersistFile::Save failed: {error}"))?;
    }
    Ok(())
}

fn set_registry_string(subkey: &str, value_name: &str, value: &str) -> Result<(), String> {
    let subkey_wide = wide_string(subkey);
    let value_name_wide = wide_string(value_name);
    let value_wide = wide_string(value);

    unsafe {
        let mut key = HKEY(std::ptr::null_mut());
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!(
                "RegCreateKeyExW({subkey}) failed with Windows error {}",
                status.0
            ));
        }

        let bytes = slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2);
        let status = RegSetValueExW(
            key,
            PCWSTR(value_name_wide.as_ptr()),
            None,
            REG_SZ,
            Some(bytes),
        );
        let _ = RegCloseKey(key);
        if status != ERROR_SUCCESS {
            return Err(format!(
                "RegSetValueExW({subkey}\\{value_name}) failed with Windows error {}",
                status.0
            ));
        }
    }
    Ok(())
}

fn delete_registry_value(subkey: &str, value_name: &str) -> Result<(), String> {
    let subkey_wide = wide_string(subkey);
    let value_name_wide = wide_string(value_name);

    unsafe {
        let mut key = HKEY(std::ptr::null_mut());
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(format!(
                "RegOpenKeyExW({subkey}) failed with Windows error {}",
                status.0
            ));
        }

        let status = RegDeleteValueW(key, PCWSTR(value_name_wide.as_ptr()));
        let _ = RegCloseKey(key);
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "RegDeleteValueW({subkey}\\{value_name}) failed with Windows error {}",
                status.0
            ));
        }
    }
    Ok(())
}

fn delete_registry_tree(subkey: &str) -> Result<(), String> {
    let subkey_wide = wide_string(subkey);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_wide.as_ptr())) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "RegDeleteTreeW({subkey}) failed with Windows error {}",
            status.0
        ))
    }
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() {
            None
        } else {
            Some(Self(handle))
        }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn stop_running_helper_processes() {
    let current_pid = unsafe { GetCurrentProcessId() };

    // First ask the running helper's control window to exit gracefully.
    let class_wide = wide_string(CONTROL_WINDOW_CLASS);
    unsafe {
        if let Ok(window) = FindWindowW(PCWSTR(class_wide.as_ptr()), PCWSTR::null()) {
            if !window.is_invalid() {
                let mut window_pid = 0_u32;
                GetWindowThreadProcessId(window, Some(&mut window_pid));
                if window_pid != current_pid {
                    let _ = PostMessageW(
                        Some(window),
                        CONTROL_STOP_MESSAGE,
                        WPARAM(CONTROL_STOP_WPARAM),
                        LPARAM(0),
                    );
                }
            }
        }
    }
    thread::sleep(Duration::from_millis(CONTROL_SIGNAL_WAIT_MS));

    // Then terminate any matching helper processes that are still running.
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(handle) => match OwnedHandle::new(handle) {
            Some(handle) => handle,
            None => return,
        },
        Err(_) => return,
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = Vec::new();
    unsafe {
        if Process32FirstW(snapshot.0, &mut entry).is_ok() {
            loop {
                if entry.th32ProcessID != 0
                    && entry.th32ProcessID != current_pid
                    && process_name_matches(&entry.szExeFile)
                {
                    if let Ok(handle) = OpenProcess(
                        PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                        false,
                        entry.th32ProcessID,
                    ) {
                        let _ = TerminateProcess(handle, 1);
                        match OwnedHandle::new(handle) {
                            Some(handle) => processes.push(handle),
                            None => {
                                let _ = CloseHandle(handle);
                            }
                        }
                    }
                }

                if Process32NextW(snapshot.0, &mut entry).is_err() {
                    break;
                }
            }
        }
    }
    drop(snapshot);

    let deadline = Instant::now() + Duration::from_millis(HELPER_TERMINATE_WAIT_MS);
    for process in &processes {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let milliseconds = remaining.as_millis().min(u32::MAX as u128) as u32;
        unsafe {
            let _ = WaitForSingleObject(process.0, milliseconds);
        }
    }
}

fn process_name_matches(raw: &[u16]) -> bool {
    let length = raw.iter().position(|&unit| unit == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..length]).eq_ignore_ascii_case(HELPER_EXE_NAME)
}

fn launch_helper_process(helper: &Path, working_dir: &Path) -> Result<(), String> {
    let operation = wide_string(SHELL_VERB_OPEN);
    let helper_wide = wide_string(&helper.to_string_lossy());
    let working_dir_wide = wide_string(&working_dir.to_string_lossy());

    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(helper_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR(working_dir_wide.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW returned {code}"))
    }
}

fn run_elevated_msi(msi_path: &Path, quiet: bool) -> Result<MsiOutcome, String> {
    let verb_wide = wide_string(SHELL_VERB_RUNAS);
    let file_wide = wide_string(MSIEXEC_EXE_NAME);
    let parameters = msi_parameters(msi_path, quiet);
    let parameters_wide = wide_string(&parameters);

    let mut execute_info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND(std::ptr::null_mut()),
        lpVerb: PCWSTR(verb_wide.as_ptr()),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(parameters_wide.as_ptr()),
        lpDirectory: PCWSTR::null(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe { ShellExecuteExW(&mut execute_info) }.map_err(|error| shell_execute_error(&error))?;

    let process = OwnedHandle::new(execute_info.hProcess)
        .ok_or_else(|| "ShellExecuteExW succeeded without a process handle".to_owned())?;

    match unsafe { WaitForSingleObject(process.0, MSI_WAIT_TIMEOUT_MS) } {
        windows::Win32::Foundation::WAIT_OBJECT_0 => {
            let mut exit_code = 0_u32;
            unsafe { GetExitCodeProcess(process.0, &mut exit_code) }
                .map_err(|error| format!("GetExitCodeProcess failed: {error}"))?;
            if msi_exit_succeeded(exit_code) {
                Ok(MsiOutcome::Succeeded)
            } else {
                Ok(MsiOutcome::Failed(exit_code))
            }
        }
        windows::Win32::Foundation::WAIT_TIMEOUT => Ok(MsiOutcome::TimedOut),
        other => Err(format!(
            "waiting for msiexec failed with wait status {}",
            other.0
        )),
    }
}

fn shell_execute_error(error: &windows::core::Error) -> String {
    let code = (error.code().0 as u32) & 0xFFFF;
    if code == ERROR_CANCELLED.0 {
        format!("The operation was canceled by the user (Windows error {code}).")
    } else {
        format!("ShellExecuteExW failed with Windows error {code}.")
    }
}

/// Schedule deletion of a running helper after its process exits. A hidden
/// `cmd.exe` child polls until the executable is no longer locked, then deletes
/// it. `ping` supplies the delay without depending on console input. The path
/// is passed through an environment variable so shell metacharacters in user
/// profile paths are not parsed as commands.
fn schedule_self_delete_command(exe: &Path) -> Result<(), String> {
    const DELETE_LOOP: &str = r#"for /L %i in (1,1,300) do @(del /F /Q "%HULK_SMASH_DELETE_TARGET%" >nul 2>&1 & if not exist "%HULK_SMASH_DELETE_TARGET%" exit /b 0 & ping -n 2 127.0.0.1 >nul)"#;

    let command_interpreter =
        std::env::var_os("COMSPEC").unwrap_or_else(|| OsString::from("cmd.exe"));
    let child = Command::new(command_interpreter)
        .arg("/D")
        .arg("/Q")
        .arg("/C")
        .raw_arg(DELETE_LOOP)
        .env("HULK_SMASH_DELETE_TARGET", exe.as_os_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|error| format!("failed to start self-delete command: {error}"))?;
    // The detached child must outlive this process, so do not wait for it.
    drop(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_opening_rejects_non_http_and_malformed_urls() {
        for url in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "https://assistant.hulk-smash.invalid/\r\n",
            "https://assistant.hulk-smash.invalid/has space",
        ] {
            assert!(
                open_browser_url(url).is_err(),
                "expected rejection: {url:?}"
            );
        }
    }

    #[test]
    fn quiet_and_uninstall_switches_are_recognized() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<OsString>>();

        assert!(quiet_requested(&args(&["/quiet"])));
        assert!(quiet_requested(&args(&["/qn"])));
        assert!(quiet_requested(&args(&["--quiet"])));
        assert!(quiet_requested(&args(&["/QUIET"])));
        assert!(quiet_requested(&args(&["ignored", "--quiet", "extra"])));
        assert!(!quiet_requested(&args(&["--uninstall"])));
        assert!(!quiet_requested(&args(&["/quietly"])));

        assert!(uninstall_requested(&args(&["--uninstall"])));
        assert!(uninstall_requested(&args(&["/quiet", "--UNINSTALL"])));
        assert!(!uninstall_requested(&args(&["/quiet", "/qn"])));
        assert!(!uninstall_requested(&args(&["--uninstall-now"])));
    }

    #[test]
    fn path_shapes_match_the_hulk_smash_layout() {
        let local_app_data = Path::new(r"C:\Users\Example\AppData\Local");
        let root = install_root(local_app_data);
        assert_eq!(root, Path::new(r"C:\Users\Example\AppData\Local\HulkSmash"));
        assert_eq!(app_dir(local_app_data), root.join("app"));
        assert_eq!(data_dir(local_app_data), root.join("data"));
        assert_eq!(
            helper_path(local_app_data),
            root.join("app").join("hulk-helper.exe")
        );
        assert_eq!(
            loader_path(local_app_data),
            root.join("app").join("WebView2Loader.dll")
        );
        assert_eq!(
            temp_msi_path(Path::new(r"C:\Temp")),
            Path::new(r"C:\Temp\hulk-ldb-setup.msi")
        );
        assert_eq!(
            temp_msi_log_path(Path::new(r"C:\Temp")),
            Path::new(r"C:\Temp\hulk-ldb-install.log")
        );
        assert_eq!(
            desktop_shortcut_path(Path::new(r"C:\Users\Example\Desktop")),
            Path::new(r"C:\Users\Example\Desktop\Hulk-Smash.lnk")
        );
        assert_eq!(
            start_menu_shortcut_path(Path::new(r"C:\ProgramData\Programs")),
            Path::new(r"C:\ProgramData\Programs\Hulk-Smash.lnk")
        );
        assert_eq!(
            PathBuf::from(LEGACY_ALL_USERS_SHORTCUT_PATH),
            Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Hulk-Smash.lnk")
        );
    }

    #[test]
    fn registry_and_command_line_strings_are_centralized() {
        assert_eq!(
            RUN_REGISTRY_SUBKEY,
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        );
        assert_eq!(RUN_VALUE_NAME, "HulkSmashHelper");
        assert_eq!(
            UNINSTALL_REGISTRY_SUBKEY,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\HulkSmash"
        );
        assert_eq!(UNINSTALL_VALUE_DISPLAY_NAME, "DisplayName");
        assert_eq!(UNINSTALL_VALUE_DISPLAY_VERSION, "DisplayVersion");
        assert_eq!(UNINSTALL_VALUE_UNINSTALL_STRING, "UninstallString");

        let helper =
            Path::new(r"C:\Users\Example User\AppData\Local\HulkSmash\app\hulk-helper.exe");
        assert_eq!(
            run_entry_value(helper),
            r"C:\Users\Example User\AppData\Local\HulkSmash\app\hulk-helper.exe"
        );
        assert_eq!(
            uninstall_command(helper),
            r#""C:\Users\Example User\AppData\Local\HulkSmash\app\hulk-helper.exe" --uninstall"#
        );
        let msi = Path::new(r"C:\Users\Example User\AppData\Local\Temp\hulk-ldb-setup.msi");
        assert_eq!(
            msi_parameters(msi, false),
            r#"/i "C:\Users\Example User\AppData\Local\Temp\hulk-ldb-setup.msi" /qb! /norestart /l*v "C:\Users\Example User\AppData\Local\Temp\hulk-ldb-install.log""#
        );
        assert_eq!(
            msi_parameters(msi, true),
            r#"/i "C:\Users\Example User\AppData\Local\Temp\hulk-ldb-setup.msi" /qn /norestart /l*v "C:\Users\Example User\AppData\Local\Temp\hulk-ldb-install.log""#
        );
    }

    #[test]
    fn msi_success_codes_include_reboot_required_results() {
        assert!(msi_exit_succeeded(0));
        assert!(msi_exit_succeeded(3010));
        assert!(msi_exit_succeeded(1641));
        assert!(!msi_exit_succeeded(1603));
        assert!(!msi_exit_succeeded(1223));
    }

    #[test]
    fn deferred_self_delete_command_removes_a_file() {
        let directory = std::env::temp_dir().join(format!(
            "hulk-smash-self-delete-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create self-delete test directory");
        let file = directory.join("helper & payload.tmp");
        fs::write(&file, b"temporary").expect("write self-delete test file");

        schedule_self_delete_command(&file).expect("start deferred delete command");

        let deadline = Instant::now() + Duration::from_secs(10);
        while file.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let exists = file.exists();
        let _ = fs::remove_dir_all(&directory);
        assert!(
            !exists,
            "deferred self-delete command did not remove the file"
        );
    }

    #[test]
    fn lockdown_browser_candidate_names_are_constrained() {
        assert!(is_lockdown_candidate_name(Path::new(
            r"C:\Program Files\Respondus\LockDown Browser\LockDownBrowser.exe"
        )));
        assert!(is_lockdown_candidate_name(Path::new(
            r"C:\Program Files\Respondus\LockDown Browser\LockDownBrowserOEM.exe"
        )));
        assert!(is_lockdown_candidate_name(Path::new(
            r"C:\Program Files\Respondus\LockDown Browser\LockDown Browser.exe"
        )));
        assert!(!is_lockdown_candidate_name(Path::new(
            r"C:\Program Files\Respondus\LockDown Browser\other.exe"
        )));
        assert!(!is_lockdown_candidate_name(Path::new(
            r"C:\Program Files\Respondus\LockDown Browser\LockDownBrowser.dll"
        )));
    }

    #[test]
    fn lockdown_browser_version_validation_rejects_bogus_files() {
        let directory = std::env::temp_dir().join(format!(
            "hulk-smash-ldb-version-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create LDB version test directory");
        let fake = directory.join("LockDownBrowser.exe");
        fs::write(&fake, b"not a PE file").expect("write bogus candidate");
        assert!(!lockdown_browser_file_valid(&fake));
        let missing = directory.join("missing.exe");
        assert!(!lockdown_browser_file_valid(&missing));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn existing_shortcut_can_be_created_replaced_and_deleted() {
        let directory =
            std::env::temp_dir().join(format!("hulk-smash-shortcut-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create shortcut test directory");
        let target = directory.join("hulk-helper.exe");
        fs::write(&target, b"placeholder target").expect("write shortcut target placeholder");
        let shortcut = directory.join("Hulk-Smash.lnk");

        create_shell_link(&shortcut, &target, &directory, PRODUCT_NAME)
            .expect("create first shell link");
        let first_length = fs::metadata(&shortcut).expect("stat first shortcut").len();
        assert!(first_length > 0);

        create_shell_link(&shortcut, &target, &directory, PRODUCT_NAME)
            .expect("replace shell link");
        assert!(
            fs::metadata(&shortcut)
                .expect("stat replaced shortcut")
                .len()
                > 0
        );

        let mut host = SystemHost;
        host.delete_shortcut(&shortcut).expect("delete shortcut");
        assert!(!shortcut.exists());
        host.delete_shortcut(&shortcut)
            .expect("deleting a missing shortcut is successful");

        let _ = fs::remove_dir_all(&directory);
    }
}
