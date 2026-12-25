//! Central Hulk-Smash configuration and constants.
//!
//! Every Hulk-Smash-specific runtime name, path component, registry location,
//! resource ID, switch, hotkey, and backend endpoint lives here. Other modules
//! import these constants instead of repeating literals.

/// Product and display name owned by Hulk-Smash.
pub const PRODUCT_NAME: &str = "Hulk-Smash";

/// The package version. `Cargo.toml` is the only version source.
pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Setup and helper executable names.
pub const SETUP_EXE_NAME: &str = "hulk-setup.exe";
pub const HELPER_EXE_NAME: &str = "hulk-helper.exe";

/// Opaque WebView2 loader deployed beside the helper and loaded from there.
pub const WEBVIEW2_LOADER_FILE_NAME: &str = "WebView2Loader.dll";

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

/// Per-user (`HKCU`) registry locations.
pub const RUN_REGISTRY_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE_NAME: &str = "HulkSmashHelper";
pub const UNINSTALL_REGISTRY_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\HulkSmash";

/// Desktop and Start Menu shortcut file name.
pub const SHORTCUT_FILE_NAME: &str = "Hulk-Smash.lnk";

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
pub const MSI_NORESTART_ARG: &str = "/norestart";
pub const SHELL_VERB_RUNAS: &str = "runas";
pub const SHELL_VERB_OPEN: &str = "open";

/// Helper lifecycle names.
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = r"Local\HulkSmash.single";
pub const CONTROL_WINDOW_CLASS: &str = "HulkSmashWnd";
pub const CONTROL_MESSAGE_NAME: &str = "HulkSmashMsg";

/// Hotkey labels documented by Hulk-Smash.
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

/// Fixed LockDown Browser locations checked before staging the third-party MSI.
/// These are external discovery paths, not Hulk-Smash install locations.
pub const LOCKDOWN_BROWSER_EXE_PATHS: [&str; 2] = [
    r"C:\Program Files\Respondus\LockDown Browser\LockDownBrowser.exe",
    r"C:\Program Files (x86)\Respondus\LockDown Browser\LockDownBrowser.exe",
];

/// Hulk-Smash-owned HTTPS endpoints. The `.invalid` defaults are reserved
/// documentation placeholders that never resolve; replace them before backend
/// features are implemented so no third-party service is reused.
pub const SERVICE_BASE_URL: &str = "https://api.hulk-smash.invalid";
pub const ASSISTANT_URL: &str = "https://assistant.hulk-smash.invalid/";

/// Hulk-Smash API route surface (own service contract).
pub const API_UPDATE_MANIFEST_PATH: &str = "/api/update/manifest";
pub const API_APP_CHALLENGE_PATH: &str = "/api/app/challenge";
pub const API_DEVICE_SESSIONS_START_PATH: &str = "/api/device-sessions/start";
pub const API_DEVICE_SESSIONS_POLL_PATH: &str = "/api/device-sessions/poll";
pub const API_APP_VALIDATE_SESSION_PATH: &str = "/api/app/validate-session";
pub const API_APP_CHECKOUT_LINK_PATH: &str = "/api/app/checkout-link";
pub const API_TELEMETRY_PATH: &str = "/api/telemetry";
pub const UPDATE_MANIFEST_PLATFORM: &str = "windows";
