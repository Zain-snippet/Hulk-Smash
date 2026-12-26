//! Native helper process for Hulk-Smash.
//!
//! Milestone 3 implements the single-instance mutex, hidden control window and
//! message loop, tray icon/menu/status, global hotkeys, overlay lifecycle,
//! placement/z-order/display-affinity/capture self-checks, LockDown Browser
//! discovery, and clean stop/uninstall handoff. Milestone 4 adds WebView2/input
//! and Milestone 5 adds account/update/telemetry services with blocking work on
//! standard-library worker threads.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::mem::size_of;
use std::process::ExitCode;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
    POINT, RECT, SetLastError, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DT_CENTER, DT_WORDBREAK, DrawTextW, EndPaint, GetMonitorInfoW, HBRUSH,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GW_HWNDPREV, GWL_EXSTYLE,
    GetClientRect, GetCursorPos, GetMessageW, GetWindow, GetWindowDisplayAffinity,
    GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION, IDYES,
    IsWindowVisible, KillTimer, LWA_ALPHA, LoadCursorW, LoadIconW, MB_ICONQUESTION,
    MB_SETFOREGROUND, MB_YESNO, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SPI_GETWORKAREA, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOVE, WM_NULL, WM_PAINT, WM_QUERYENDSESSION,
    WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::PCWSTR;

use crate::shared::{self, SystemHost};

pub mod auth;
pub mod input;
pub mod net;
pub mod telemetry;
pub mod update;
pub mod webview;

const OVERLAY_PAINT_RECT_MARGIN: i32 = 16;
const DIAGNOSTICS_TIMER_ID: usize = 1;
const OVERLAY_CHECK_TIMER_MS: u32 = 2_000;
const TRAY_TIP_CAPACITY: usize = 128;
const MAX_DIAGNOSTICS: usize = shared::DIAGNOSTIC_EVENT_LIMIT;
const MAX_ZORDER_WINDOWS_SCANNED: usize = 8;
const OVERLAY_BASE_DPI: u32 = 96;

/// Identifies the two native host windows owned by the helper process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowRole {
    /// Window A: app shell, header, sidebar, opacity and admin controls.
    App,
    /// Window B: frameless docked chat companion.
    Chat,
}

impl WindowRole {
    pub(crate) fn url_mode(self) -> &'static str {
        match self {
            WindowRole::App => "shell",
            WindowRole::Chat => "chat",
        }
    }
}

/// Window A uses a standard caption so it can be dragged, plus a sizing frame
/// so it can be resized. Tool-window/topmost ex-styles keep it floating above
/// the workspace and out of the taskbar and Alt+Tab switcher. Layered style
/// lets `SetLayeredWindowAttributes(..., LWA_ALPHA)` fade the entire window
/// reliably on Windows 10 while capture exclusion keeps it out of screenshots.
fn overlay_window_ex_style() -> WINDOW_EX_STYLE {
    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED
}

fn overlay_window_style() -> WINDOW_STYLE {
    WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME
}

/// Window B is a frameless, topmost tool window with independent layered
/// alpha and capture exclusion. It follows Window A's position and height.
fn chat_window_ex_style() -> WINDOW_EX_STYLE {
    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED
}

fn chat_window_style() -> WINDOW_STYLE {
    WS_POPUP
}

/// The overlay classes register no background brush so Windows never paints an
/// opaque black fallback rectangle behind the layered WebView2 host.
fn class_background_brush() -> HBRUSH {
    HBRUSH(ptr::null_mut())
}

/// Runs the helper.
///
/// `--uninstall` runs the same uninstall routine as setup, including deferred
/// deletion of the running helper executable.
fn uninstall_exit_code(args: &[OsString], host: &mut dyn shared::SetupHost) -> Option<ExitCode> {
    if shared::uninstall_requested(args) {
        let quiet = shared::quiet_requested(args);
        Some(shared::exit_code(shared::run_uninstall(quiet, host)))
    } else {
        None
    }
}

pub fn run() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut host = SystemHost;
    if let Some(code) = uninstall_exit_code(&args, &mut host) {
        return code;
    }

    match run_helper() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            show_notice(&message, true);
            ExitCode::FAILURE
        }
    }
}

struct SingleInstance {
    handle: windows::Win32::Foundation::HANDLE,
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

fn acquire_named_mutex(name: &str) -> Result<Option<SingleInstance>, String> {
    let wide = wide_string(name);
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
        .map_err(|error| format!("CreateMutexW({name}) failed: {error}"))?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(SingleInstance { handle }))
}

fn acquire_single_instance() -> Result<Option<SingleInstance>, String> {
    let instance = acquire_named_mutex(shared::SINGLE_INSTANCE_MUTEX_NAME)?;
    if instance.is_none() {
        // Another helper is already running. Ask it to show and focus its
        // overlay before this second process exits.
        signal_existing_instance();
    }
    Ok(instance)
}

fn signal_existing_instance() {
    let class_wide = wide_string(shared::CONTROL_WINDOW_CLASS);
    let title_wide = wide_string(shared::PRODUCT_NAME);
    if let Ok(window) =
        unsafe { FindWindowW(PCWSTR(class_wide.as_ptr()), PCWSTR(title_wide.as_ptr())) }
    {
        if !window.is_invalid() {
            unsafe {
                let _ = PostMessageW(
                    Some(window),
                    shared::CONTROL_SHOW_MESSAGE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyAction {
    ToggleOverlay,
    FocusInputBridge,
    Quit,
    Unknown,
}

fn hotkey_action(id: i32) -> HotkeyAction {
    match id {
        shared::HOTKEY_ID_SHOW_HIDE => HotkeyAction::ToggleOverlay,
        shared::HOTKEY_ID_CTRL_SHIFT_B => HotkeyAction::FocusInputBridge,
        shared::HOTKEY_ID_QUIT => HotkeyAction::Quit,
        _ => HotkeyAction::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    ToggleOverlay,
    SignIn,
    CheckAccount,
    AddTime,
    ResetLocalAccount,
    Diagnostics,
    Quit,
    Unknown,
}

fn menu_action(command_id: u32) -> MenuAction {
    match command_id {
        shared::MENU_ID_SHOW_HIDE => MenuAction::ToggleOverlay,
        shared::MENU_ID_SIGN_IN => MenuAction::SignIn,
        shared::MENU_ID_CHECK_ACCOUNT => MenuAction::CheckAccount,
        shared::MENU_ID_ADD_TIME => MenuAction::AddTime,
        shared::MENU_ID_RESET_LOCAL_ACCOUNT => MenuAction::ResetLocalAccount,
        shared::MENU_ID_DIAGNOSTICS => MenuAction::Diagnostics,
        shared::MENU_ID_QUIT => MenuAction::Quit,
        _ => MenuAction::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountAction {
    SignIn,
    CheckAccount,
    AddTime,
    ResetLocalAccount,
}

impl AccountAction {
    fn diagnostic_event(self) -> &'static str {
        match self {
            AccountAction::SignIn => shared::DIAG_EVENT_AUTH_SIGN_IN,
            AccountAction::CheckAccount => shared::DIAG_EVENT_AUTH_CHECK,
            AccountAction::AddTime => shared::DIAG_EVENT_AUTH_ADD_TIME,
            AccountAction::ResetLocalAccount => shared::DIAG_EVENT_AUTH_RESET,
        }
    }
}

enum WorkerEvent {
    Auth {
        action: AccountAction,
        outcome: auth::AuthOutcome,
    },
    UpdateDecision(update::UpdateDecision),
    UpdateCheckFailed(String),
    TelemetryUploaded {
        uploaded: usize,
        remaining: usize,
    },
    TelemetryUploadFailed(String),
}

static WORKER_EVENTS: Mutex<VecDeque<WorkerEvent>> = Mutex::new(VecDeque::new());
static AUTH_BUSY: AtomicBool = AtomicBool::new(false);
static TELEMETRY_UPLOAD_BUSY: AtomicBool = AtomicBool::new(false);

fn control_message_is_stop(message: u32, registered_message: u32, wparam: usize) -> bool {
    let is_stop_message = message == shared::CONTROL_STOP_MESSAGE
        || (registered_message != 0 && message == registered_message);
    is_stop_message && wparam == shared::CONTROL_STOP_WPARAM
}

struct UiState {
    control: HWND,
    overlay: HWND,
    chat: HWND,
    tray_icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    tray_added: bool,
    overlay_visible: bool,
    overlay_expanded: bool,
    overlay_alpha: u8,
    chat_alpha: u8,
    placing_windows: bool,
    timer_active: bool,
    registered_control_message: u32,
    hotkeys: Vec<i32>,
    status: String,
    diagnostics: VecDeque<String>,
    data_dir: Option<std::path::PathBuf>,
    telemetry: Option<telemetry::TelemetryStore>,
}

thread_local! {
    static UI_STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

fn with_state<R>(operation: impl FnOnce(&mut UiState) -> R) -> Option<R> {
    UI_STATE.with(|cell| cell.borrow_mut().as_mut().map(operation))
}

fn push_diagnostic_line(line: String) {
    with_state(|state| {
        if state.diagnostics.len() >= MAX_DIAGNOSTICS {
            state.diagnostics.pop_front();
        }
        state.diagnostics.push_back(line);
    });
}

fn persist_diagnostic_event(event: &str, detail: Option<&str>) {
    let store = with_state(|state| state.telemetry.clone()).flatten();
    if let Some(store) = store {
        let _ = match detail {
            Some(detail) => store.record_event_with_detail(event, detail),
            None => store.record_event(event),
        };
    }
}

/// Records a diagnostic event in the in-memory Diagnostics view and in the
/// persisted telemetry event log/NDJSON queue.
pub(crate) fn record_diagnostic(event: &str) {
    push_diagnostic_line(event.to_owned());
    persist_diagnostic_event(event, None);
}

fn record_diagnostic_with_detail(event: &str, detail: &str) {
    let detail: String = detail.chars().take(256).collect();
    push_diagnostic_line(format!("{event}: {detail}"));
    persist_diagnostic_event(event, Some(&detail));
}

/// Records an event only in the in-memory Diagnostics view. Used when the
/// event was already persisted by the service layer or when recording it in
/// the upload queue would create a self-perpetuating upload event.
fn record_local_diagnostic(event: &str) {
    push_diagnostic_line(event.to_owned());
}

fn record_local_diagnostic_with_detail(event: &str, detail: &str) {
    let detail: String = detail.chars().take(256).collect();
    push_diagnostic_line(format!("{event}: {detail}"));
}

pub(crate) fn set_status(status: &str) {
    let control = with_state(|state| {
        state.status = status.to_owned();
        (
            state.control,
            state.tray_icon,
            state.tray_added,
            state.overlay,
            state.chat,
            state.overlay_visible,
        )
    });
    if let Some((control, icon, tray_added, overlay, chat, overlay_visible)) = control {
        if tray_added {
            let mut data = tray_icon_data(control, icon, status);
            data.uFlags = NIF_TIP;
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &data).as_bool();
            }
        }
        if overlay_visible {
            for window in [overlay, chat] {
                if !window.0.is_null() {
                    unsafe {
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
                    }
                }
            }
        }
    }
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buffer = [0_u16; N];
    for (slot, unit) in buffer
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(text.encode_utf16())
    {
        *slot = unit;
    }
    buffer
}

fn show_notice(message: &str, error: bool) {
    let message_wide = wide_string(message);
    let caption_wide = wide_string(shared::PRODUCT_NAME);
    let icon = if error {
        windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR
    } else {
        windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION
    };
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(caption_wide.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MB_OK | icon,
        );
    }
}

fn confirm_yes_no(message: &str) -> bool {
    let message_wide = wide_string(message);
    let caption_wide = wide_string(shared::PRODUCT_NAME);
    let result = unsafe {
        MessageBoxW(
            None,
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(caption_wide.as_ptr()),
            MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND,
        )
    };
    result == IDYES
}

struct ComApartmentGuard;

impl ComApartmentGuard {
    fn init() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        hr.is_ok().then_some(Self)
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run_helper() -> Result<(), String> {
    let Some(_instance) = acquire_single_instance()? else {
        // Another helper already owns the mutex; exit quietly.
        return Ok(());
    };
    // WebView2 is COM-based and must be created on an initialized UI thread.
    let _com = ComApartmentGuard::init();

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|error| format!("GetModuleHandleW failed: {error}"))?
        .into();
    let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }
        .map_err(|error| format!("LoadIconW failed: {error}"))?;
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }
        .map_err(|error| format!("LoadCursorW failed: {error}"))?;

    register_window_classes(hinstance, icon, cursor)?;

    let control_class = wide_string(shared::CONTROL_WINDOW_CLASS);
    let control_title = wide_string(shared::PRODUCT_NAME);
    let control = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(control_class.as_ptr()),
            PCWSTR(control_title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|error| format!("creating control window failed: {error}"))?;

    let overlay_class = wide_string(shared::OVERLAY_WINDOW_CLASS);
    let overlay_title = wide_string(shared::OVERLAY_WINDOW_TITLE);
    let overlay = unsafe {
        CreateWindowExW(
            overlay_window_ex_style(),
            PCWSTR(overlay_class.as_ptr()),
            PCWSTR(overlay_title.as_ptr()),
            overlay_window_style(),
            0,
            0,
            shared::OVERLAY_WIDTH,
            shared::OVERLAY_HEIGHT,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|error| format!("creating overlay window failed: {error}"))?;

    let chat_class = wide_string(shared::CHAT_WINDOW_CLASS);
    let chat_title = wide_string(shared::CHAT_WINDOW_TITLE);
    let chat = unsafe {
        CreateWindowExW(
            chat_window_ex_style(),
            PCWSTR(chat_class.as_ptr()),
            PCWSTR(chat_title.as_ptr()),
            chat_window_style(),
            0,
            0,
            shared::CHAT_WIDTH,
            shared::OVERLAY_HEIGHT,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|error| format!("creating chat window failed: {error}"))?;

    let registered_control_message = unsafe {
        RegisterWindowMessageW(PCWSTR(wide_string(shared::CONTROL_MESSAGE_NAME).as_ptr()))
    };

    let tray_added = add_tray_icon(control, icon, shared::STATUS_READY);
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    let data_dir = local_app_data.as_deref().map(shared::data_dir);
    // Persist telemetry only when the installed data directory already exists
    // (created by setup), keeping raw development/test launches from creating
    // profile state on their own.
    let telemetry = data_dir
        .clone()
        .filter(|dir| dir.is_dir())
        .map(telemetry::TelemetryStore::new);

    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(UiState {
            control,
            overlay,
            chat,
            tray_icon: icon,
            tray_added,
            overlay_visible: false,
            overlay_expanded: false,
            overlay_alpha: 255,
            chat_alpha: 255,
            placing_windows: false,
            timer_active: false,
            registered_control_message,
            hotkeys: Vec::new(),
            status: shared::STATUS_READY.to_owned(),
            diagnostics: VecDeque::new(),
            data_dir,
            telemetry,
        });
    });

    // Apply layered alpha and initial compact docking right after creation;
    // capture exclusion is applied after the windows are actually shown in
    // set_overlay_visible.
    apply_layered_window_attributes(WindowRole::App, overlay);
    apply_layered_window_attributes(WindowRole::Chat, chat);
    place_windows();

    record_diagnostic(shared::DIAG_EVENT_MUTEX_ACQUIRED);
    record_diagnostic(shared::DIAG_EVENT_APP_LAUNCH);

    match shared::discover_lockdown_browser() {
        Some(_) => record_diagnostic(shared::DIAG_EVENT_LDB_DISCOVERED),
        None => record_diagnostic(shared::DIAG_EVENT_LDB_MISSING),
    }

    register_hotkeys(control);
    input::install_hook(control);

    match webview::start(overlay, chat, local_app_data.as_deref()) {
        webview::StartOutcome::Ready => {}
        webview::StartOutcome::MissingLoader => {
            set_status(shared::STATUS_WEBVIEW2_LOADER_MISSING);
        }
        webview::StartOutcome::MissingRuntime => {
            set_status(shared::STATUS_WEBVIEW2_RUNTIME_MISSING);
        }
        webview::StartOutcome::Failed => {
            set_status(shared::STATUS_WEBVIEW2_UNAVAILABLE);
        }
    }

    // Show the native WebView2 overlay on startup. This also triggers the
    // official Microsoft WebView2 prompt once when the loader/runtime is absent.
    set_overlay_visible(true);

    let timer_id = unsafe {
        SetTimer(
            Some(control),
            DIAGNOSTICS_TIMER_ID,
            OVERLAY_CHECK_TIMER_MS,
            None,
        )
    };
    if timer_id != 0 {
        with_state(|state| state.timer_active = true);
    }

    spawn_startup_workers(control);
    message_loop();

    cleanup_after_loop();
    Ok(())
}

fn register_window_classes(
    hinstance: HINSTANCE,
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    cursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR,
) -> Result<(), String> {
    let classes: [(
        &str,
        unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ); 3] = [
        (shared::CONTROL_WINDOW_CLASS, control_window_proc),
        (shared::OVERLAY_WINDOW_CLASS, overlay_window_proc),
        (shared::CHAT_WINDOW_CLASS, chat_window_proc),
    ];
    for (class, wndproc) in classes {
        let class_wide = wide_string(class);
        let wndclass = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon,
            hCursor: cursor,
            // Deliberately no class background brush (never BLACK_BRUSH):
            // the WebView2 child paints the client area and WM_ERASEBKGND is
            // handled without erasing.
            hbrBackground: class_background_brush(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_wide.as_ptr()),
            hIconSm: icon,
        };
        let atom = unsafe { RegisterClassExW(&wndclass) };
        if atom == 0 {
            let error = unsafe { GetLastError() };
            // ERROR_CLASS_ALREADY_EXISTS
            if error.0 != 1410 {
                return Err(format!(
                    "RegisterClassExW({class}) failed with Windows error {}",
                    error.0
                ));
            }
        }
    }
    Ok(())
}

fn tray_icon_data(
    control: HWND,
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    tip: &str,
) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: control,
        uID: shared::TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: shared::TRAY_CALLBACK_MESSAGE,
        hIcon: icon,
        szTip: wide_fixed::<TRAY_TIP_CAPACITY>(tip),
        ..Default::default()
    }
}

fn add_tray_icon(
    control: HWND,
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    tip: &str,
) -> bool {
    let data = tray_icon_data(control, icon, tip);
    unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
}

fn remove_tray_icon(control: HWND) {
    let data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: control,
        uID: shared::TRAY_ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn register_hotkeys(control: HWND) {
    let registrations = [
        (
            shared::HOTKEY_ID_SHOW_HIDE,
            shared::HOTKEY_SHOW_HIDE_MODIFIERS,
            shared::HOTKEY_SHOW_HIDE_VK,
        ),
        (
            shared::HOTKEY_ID_CTRL_SHIFT_B,
            shared::HOTKEY_CTRL_SHIFT_B_MODIFIERS,
            shared::HOTKEY_CTRL_SHIFT_B_VK,
        ),
        (
            shared::HOTKEY_ID_QUIT,
            shared::HOTKEY_QUIT_MODIFIERS,
            shared::HOTKEY_QUIT_VK,
        ),
    ];
    for (id, modifiers, vk) in registrations {
        let result = unsafe { RegisterHotKey(Some(control), id, HOT_KEY_MODIFIERS(modifiers), vk) };
        match result {
            Ok(()) => {
                with_state(|state| state.hotkeys.push(id));
            }
            Err(_) => {
                record_diagnostic_with_detail(shared::DIAG_EVENT_HOTKEY_FAILED, &format!("id={id}"))
            }
        }
    }
}

fn unregister_hotkeys(control: HWND) {
    let ids = with_state(|state| std::mem::take(&mut state.hotkeys)).unwrap_or_default();
    for id in ids {
        unsafe {
            let _ = UnregisterHotKey(Some(control), id);
        }
    }
}

fn message_loop() {
    let mut message = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == 0 {
            break;
        }
        if result.0 == -1 {
            record_diagnostic(shared::DIAG_EVENT_MESSAGE_LOOP_FAILED);
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn cleanup_after_loop() {
    record_diagnostic(shared::DIAG_EVENT_APP_QUIT);
    let remaining = UI_STATE.with(|cell| cell.borrow_mut().take());
    if let Some(state) = remaining {
        unregister_hotkeys(state.control);
        if state.timer_active {
            unsafe {
                let _ = KillTimer(Some(state.control), DIAGNOSTICS_TIMER_ID);
            }
        }
        if state.tray_added {
            remove_tray_icon(state.control);
        }
        webview::shutdown();
        input::uninstall_hook();
        for window in [state.overlay, state.chat] {
            if !window.0.is_null() {
                unsafe {
                    let _ = DestroyWindow(window);
                }
            }
        }
    }
}

fn request_quit(control: HWND) {
    unsafe {
        let _ = PostMessageW(Some(control), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn toggle_overlay() {
    let currently_visible = with_state(|state| state.overlay_visible).unwrap_or(false);
    set_overlay_visible(!currently_visible);
}

fn show_topmost_window(window: HWND) {
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn focus_overlay(overlay: HWND) {
    show_topmost_window(overlay);
    unsafe {
        let _ = SetForegroundWindow(overlay);
    }
}

fn app_and_chat_windows() -> Option<(HWND, HWND)> {
    with_state(|state| {
        (!state.overlay.0.is_null() && !state.chat.0.is_null())
            .then_some((state.overlay, state.chat))
    })
    .flatten()
}

fn focus_input_bridge() {
    record_diagnostic(shared::DIAG_EVENT_CTRL_SHIFT_B);
    let Some((app, chat)) = app_and_chat_windows() else {
        return;
    };
    if !with_state(|state| state.overlay_visible).unwrap_or(false) {
        set_overlay_visible(true);
    }
    // Ctrl+Shift+B raises both windows but puts keyboard focus on the chat
    // companion and its composer.
    focus_overlay(chat);
    input::set_overlay_windows_active(true, [app, chat]);
    let _ = webview::focus_controller(WindowRole::Chat);
    let _ = webview::focus_chat_input();
}

fn show_and_focus_overlay() {
    if !with_state(|state| state.overlay_visible).unwrap_or(false) {
        set_overlay_visible(true);
        return;
    }
    let Some((app, chat)) = app_and_chat_windows() else {
        return;
    };
    focus_overlay(app);
    show_topmost_window(chat);
    input::set_overlay_windows_active(true, [app, chat]);
    let _ = webview::focus_controller(WindowRole::App);
    let _ = webview::request_focus();
}

fn set_overlay_visible(visible: bool) {
    let Some((overlay, chat, _control)) =
        with_state(|state| (state.overlay, state.chat, state.control))
    else {
        return;
    };
    if overlay.0.is_null() || chat.0.is_null() {
        return;
    }
    if visible {
        place_windows();
        apply_layered_window_attributes(WindowRole::App, overlay);
        apply_layered_window_attributes(WindowRole::Chat, chat);
        show_topmost_window(overlay);
        show_topmost_window(chat);
        unsafe {
            let _ = SetForegroundWindow(overlay);
        }
        apply_layered_window_attributes(WindowRole::App, overlay);
        apply_layered_window_attributes(WindowRole::Chat, chat);
        // Apply capture exclusion only after each host window is shown so DWM
        // has a real layered surface to composite.
        apply_capture_affinity(overlay);
        apply_capture_affinity(chat);
        with_state(|state| state.overlay_visible = true);
        record_diagnostic(shared::DIAG_EVENT_OVERLAY_SHOW);
        for window in [overlay, chat] {
            check_overlay_placement(window);
            check_zorder(window);
            check_capture_affinity(window);
            webview::sync_bounds(window);
        }
        webview::show_download_prompt_once();
        let _ = webview::focus_controller(WindowRole::App);
        let _ = webview::request_focus();
        input::set_overlay_windows_active(true, [overlay, chat]);
    } else {
        unsafe {
            let _ = ShowWindow(overlay, SW_HIDE);
            let _ = ShowWindow(chat, SW_HIDE);
        }
        with_state(|state| state.overlay_visible = false);
        record_diagnostic(shared::DIAG_EVENT_OVERLAY_HIDE);
        input::set_overlay_windows_active(false, [overlay, chat]);
    }
}

fn hide_overlay() {
    if with_state(|state| state.overlay_visible).unwrap_or(false) {
        set_overlay_visible(false);
    }
}

fn overlay_scale(value: i32, dpi: u32) -> i32 {
    let base = i64::from(OVERLAY_BASE_DPI);
    let scaled = (i64::from(value) * i64::from(dpi) + base / 2) / base;
    scaled.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn overlay_window_size_for_client(client_width: i32, client_height: i32, dpi: u32) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: client_width.max(1),
        bottom: client_height.max(1),
    };
    let adjusted = unsafe {
        AdjustWindowRectExForDpi(
            &mut rect,
            overlay_window_style(),
            false,
            overlay_window_ex_style(),
            dpi.max(1),
        )
    };
    if adjusted.is_ok() {
        (
            (rect.right - rect.left).max(1),
            (rect.bottom - rect.top).max(1),
        )
    } else {
        (client_width.max(1), client_height.max(1))
    }
}

fn compute_overlay_bounds(work: RECT, dpi: u32) -> RECT {
    let dpi = dpi.max(1);
    let work_width = (work.right - work.left).max(1);
    let work_height = (work.bottom - work.top).max(1);
    let margin = overlay_scale(shared::OVERLAY_MARGIN, dpi).max(0);
    let max_outer_width = (work_width - margin * 2).max(1);
    let max_outer_height = (work_height - margin * 2).max(1);

    let desired_client_width = overlay_scale(shared::OVERLAY_WIDTH, dpi).max(1);
    let desired_client_height = overlay_scale(shared::OVERLAY_HEIGHT, dpi).max(1);
    let (mut outer_width, mut outer_height) =
        overlay_window_size_for_client(desired_client_width, desired_client_height, dpi);
    if outer_width > max_outer_width || outer_height > max_outer_height {
        let frame_width = (outer_width - desired_client_width).max(0);
        let frame_height = (outer_height - desired_client_height).max(0);
        let client_width = (max_outer_width - frame_width).max(1);
        let client_height = (max_outer_height - frame_height).max(1);
        let (clamped_width, clamped_height) =
            overlay_window_size_for_client(client_width, client_height, dpi);
        outer_width = clamped_width.clamp(1, max_outer_width);
        outer_height = clamped_height.clamp(1, max_outer_height);
    }

    let right = work.right - margin;
    let left = (right - outer_width)
        .max(work.left + margin)
        .min((work.right - outer_width).max(work.left));
    let top = (work.top + margin).min((work.bottom - outer_height).max(work.top));
    RECT {
        left,
        top,
        right: left + outer_width,
        bottom: top + outer_height,
    }
}

/// Computes the companion window bounds docked beside Window A, matching its
/// vertical position and height and staying inside the monitor work area.
/// Prefers the left side (keeping Window A anchored at the right margin), then
/// the right side, then an in-work-area fallback.
fn compute_chat_bounds(app_bounds: RECT, work: RECT, dpi: u32) -> RECT {
    let dpi = dpi.max(1);
    let work_width = (work.right - work.left).max(1);
    let work_height = (work.bottom - work.top).max(1);
    let gap = overlay_scale(shared::CHAT_WINDOW_GAP, dpi).max(0);
    let width = overlay_scale(shared::CHAT_WIDTH, dpi)
        .max(1)
        .min(work_width);
    let app_height = (app_bounds.bottom - app_bounds.top).max(1);
    let height = app_height.clamp(1, work_height);
    let top = app_bounds
        .top
        .clamp(work.top, (work.bottom - height).max(work.top));

    let left_of_app = app_bounds.left.saturating_sub(gap).saturating_sub(width);
    let right_of_app = app_bounds.right.saturating_add(gap);
    let left = if left_of_app >= work.left && left_of_app + width <= work.right {
        left_of_app
    } else if right_of_app >= work.left && right_of_app + width <= work.right {
        right_of_app
    } else {
        let margin = overlay_scale(shared::OVERLAY_MARGIN, dpi).max(0);
        (work.right - margin - width)
            .min(work.right - width)
            .max(work.left)
    };

    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Computes the app-shell and chat-companion bounds for compact (docked pair
/// near the right work-area edge) or expanded (full work-area split) mode.
fn compute_pair_bounds_for_mode(work: RECT, dpi: u32, expanded: bool) -> (RECT, RECT) {
    if expanded {
        let dpi = dpi.max(1);
        let work_width = (work.right - work.left).max(1);
        let gap = overlay_scale(shared::CHAT_WINDOW_GAP, dpi).max(0);
        let max_chat_width = ((work_width - gap).max(1) / 2).max(1);
        let chat_width = overlay_scale(shared::CHAT_WIDTH, dpi)
            .max(1)
            .min(max_chat_width);
        let app_width = (work_width - chat_width - gap).max(1);
        let app = RECT {
            left: work.left,
            top: work.top,
            right: work.left + app_width,
            bottom: work.bottom,
        };
        let chat = RECT {
            left: (app.right + gap).min(work.right - chat_width),
            top: work.top,
            right: work.right,
            bottom: work.bottom,
        };
        (app, chat)
    } else {
        let app = compute_overlay_bounds(work, dpi);
        let chat = compute_chat_bounds(app, work, dpi);
        (app, chat)
    }
}

fn overlay_work_area(overlay: HWND) -> Option<RECT> {
    let monitor = unsafe { MonitorFromWindow(overlay, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
        return Some(info.rcWork);
    }
    let mut work = RECT::default();
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.ok().map(|()| work)
}

fn window_dpi(window: HWND) -> u32 {
    match unsafe { GetDpiForWindow(window) } {
        0 => OVERLAY_BASE_DPI,
        dpi => dpi,
    }
}

/// Places both native windows for the current compact/expanded mode and keeps
/// their WebView2 controllers sized to their client areas.
fn place_windows() {
    let Some((overlay, chat, expanded)) =
        with_state(|state| (state.overlay, state.chat, state.overlay_expanded))
    else {
        return;
    };
    if overlay.0.is_null() || chat.0.is_null() {
        return;
    }
    let Some(work) = overlay_work_area(overlay) else {
        record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
        return;
    };
    let dpi = window_dpi(overlay);
    let (app_bounds, chat_bounds) = compute_pair_bounds_for_mode(work, dpi, expanded);
    with_state(|state| state.placing_windows = true);
    let app_result = unsafe {
        SetWindowPos(
            overlay,
            Some(HWND_TOPMOST),
            app_bounds.left,
            app_bounds.top,
            (app_bounds.right - app_bounds.left).max(1),
            (app_bounds.bottom - app_bounds.top).max(1),
            SWP_NOACTIVATE,
        )
    };
    let chat_result = unsafe {
        SetWindowPos(
            chat,
            Some(HWND_TOPMOST),
            chat_bounds.left,
            chat_bounds.top,
            (chat_bounds.right - chat_bounds.left).max(1),
            (chat_bounds.bottom - chat_bounds.top).max(1),
            SWP_NOACTIVATE,
        )
    };
    with_state(|state| state.placing_windows = false);
    if app_result.is_err() || chat_result.is_err() {
        record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
    } else {
        webview::sync_bounds(overlay);
        webview::sync_bounds(chat);
    }
}

/// Keeps Window B docked to Window A after the user moves or resizes Window A.
fn reposition_chat_for_app(app: HWND) {
    if with_state(|state| state.placing_windows).unwrap_or(false) {
        return;
    }
    let Some(chat) =
        with_state(|state| (state.overlay == app && !state.chat.0.is_null()).then_some(state.chat))
            .flatten()
    else {
        return;
    };
    let Some(work) = overlay_work_area(app) else {
        record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
        return;
    };
    let mut app_bounds = RECT::default();
    if unsafe { GetWindowRect(app, &mut app_bounds) }.is_err() {
        record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
        return;
    }
    let chat_bounds = compute_chat_bounds(app_bounds, work, window_dpi(app));
    with_state(|state| state.placing_windows = true);
    let result = unsafe {
        SetWindowPos(
            chat,
            Some(HWND_TOPMOST),
            chat_bounds.left,
            chat_bounds.top,
            (chat_bounds.right - chat_bounds.left).max(1),
            (chat_bounds.bottom - chat_bounds.top).max(1),
            SWP_NOACTIVATE,
        )
    };
    with_state(|state| state.placing_windows = false);
    if result.is_err() {
        record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
    } else {
        webview::sync_bounds(chat);
    }
}

/// Toggles both windows between compact docked placement and a full work-area
/// split while preserving topmost and capture-exclusion styles.
pub(crate) fn toggle_overlay_size() {
    let Some((overlay, chat, expanded)) = with_state(|state| {
        state.overlay_expanded = !state.overlay_expanded;
        (state.overlay, state.chat, state.overlay_expanded)
    }) else {
        return;
    };
    if overlay.0.is_null() || chat.0.is_null() {
        return;
    }
    place_windows();
    for window in [overlay, chat] {
        apply_layered_window_attributes_for_hwnd(window);
        apply_capture_affinity(window);
        webview::sync_bounds(window);
    }
    if expanded {
        for window in [overlay, chat] {
            check_overlay_placement(window);
            check_zorder(window);
            check_capture_affinity(window);
        }
    }
}

fn rect_inside(inner: RECT, outer: RECT) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

fn check_overlay_placement(overlay: HWND) {
    let monitor = unsafe { MonitorFromWindow(overlay, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut rect = RECT::default();
    let ok = unsafe {
        GetMonitorInfoW(monitor, &mut info).as_bool()
            && GetWindowRect(overlay, &mut rect).is_ok()
            && rect_inside(rect, info.rcWork)
    };
    record_diagnostic(if ok {
        shared::DIAG_EVENT_PLACEMENT_OK
    } else {
        shared::DIAG_EVENT_PLACEMENT_FAILED
    });
}

fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn check_zorder(overlay: HWND) {
    let mut ok = unsafe { (GetWindowLongPtrW(overlay, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0 };
    if ok {
        let mut overlay_rect = RECT::default();
        if unsafe { GetWindowRect(overlay, &mut overlay_rect) }.is_err() {
            ok = false;
        } else {
            let mut previous = unsafe { GetWindow(overlay, GW_HWNDPREV).ok() };
            for _ in 0..MAX_ZORDER_WINDOWS_SCANNED {
                let Some(window) = previous else {
                    break;
                };
                let visible = unsafe { IsWindowVisible(window).as_bool() };
                if visible {
                    let mut other = RECT::default();
                    if unsafe { GetWindowRect(window, &mut other) }.is_ok()
                        && rects_intersect(overlay_rect, other)
                    {
                        ok = false;
                        break;
                    }
                }
                previous = unsafe { GetWindow(window, GW_HWNDPREV).ok() };
            }
        }
    }
    record_diagnostic(if ok {
        shared::DIAG_EVENT_ZORDER_OK
    } else {
        shared::DIAG_EVENT_ZORDER_LOST
    });
}

fn window_role_for_hwnd(hwnd: HWND) -> Option<WindowRole> {
    with_state(|state| {
        if state.overlay == hwnd {
            Some(WindowRole::App)
        } else if state.chat == hwnd {
            Some(WindowRole::Chat)
        } else {
            None
        }
    })
    .flatten()
}

fn opacity_alpha_for_role(role: WindowRole) -> u8 {
    UI_STATE
        .with(|cell| {
            cell.borrow().as_ref().map(|state| match role {
                WindowRole::App => state.overlay_alpha,
                WindowRole::Chat => state.chat_alpha,
            })
        })
        .unwrap_or(255)
}

/// Keeps a host window styled as a layered window using its stored `LWA_ALPHA`
/// value. Capture exclusion is applied separately once the window is shown.
fn apply_layered_window_attributes(role: WindowRole, window: HWND) -> bool {
    let alpha = opacity_alpha_for_role(role);
    apply_layered_window_attributes_with_alpha(window, alpha)
}

fn apply_layered_window_attributes_for_hwnd(window: HWND) -> bool {
    match window_role_for_hwnd(window) {
        Some(role) => apply_layered_window_attributes(role, window),
        None => false,
    }
}

fn opacity_to_alpha(value: f64) -> u8 {
    (value.clamp(0.2, 1.0) * 255.0).round() as u8
}

fn apply_window_opacity(role: WindowRole, value: f64) {
    if !value.is_finite() {
        return;
    }
    let alpha = opacity_to_alpha(value);
    let Some(window) = with_state(|state| match role {
        WindowRole::App => {
            state.overlay_alpha = alpha;
            state.overlay
        }
        WindowRole::Chat => {
            state.chat_alpha = alpha;
            state.chat
        }
    }) else {
        return;
    };
    if window.0.is_null() {
        return;
    }
    unsafe {
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), alpha, LWA_ALPHA);
    }
}

/// Handles `set_app_opacity` for Window A (the app shell). Applies whole-window
/// `LWA_ALPHA` directly so the entire shell becomes see-through reliably on
/// Windows 10.
pub(crate) fn apply_app_opacity(value: f64) {
    apply_window_opacity(WindowRole::App, value);
}

/// Handles `set_chat_opacity` for Window B (the docked chat companion). Applies
/// whole-window `LWA_ALPHA` independently from the app shell.
pub(crate) fn apply_chat_opacity(value: f64) {
    apply_window_opacity(WindowRole::Chat, value);
}

fn apply_layered_window_attributes_with_alpha(overlay: HWND, alpha: u8) -> bool {
    let ex_style = unsafe { GetWindowLongPtrW(overlay, GWL_EXSTYLE) as u32 };
    if ex_style & WS_EX_LAYERED.0 == 0 {
        unsafe {
            SetLastError(WIN32_ERROR(0));
            let previous =
                SetWindowLongPtrW(overlay, GWL_EXSTYLE, (ex_style | WS_EX_LAYERED.0) as isize);
            if previous == 0 {
                let last_error = GetLastError();
                if last_error.0 != 0 {
                    record_diagnostic_with_detail(
                        shared::DIAG_EVENT_OVERLAY_SHOW,
                        &format!(
                            "SetWindowLongPtrW(WS_EX_LAYERED) failed last_error={}",
                            last_error.0
                        ),
                    );
                    return false;
                }
            }
        }
    }

    unsafe {
        SetLastError(WIN32_ERROR(0));
    }
    match unsafe { SetLayeredWindowAttributes(overlay, COLORREF(0), alpha, LWA_ALPHA) } {
        Ok(()) => true,
        Err(error) => {
            let last_error = unsafe { GetLastError() };
            record_diagnostic_with_detail(
                shared::DIAG_EVENT_OVERLAY_SHOW,
                &format!(
                    "SetLayeredWindowAttributes failed error={error} last_error={}",
                    last_error.0
                ),
            );
            false
        }
    }
}

fn apply_capture_affinity(overlay: HWND) -> u32 {
    unsafe {
        SetLastError(WIN32_ERROR(0));
    }
    match unsafe { SetWindowDisplayAffinity(overlay, WDA_EXCLUDEFROMCAPTURE) } {
        Ok(()) => {
            let mut applied = WDA_NONE.0;
            unsafe {
                SetLastError(WIN32_ERROR(0));
            }
            match unsafe { GetWindowDisplayAffinity(overlay, &mut applied) } {
                Ok(()) => {
                    if applied == WDA_EXCLUDEFROMCAPTURE.0 {
                        record_diagnostic_with_detail(
                            shared::DIAG_EVENT_CAPTURE_EXCLUDED,
                            &format!("WDA_EXCLUDEFROMCAPTURE affinity=0x{applied:08X}"),
                        );
                    } else {
                        record_diagnostic_with_detail(
                            shared::DIAG_EVENT_CAPTURE_VISIBLE,
                            &format!("GetWindowDisplayAffinity returned 0x{applied:08X}"),
                        );
                    }
                    applied
                }
                Err(error) => {
                    let last_error = unsafe { GetLastError() };
                    record_diagnostic_with_detail(
                        shared::DIAG_EVENT_CAPTURE_VISIBLE,
                        &format!(
                            "GetWindowDisplayAffinity failed error={error} last_error={}",
                            last_error.0
                        ),
                    );
                    applied
                }
            }
        }
        Err(error) => {
            let last_error = unsafe { GetLastError() };
            record_diagnostic_with_detail(
                shared::DIAG_EVENT_CAPTURE_VISIBLE,
                &format!(
                    "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed error={error} last_error={}",
                    last_error.0
                ),
            );
            WDA_NONE.0
        }
    }
}

fn check_capture_affinity(overlay: HWND) {
    record_diagnostic(shared::DIAG_EVENT_CAPTURE_CHECK);
    let mut affinity = WDA_NONE.0;
    unsafe {
        SetLastError(WIN32_ERROR(0));
    }
    match unsafe { GetWindowDisplayAffinity(overlay, &mut affinity) } {
        Ok(()) => {
            let excluded = affinity == WDA_EXCLUDEFROMCAPTURE.0;
            record_diagnostic_with_detail(
                if excluded {
                    shared::DIAG_EVENT_CAPTURE_EXCLUDED
                } else {
                    shared::DIAG_EVENT_CAPTURE_VISIBLE
                },
                &format!("affinity=0x{affinity:08X}"),
            );
        }
        Err(error) => {
            let last_error = unsafe { GetLastError() };
            record_diagnostic_with_detail(
                shared::DIAG_EVENT_CAPTURE_VISIBLE,
                &format!(
                    "GetWindowDisplayAffinity failed error={error} last_error={}",
                    last_error.0
                ),
            );
        }
    }
}

fn paint_overlay(hwnd: HWND) {
    unsafe {
        let mut paint = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut paint);
        // Never fill the client area: the WebView2 surface is rendered with
        // whole-window layered alpha, so only status fallback text is drawn.
        if !webview::is_ready() {
            let status = with_state(|state| state.status.clone()).unwrap_or_default();
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let mut text_rect = RECT {
                left: client.left + OVERLAY_PAINT_RECT_MARGIN,
                top: client.top + OVERLAY_PAINT_RECT_MARGIN,
                right: client.right - OVERLAY_PAINT_RECT_MARGIN,
                bottom: client.bottom - OVERLAY_PAINT_RECT_MARGIN,
            };
            let mut text = wide_string(&status);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(0x00F0_F0F0));
            DrawTextW(hdc, &mut text, &mut text_rect, DT_CENTER | DT_WORDBREAK);
        }
        let _ = EndPaint(hwnd, &paint);
    }
}

fn post_worker_event(control_addr: isize, event: WorkerEvent) {
    {
        let mut queue = WORKER_EVENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.push_back(event);
    }
    let control = HWND(control_addr as *mut std::ffi::c_void);
    unsafe {
        let _ = PostMessageW(
            Some(control),
            shared::WORKER_EVENT_MESSAGE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn drain_worker_events(control: HWND) {
    let events: Vec<WorkerEvent> = {
        let mut queue = WORKER_EVENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.drain(..).collect()
    };
    for event in events {
        handle_worker_event(control, event);
    }
}

fn handle_worker_event(control: HWND, event: WorkerEvent) {
    match event {
        WorkerEvent::Auth { action, outcome } => {
            handle_auth_outcome(control, action, outcome);
        }
        WorkerEvent::UpdateDecision(decision) => {
            handle_update_decision_ui(control, decision);
        }
        WorkerEvent::UpdateCheckFailed(detail) => {
            record_local_diagnostic_with_detail(shared::DIAG_EVENT_UPDATE_CHECK_FAILED, &detail);
            spawn_telemetry_upload_worker(control);
        }
        WorkerEvent::TelemetryUploaded {
            uploaded,
            remaining,
        } => {
            if uploaded > 0 {
                record_local_diagnostic_with_detail(
                    shared::DIAG_EVENT_TELEMETRY_UPLOAD,
                    &format!("uploaded={uploaded} remaining={remaining}"),
                );
            }
        }
        WorkerEvent::TelemetryUploadFailed(detail) => {
            record_local_diagnostic_with_detail(
                shared::DIAG_EVENT_TELEMETRY_UPLOAD_FAILED,
                &detail,
            );
        }
    }
}

fn handle_auth_outcome(control: HWND, action: AccountAction, outcome: auth::AuthOutcome) {
    if let Some(detail) = outcome.detail.as_deref() {
        record_diagnostic_with_detail(shared::DIAG_EVENT_AUTH_FAILURE, detail);
    } else {
        record_local_diagnostic(action.diagnostic_event());
    }
    if action == AccountAction::CheckAccount
        && outcome.result == shared::AUTH_RESULT_DEVICE_MISMATCH
    {
        record_local_diagnostic(shared::DIAG_EVENT_DEVICE_MISMATCH);
    }
    set_status(outcome.status);
    if let Some(url) = outcome.open_url {
        if let Err(error) = shared::open_browser_url(&url) {
            record_local_diagnostic_with_detail(shared::DIAG_EVENT_AUTH_FAILURE, &error);
            show_notice(&error, true);
        }
    }
    spawn_telemetry_upload_worker(control);
}

struct DialogUpdatePresenter;

impl update::UpdatePresenter for DialogUpdatePresenter {
    fn offer_optional(&mut self, manifest: &update::UpdateManifest) -> bool {
        let mut text = format!(
            "{}\r\n\r\nv{}",
            shared::MSG_UPDATE_OPTIONAL_PROMPT,
            manifest.version
        );
        let notes: String = manifest
            .notes
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(512)
            .collect();
        if !notes.trim().is_empty() {
            text.push_str("\r\n\r\n");
            text.push_str(notes.trim());
        }
        confirm_yes_no(&text)
    }

    fn require_forced(&mut self, manifest: &update::UpdateManifest) {
        let mut text = format!("{}\r\n\r\nv{}", shared::MSG_UPDATE_FORCED, manifest.version);
        let notes: String = manifest
            .notes
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(512)
            .collect();
        if !notes.trim().is_empty() {
            text.push_str("\r\n\r\n");
            text.push_str(notes.trim());
        }
        show_notice(&text, false);
    }
}

fn apply_update_and_notify(control: HWND, manifest: &update::UpdateManifest) {
    let telemetry = with_state(|state| state.telemetry.clone()).flatten();
    match update::apply_update(manifest, telemetry.as_ref()) {
        Ok(()) => {
            record_local_diagnostic(shared::DIAG_EVENT_UPDATE_INSTALL_SUCCESS);
            show_notice(shared::MSG_UPDATE_INSTALL_SUCCESS, false);
            // Exit the helper so the installed update can take over.
            let _ = unsafe {
                PostMessageW(
                    Some(control),
                    shared::CONTROL_STOP_MESSAGE,
                    WPARAM(shared::CONTROL_STOP_WPARAM),
                    LPARAM(0),
                )
            };
        }
        Err(error) => {
            record_local_diagnostic_with_detail(
                shared::DIAG_EVENT_UPDATE_DOWNLOAD_FAILED,
                &error.to_string(),
            );
            show_notice(&error.to_string(), false);
        }
    }
}

fn handle_update_decision_ui(control: HWND, decision: update::UpdateDecision) {
    let mut presenter = DialogUpdatePresenter;
    match update::handle_update_decision(decision, &mut presenter) {
        update::UpdateAction::None | update::UpdateAction::OptionalDismissed => {}
        update::UpdateAction::OptionalAccepted(manifest) => {
            apply_update_and_notify(control, &manifest);
        }
        update::UpdateAction::Forced(manifest) => {
            set_status(shared::STATUS_UPDATE_REQUIRED);
            apply_update_and_notify(control, &manifest);
        }
    }
    spawn_telemetry_upload_worker(control);
}

fn spawn_startup_workers(control: HWND) {
    // Only restore account/update/telemetry state when setup has created the
    // installed data directory. Raw development or lifecycle-test launches
    // with an empty profile must not create identity files or perform network
    // work on startup.
    let data_dir_exists = with_state(|state| {
        state
            .data_dir
            .as_ref()
            .is_some_and(|data_dir| data_dir.is_dir())
    })
    .unwrap_or(false);
    if !data_dir_exists {
        return;
    }
    spawn_account_action(control, AccountAction::CheckAccount);
    spawn_update_check_worker(control);
    spawn_telemetry_upload_worker(control);
}

fn spawn_account_action(control: HWND, action: AccountAction) {
    if AUTH_BUSY.swap(true, Ordering::SeqCst) {
        record_diagnostic(shared::DIAG_EVENT_AUTH_BUSY);
        return;
    }
    let context = with_state(|state| {
        state
            .data_dir
            .clone()
            .map(|data_dir| (data_dir, state.telemetry.clone()))
    })
    .flatten();
    let Some((data_dir, telemetry)) = context else {
        AUTH_BUSY.store(false, Ordering::SeqCst);
        set_status(shared::STATUS_ACCOUNT_FILES_UNAVAILABLE);
        record_diagnostic(shared::DIAG_EVENT_AUTH_FAILURE);
        return;
    };
    let control_addr = control.0 as isize;
    let spawn_result = std::thread::Builder::new()
        .name("hulk-smash-auth".to_owned())
        .spawn(move || {
            let api = net::ApiClient::production();
            let service = auth::AuthService::new(&api, &data_dir);
            let service = match telemetry {
                Some(store) => service.with_telemetry(store),
                None => service,
            };
            let outcome = match action {
                AccountAction::SignIn => service.sign_in(),
                AccountAction::CheckAccount => service.check_account(),
                AccountAction::AddTime => service.add_time(),
                AccountAction::ResetLocalAccount => service.reset_local_account(),
            };
            AUTH_BUSY.store(false, Ordering::SeqCst);
            post_worker_event(control_addr, WorkerEvent::Auth { action, outcome });
        });
    if spawn_result.is_err() {
        AUTH_BUSY.store(false, Ordering::SeqCst);
        set_status(shared::STATUS_ACCOUNT_FILES_UNAVAILABLE);
        record_diagnostic_with_detail(
            shared::DIAG_EVENT_AUTH_FAILURE,
            "failed to start account worker",
        );
    }
}

fn spawn_update_check_worker(control: HWND) {
    let telemetry = with_state(|state| state.telemetry.clone()).flatten();
    let control_addr = control.0 as isize;
    let spawn_result = std::thread::Builder::new()
        .name("hulk-smash-update".to_owned())
        .spawn(move || {
            let api = net::ApiClient::production();
            match update::check_for_update(&api, shared::PACKAGE_VERSION, telemetry.as_ref()) {
                Ok(decision) => {
                    post_worker_event(control_addr, WorkerEvent::UpdateDecision(decision))
                }
                Err(error) => post_worker_event(
                    control_addr,
                    WorkerEvent::UpdateCheckFailed(error.to_string()),
                ),
            }
        });
    if spawn_result.is_err() {
        record_local_diagnostic_with_detail(
            shared::DIAG_EVENT_UPDATE_CHECK_FAILED,
            "failed to start update worker",
        );
    }
}

fn spawn_telemetry_upload_worker(control: HWND) {
    if TELEMETRY_UPLOAD_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let store = with_state(|state| state.telemetry.clone()).flatten();
    let Some(store) = store else {
        TELEMETRY_UPLOAD_BUSY.store(false, Ordering::SeqCst);
        return;
    };
    if matches!(store.pending_count(), Ok(0)) {
        TELEMETRY_UPLOAD_BUSY.store(false, Ordering::SeqCst);
        return;
    }
    let control_addr = control.0 as isize;
    let spawn_result = std::thread::Builder::new()
        .name("hulk-smash-telemetry".to_owned())
        .spawn(move || {
            let api = net::ApiClient::production();
            let result = store.upload_pending(&api);
            TELEMETRY_UPLOAD_BUSY.store(false, Ordering::SeqCst);
            match result {
                Ok(summary) => post_worker_event(
                    control_addr,
                    WorkerEvent::TelemetryUploaded {
                        uploaded: summary.uploaded_events,
                        remaining: summary.remaining_events,
                    },
                ),
                Err(error) => post_worker_event(
                    control_addr,
                    WorkerEvent::TelemetryUploadFailed(error.to_string()),
                ),
            }
        });
    if spawn_result.is_err() {
        TELEMETRY_UPLOAD_BUSY.store(false, Ordering::SeqCst);
        record_local_diagnostic_with_detail(
            shared::DIAG_EVENT_TELEMETRY_UPLOAD_FAILED,
            "failed to start telemetry worker",
        );
    }
}

fn show_tray_menu(control: HWND) {
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(_) => return,
    };
    let items: [(u32, &str, u32); 3] = [
        (shared::MENU_ID_SHOW_HIDE, shared::MENU_SHOW_HIDE_LABEL, 0),
        (
            shared::MENU_ID_DIAGNOSTICS,
            shared::MENU_DIAGNOSTICS_LABEL,
            0,
        ),
        (shared::MENU_ID_QUIT, shared::MENU_QUIT_LABEL, 0),
    ];
    for (id, label, flags) in items {
        let label_wide = wide_string(label);
        let _ = unsafe {
            AppendMenuW(
                menu,
                MF_STRING | windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS(flags),
                id as usize,
                PCWSTR(label_wide.as_ptr()),
            )
        };
    }

    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    unsafe {
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            point.x,
            point.y,
            Some(0),
            control,
            None,
        );
        let _ = PostMessageW(Some(control), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn show_diagnostics() {
    let mut text = with_state(|state| {
        if state.diagnostics.is_empty() {
            "No diagnostic events recorded.".to_owned()
        } else {
            let skip = state.diagnostics.len().saturating_sub(80);
            state
                .diagnostics
                .iter()
                .skip(skip)
                .cloned()
                .collect::<Vec<_>>()
                .join("\r\n")
        }
    })
    .unwrap_or_else(|| "No diagnostic events recorded.".to_owned());
    if let Some(store) = with_state(|state| state.telemetry.clone()).flatten() {
        if let Ok(pending) = store.pending_count() {
            text.push_str(&format!(
                "\r\n\r\nTelemetry events pending upload: {pending}"
            ));
        }
        if let Ok(events) = store.recent_events(20) {
            if !events.is_empty() {
                text.push_str("\r\n\r\nRecent persisted events:\r\n");
                text.push_str(&events.join("\r\n"));
            }
        }
    }
    show_notice(&text, false);
}

fn handle_menu_action(control: HWND, command_id: u32) {
    match menu_action(command_id) {
        MenuAction::ToggleOverlay => toggle_overlay(),
        MenuAction::SignIn => spawn_account_action(control, AccountAction::SignIn),
        MenuAction::CheckAccount => spawn_account_action(control, AccountAction::CheckAccount),
        MenuAction::AddTime => spawn_account_action(control, AccountAction::AddTime),
        MenuAction::ResetLocalAccount => {
            if confirm_yes_no(shared::MSG_RESET_LOCAL_ACCOUNT_CONFIRM) {
                spawn_account_action(control, AccountAction::ResetLocalAccount);
            }
        }
        MenuAction::Diagnostics => show_diagnostics(),
        MenuAction::Quit => request_quit(control),
        MenuAction::Unknown => {}
    }
}

unsafe extern "system" fn control_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let registered_message = with_state(|state| state.registered_control_message).unwrap_or(0);

    if control_message_is_stop(message, registered_message, wparam.0) {
        record_diagnostic(shared::DIAG_EVENT_CONTROL_STOP);
        request_quit(hwnd);
        return LRESULT(0);
    }

    if message == shared::CONTROL_SHOW_MESSAGE {
        record_diagnostic(shared::DIAG_EVENT_SINGLE_INSTANCE);
        show_and_focus_overlay();
        return LRESULT(0);
    }

    match message {
        WM_HOTKEY => {
            match hotkey_action(wparam.0 as i32) {
                HotkeyAction::ToggleOverlay => toggle_overlay(),
                HotkeyAction::FocusInputBridge => focus_input_bridge(),
                HotkeyAction::Quit => request_quit(hwnd),
                HotkeyAction::Unknown => {}
            }
            LRESULT(0)
        }
        shared::TRAY_CALLBACK_MESSAGE => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => toggle_overlay(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let _command_id = (wparam.0 & 0xFFFF) as u32;
            handle_menu_action(hwnd, _command_id);
            LRESULT(0)
        }
        shared::WORKER_EVENT_MESSAGE => {
            drain_worker_events(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            drain_worker_events(hwnd);
            if wparam.0 == DIAGNOSTICS_TIMER_ID {
                if let Some((overlay, chat)) =
                    with_state(|state| state.overlay_visible.then_some((state.overlay, state.chat)))
                        .flatten()
                {
                    for window in [overlay, chat] {
                        if !window.0.is_null() {
                            check_zorder(window);
                            check_capture_affinity(window);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if let Some((overlay, chat, visible)) =
                with_state(|state| (state.overlay, state.chat, state.overlay_visible))
            {
                place_windows();
                for window in [overlay, chat] {
                    if window.0.is_null() {
                        continue;
                    }
                    webview::sync_bounds(window);
                    if visible {
                        apply_layered_window_attributes_for_hwnd(window);
                        apply_capture_affinity(window);
                        check_overlay_placement(window);
                        check_zorder(window);
                    }
                }
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                request_quit(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some((overlay, chat, tray_added, timer_active)) = with_state(|state| {
                state.overlay_visible = false;
                (
                    state.overlay,
                    state.chat,
                    state.tray_added,
                    state.timer_active,
                )
            }) {
                unregister_hotkeys(hwnd);
                if timer_active {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), DIAGNOSTICS_TIMER_ID);
                    }
                }
                if tray_added {
                    remove_tray_icon(hwnd);
                }
                webview::shutdown();
                input::uninstall_hook();
                for window in [overlay, chat] {
                    if !window.0.is_null() {
                        unsafe {
                            let _ = DestroyWindow(window);
                        }
                    }
                }
            }
            record_diagnostic(shared::DIAG_EVENT_APP_QUIT);
            UI_STATE.with(|cell| {
                cell.borrow_mut().take();
            });
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe extern "system" fn overlay_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { host_window_proc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn chat_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { host_window_proc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn host_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let role = window_role_for_hwnd(hwnd);
    match message {
        WM_PAINT => {
            paint_overlay(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_KEYDOWN => {
            if wparam.0 as u32 == shared::KEY_ESCAPE_VK {
                hide_overlay();
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 != 0 {
                check_zorder(hwnd);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_CLOSE => {
            hide_overlay();
            LRESULT(0)
        }
        WM_MOVE | WM_SIZE => {
            webview::sync_bounds(hwnd);
            if role == Some(WindowRole::App) {
                reposition_chat_for_app(hwnd);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let suggested = unsafe { *suggested };
                let result = unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        suggested.left,
                        suggested.top,
                        (suggested.right - suggested.left).max(1),
                        (suggested.bottom - suggested.top).max(1),
                        SWP_NOACTIVATE,
                    )
                };
                if result.is_err() {
                    record_diagnostic(shared::DIAG_EVENT_PLACEMENT_FAILED);
                }
            }
            webview::sync_bounds(hwnd);
            if role == Some(WindowRole::App) {
                reposition_chat_for_app(hwnd);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if role == Some(WindowRole::App) {
                place_windows();
                if let Some((overlay, chat, visible)) =
                    with_state(|state| (state.overlay, state.chat, state.overlay_visible))
                {
                    for window in [overlay, chat] {
                        if window.0.is_null() {
                            continue;
                        }
                        apply_layered_window_attributes_for_hwnd(window);
                        webview::sync_bounds(window);
                        if visible {
                            apply_capture_affinity(window);
                        }
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_actions_map_expected_ids_and_unknown_is_ignored() {
        assert_eq!(
            hotkey_action(shared::HOTKEY_ID_SHOW_HIDE),
            HotkeyAction::ToggleOverlay
        );
        assert_eq!(
            hotkey_action(shared::HOTKEY_ID_CTRL_SHIFT_B),
            HotkeyAction::FocusInputBridge
        );
        assert_eq!(hotkey_action(shared::HOTKEY_ID_QUIT), HotkeyAction::Quit);
        assert_eq!(hotkey_action(99), HotkeyAction::Unknown);
    }

    #[test]
    fn menu_actions_map_expected_ids_and_unknown_is_ignored() {
        assert_eq!(
            menu_action(shared::MENU_ID_SHOW_HIDE),
            MenuAction::ToggleOverlay
        );
        assert_eq!(menu_action(shared::MENU_ID_SIGN_IN), MenuAction::SignIn);
        assert_eq!(
            menu_action(shared::MENU_ID_CHECK_ACCOUNT),
            MenuAction::CheckAccount
        );
        assert_eq!(menu_action(shared::MENU_ID_ADD_TIME), MenuAction::AddTime);
        assert_eq!(
            menu_action(shared::MENU_ID_RESET_LOCAL_ACCOUNT),
            MenuAction::ResetLocalAccount
        );
        assert_eq!(
            menu_action(shared::MENU_ID_DIAGNOSTICS),
            MenuAction::Diagnostics
        );
        assert_eq!(menu_action(shared::MENU_ID_QUIT), MenuAction::Quit);
        assert_eq!(menu_action(99), MenuAction::Unknown);
    }

    #[test]
    fn overlay_defaults_are_420x560_draggable_and_topmost_toolwindow() {
        assert_eq!(shared::OVERLAY_WIDTH, 420);
        assert_eq!(shared::OVERLAY_HEIGHT, 560);
        assert_eq!(
            shared::SERVICE_BASE_URL,
            "https://hulk-smash-production.up.railway.app"
        );
        assert_eq!(
            shared::ASSISTANT_URL,
            "https://zain-snippet.github.io/Hulk-Smash/"
        );

        let style = overlay_window_style();
        assert_ne!(style.0 & WS_POPUP.0, 0);
        assert_ne!(style.0 & WS_CAPTION.0, 0);
        assert_ne!(style.0 & WS_SYSMENU.0, 0);
        assert_ne!(style.0 & WS_THICKFRAME.0, 0);
        let ex_style = overlay_window_ex_style();
        assert_ne!(ex_style.0 & WS_EX_TOPMOST.0, 0);
        assert_ne!(ex_style.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ex_style.0 & WS_EX_LAYERED.0, 0);
        assert!(class_background_brush().0.is_null());
    }

    #[test]
    fn app_opacity_maps_to_layered_alpha() {
        assert_eq!(opacity_to_alpha(0.2), 51);
        assert_eq!(opacity_to_alpha(0.5), 128);
        assert_eq!(opacity_to_alpha(1.0), 255);
        assert_eq!(opacity_to_alpha(0.0), 51);
        assert_eq!(opacity_to_alpha(2.0), 255);
    }

    #[test]
    fn chat_window_is_frameless_layered_topmost_toolwindow() {
        assert_eq!(shared::CHAT_WIDTH, 380);
        assert_eq!(shared::CHAT_WINDOW_GAP, 10);
        assert_eq!(chat_window_style().0, WS_POPUP.0);
        let ex_style = chat_window_ex_style();
        assert_ne!(ex_style.0 & WS_EX_TOPMOST.0, 0);
        assert_ne!(ex_style.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ex_style.0 & WS_EX_LAYERED.0, 0);
        assert_eq!(WindowRole::App.url_mode(), "shell");
        assert_eq!(WindowRole::Chat.url_mode(), "chat");
    }

    #[test]
    fn control_stop_requires_stop_message_and_stop_wparam() {
        assert!(control_message_is_stop(
            shared::CONTROL_STOP_MESSAGE,
            0,
            shared::CONTROL_STOP_WPARAM
        ));
        assert!(!control_message_is_stop(
            shared::CONTROL_STOP_MESSAGE,
            0,
            shared::CONTROL_STOP_WPARAM + 1
        ));
        assert!(!control_message_is_stop(
            shared::TRAY_CALLBACK_MESSAGE,
            0,
            2
        ));
        assert!(control_message_is_stop(0xC123, 0xC123, 2));
        assert!(!control_message_is_stop(0xC123, 0xC123, 1));
    }

    #[test]
    fn overlay_bounds_fit_inside_work_area_and_scale_with_dpi() {
        assert_eq!(overlay_scale(420, 96), 420);
        assert_eq!(overlay_scale(560, 96), 560);
        assert_eq!(overlay_scale(420, 120), 525);
        assert_eq!(overlay_scale(560, 144), 840);

        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let bounds = compute_overlay_bounds(work, 96);
        assert!(rect_inside(bounds, work));
        assert_eq!(bounds.right, 1920 - shared::OVERLAY_MARGIN);
        assert_eq!(bounds.top, shared::OVERLAY_MARGIN);
        let (expected_width, expected_height) = overlay_window_size_for_client(420, 560, 96);
        assert_eq!(bounds.right - bounds.left, expected_width);
        assert_eq!(bounds.bottom - bounds.top, expected_height);
        assert!(expected_width >= 420);
        assert!(expected_height >= 560);

        let (expanded_app, expanded_chat) = compute_pair_bounds_for_mode(work, 96, true);
        assert_eq!(expanded_app.left, work.left);
        assert_eq!(expanded_app.top, work.top);
        assert!(expanded_app.right < work.right);
        assert_eq!(expanded_app.bottom, work.bottom);
        assert_eq!(expanded_chat.top, work.top);
        assert_eq!(expanded_chat.right, work.right);
        assert_eq!(expanded_chat.bottom, work.bottom);
        assert_eq!(
            expanded_chat.left - expanded_app.right,
            shared::CHAT_WINDOW_GAP
        );
        assert!(rect_inside(expanded_app, work));
        assert!(rect_inside(expanded_chat, work));

        let (compact_app, compact_chat) = compute_pair_bounds_for_mode(work, 96, false);
        assert_eq!(compact_app, bounds);
        assert!(rect_inside(compact_chat, work));
        assert_eq!(compact_chat.top, compact_app.top);
        assert_eq!(compact_chat.bottom, compact_app.bottom);
        assert_eq!(
            compact_app.left - compact_chat.right,
            shared::CHAT_WINDOW_GAP
        );
        assert_eq!(
            compact_chat.right - compact_chat.left,
            overlay_scale(shared::CHAT_WIDTH, 96)
        );

        let hidpi_work = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let hidpi_bounds = compute_overlay_bounds(hidpi_work, 144);
        assert!(rect_inside(hidpi_bounds, hidpi_work));
        let margin = overlay_scale(shared::OVERLAY_MARGIN, 144);
        assert_eq!(hidpi_bounds.right, 2560 - margin);
        assert_eq!(hidpi_bounds.top, margin);
        let (hidpi_width, hidpi_height) = overlay_window_size_for_client(630, 840, 144);
        assert_eq!(hidpi_bounds.right - hidpi_bounds.left, hidpi_width);
        assert_eq!(hidpi_bounds.bottom - hidpi_bounds.top, hidpi_height);

        let negative_work = RECT {
            left: -1280,
            top: -100,
            right: 0,
            bottom: 924,
        };
        let bounds = compute_overlay_bounds(negative_work, 96);
        assert!(rect_inside(bounds, negative_work));

        let tiny_work = RECT {
            left: 0,
            top: 0,
            right: 320,
            bottom: 240,
        };
        let bounds = compute_overlay_bounds(tiny_work, 96);
        assert!(rect_inside(bounds, tiny_work));
    }

    #[test]
    fn rect_intersection_detects_overlap_and_touching_edges() {
        let base = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        assert!(rects_intersect(
            base,
            RECT {
                left: 50,
                top: 50,
                right: 150,
                bottom: 150
            }
        ));
        assert!(!rects_intersect(
            base,
            RECT {
                left: 100,
                top: 0,
                right: 200,
                bottom: 100
            }
        ));
    }

    #[test]
    fn single_instance_mutex_allows_only_one_owner() {
        let name = format!(
            r"Local\HulkSmash.test.single.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        );
        let first = acquire_named_mutex(&name).expect("acquire first mutex");
        assert!(first.is_some());
        let second = acquire_named_mutex(&name).expect("acquire second mutex");
        assert!(second.is_none());
        drop(first);
        let third = acquire_named_mutex(&name).expect("acquire mutex after release");
        assert!(third.is_some());
    }

    struct UninstallFakeHost {
        root: std::path::PathBuf,
        notices: Vec<(shared::NoticeKind, String)>,
        stopped: bool,
        deferred: Vec<std::path::PathBuf>,
    }

    impl UninstallFakeHost {
        fn new(quiet: bool) -> Self {
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let root = std::env::temp_dir().join(format!(
                "hulk-smash-helper-uninstall-{}-{}-{}",
                std::process::id(),
                u64::from(quiet),
                id
            ));
            let local = root.join("local");
            let app = shared::app_dir(&local);
            let data = shared::data_dir(&local);
            let ldb_present = root.join("lockdown-present");
            std::fs::create_dir_all(&app).expect("create fake app dir");
            std::fs::create_dir_all(&data).expect("create fake data dir");
            std::fs::create_dir_all(&ldb_present).expect("create fake LDB marker dir");
            std::fs::write(shared::helper_path(&local), b"helper").expect("seed helper file");
            std::fs::write(data.join("device.key"), b"key").expect("seed data file");
            for path in [
                Self::desktop_path(&root),
                Self::start_menu_path(&root),
                Self::legacy_path(&root),
            ] {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).expect("create shortcut parent");
                }
                std::fs::write(path, b"shortcut").expect("seed shortcut");
            }
            Self {
                root,
                notices: Vec::new(),
                stopped: false,
                deferred: Vec::new(),
            }
        }

        fn desktop_path(root: &std::path::Path) -> std::path::PathBuf {
            root.join("desktop").join(shared::SHORTCUT_FILE_NAME)
        }
        fn start_menu_path(root: &std::path::Path) -> std::path::PathBuf {
            root.join("programs").join(shared::SHORTCUT_FILE_NAME)
        }
        fn legacy_path(root: &std::path::Path) -> std::path::PathBuf {
            root.join("legacy").join(shared::SHORTCUT_FILE_NAME)
        }
    }

    impl Drop for UninstallFakeHost {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl shared::SetupHost for UninstallFakeHost {
        fn notify(&mut self, kind: shared::NoticeKind, message: &str) {
            self.notices.push((kind, message.to_owned()));
        }
        fn local_app_data(&mut self) -> Result<std::path::PathBuf, String> {
            Ok(self.root.join("local"))
        }
        fn desktop_shortcut_path(&mut self) -> Result<std::path::PathBuf, String> {
            Ok(Self::desktop_path(&self.root))
        }
        fn start_menu_shortcut_path(&mut self) -> Result<std::path::PathBuf, String> {
            Ok(Self::start_menu_path(&self.root))
        }
        fn legacy_all_users_shortcut_path(&self) -> std::path::PathBuf {
            Self::legacy_path(&self.root)
        }
        fn lockdown_browser_paths(&self) -> Vec<std::path::PathBuf> {
            Vec::new()
        }
        fn temp_dir(&self) -> std::path::PathBuf {
            self.root.join("temp")
        }
        fn sleep(&mut self, _duration: std::time::Duration) {}
        fn current_exe(&self) -> Result<std::path::PathBuf, String> {
            Ok(shared::helper_path(&self.root.join("local")))
        }
        fn resource_exists(&self, _resource_id: u32) -> bool {
            false
        }
        fn write_resource(
            &mut self,
            _resource_id: u32,
            _destination: &std::path::Path,
        ) -> Result<(), String> {
            Err("not used in uninstall".to_owned())
        }
        fn stop_running_helper(&mut self) {
            self.stopped = true;
        }
        fn create_shortcut(
            &mut self,
            _shortcut: &std::path::Path,
            _target: &std::path::Path,
            _working_dir: &std::path::Path,
            _description: &str,
        ) -> Result<(), String> {
            Ok(())
        }
        fn delete_shortcut(&mut self, shortcut: &std::path::Path) -> Result<(), String> {
            match std::fs::remove_file(shortcut) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        }
        fn write_uninstall_entry(&mut self, _helper: &std::path::Path) -> Result<(), String> {
            Ok(())
        }
        fn delete_run_entry(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn delete_uninstall_entry(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn run_elevated_msi(
            &mut self,
            _msi_path: &std::path::Path,
            _quiet: bool,
        ) -> Result<shared::MsiOutcome, String> {
            Ok(shared::MsiOutcome::Succeeded)
        }
        fn schedule_self_delete(&mut self, exe: &std::path::Path) -> Result<(), String> {
            self.deferred.push(exe.to_path_buf());
            Ok(())
        }
    }

    #[test]
    fn uninstall_switch_hands_off_to_shared_uninstall_and_schedules_self_delete() {
        let mut host = UninstallFakeHost::new(false);
        let args = vec![OsString::from("--uninstall")];
        let code = uninstall_exit_code(&args, &mut host).expect("uninstall is dispatched");
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));

        let local = host.root.join("local");
        let helper = shared::helper_path(&local);
        assert!(host.stopped);
        assert!(
            helper.exists(),
            "running helper executable waits for deferred deletion"
        );
        assert!(!shared::data_dir(&local).exists());
        assert!(!UninstallFakeHost::desktop_path(&host.root).exists());
        assert!(!UninstallFakeHost::start_menu_path(&host.root).exists());
        assert!(!UninstallFakeHost::legacy_path(&host.root).exists());
        assert_eq!(host.deferred, vec![helper]);
        assert_eq!(
            host.notices,
            vec![(
                shared::NoticeKind::Information,
                shared::MSG_UNINSTALL_SUCCESS.to_owned()
            )]
        );
    }

    #[test]
    fn helper_dispatches_uninstall_only_for_uninstall_switch() {
        let mut host = UninstallFakeHost::new(true);
        assert!(uninstall_exit_code(&[OsString::from("/quiet")], &mut host).is_none());

        let args = vec![OsString::from("--uninstall"), OsString::from("/quiet")];
        let code = uninstall_exit_code(&args, &mut host).expect("quiet uninstall is dispatched");
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));
        assert!(host.notices.is_empty());
        assert_eq!(host.deferred.len(), 1);
    }
}
