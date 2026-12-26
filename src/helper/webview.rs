//! WebView2 loader/runtime discovery, local readiness page, configured
//! assistant URL, and JavaScript bridge.
//!
//! `WebView2Loader.dll` is located beside the helper executable (the deployed
//! install directory) and loaded dynamically with `LoadLibraryW`. Only the
//! required loader exports are resolved with `GetProcAddress`:
//! `GetAvailableCoreWebView2BrowserVersionString` for runtime detection and
//! `CreateCoreWebView2EnvironmentWithOptions` for creating the WebView2
//! environment. The typed COM interfaces and callback helpers come from
//! `webview2-com`.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoTaskMemPWSTR,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    ExecuteScriptCompletedHandler, NavigationCompletedEventHandler, NewWindowRequestedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND, RECT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW, SW_SHOWNORMAL,
};
use windows::core::{BOOL, HRESULT, Interface, PCSTR, PCWSTR, PWSTR};

use crate::shared;

use super::{WindowRole, record_diagnostic};

/// Test-only environment switch that suppresses the interactive WebView2
/// download prompt while exercising helper lifecycle behavior.
const SUPPRESS_PROMPT_ENV: &str = "HULK_SMASH_NO_WEBVIEW2_PROMPT";

type GetAvailableVersionFn = unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32;
type CreateEnvironmentWithOptionsFn =
    unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32;
type RawEntryProc = unsafe extern "system" fn() -> isize;

/// Result of attempting to start the embedded WebView2 assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartOutcome {
    Ready,
    MissingLoader,
    MissingRuntime,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingPrompt {
    None,
    Loader,
    Runtime,
}

struct Loader {
    module: HMODULE,
    get_available_version: GetAvailableVersionFn,
    create_environment: CreateEnvironmentWithOptionsFn,
}

impl Drop for Loader {
    fn drop(&mut self) {
        if !self.module.0.is_null() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

/// Minimal WebView2 host state for one native window (app shell or chat).
struct WebViewWindow {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    hwnd: HWND,
    assistant_navigated: bool,
}

impl Drop for WebViewWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

struct WebViewState {
    // Fields are taken explicitly in `Drop` so COM interface references are
    // released before the loader module is unloaded.
    loader: Option<Loader>,
    environment: Option<ICoreWebView2Environment>,
    app: Option<WebViewWindow>,
    chat: Option<WebViewWindow>,
}

impl WebViewState {
    fn window(&self, role: WindowRole) -> Option<&WebViewWindow> {
        match role {
            WindowRole::App => self.app.as_ref(),
            WindowRole::Chat => self.chat.as_ref(),
        }
    }

    fn window_mut(&mut self, role: WindowRole) -> Option<&mut WebViewWindow> {
        match role {
            WindowRole::App => self.app.as_mut(),
            WindowRole::Chat => self.chat.as_mut(),
        }
    }

    fn window_for_hwnd(&self, hwnd: HWND) -> Option<&WebViewWindow> {
        [self.app.as_ref(), self.chat.as_ref()]
            .into_iter()
            .flatten()
            .find(|window| window.hwnd == hwnd)
    }
}

impl Drop for WebViewState {
    fn drop(&mut self) {
        // Close controllers before releasing the shared environment and the
        // loader module that owns the WebView2 runtime exports.
        drop(self.chat.take());
        drop(self.app.take());
        drop(self.environment.take());
        drop(self.loader.take());
    }
}

thread_local! {
    static WEBVIEW_STATE: RefCell<Option<WebViewState>> = const { RefCell::new(None) };
    static PENDING_PROMPT: Cell<PendingPrompt> = const { Cell::new(PendingPrompt::None) };
    static PROMPT_SHOWN: Cell<bool> = const { Cell::new(false) };
}

/// Candidate locations for the deployed WebView2 loader, in priority order:
/// the helper executable directory first, then the installed app directory.
pub(crate) fn loader_candidates(exe_dir: &Path, local_app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = vec![exe_dir.join(shared::WEBVIEW2_LOADER_FILE_NAME)];
    if let Some(local) = local_app_data {
        let installed = shared::loader_path(local);
        if !candidates.iter().any(|candidate| candidate == &installed) {
            candidates.push(installed);
        }
    }
    candidates
}

/// Finds the first existing `WebView2Loader.dll` candidate.
pub(crate) fn locate_loader(exe_dir: &Path, local_app_data: Option<&Path>) -> Option<PathBuf> {
    loader_candidates(exe_dir, local_app_data)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn load_loader(path: &Path) -> Result<Loader, String> {
    let wide_path = wide_string(&path.to_string_lossy());
    let module = unsafe { LoadLibraryW(PCWSTR(wide_path.as_ptr())) }
        .map_err(|error| format!("LoadLibraryW({}) failed: {error}", path.display()))?;

    let version_proc = resolve_export(module, shared::WEBVIEW2_LOADER_EXPORT_VERSION);
    let create_proc = resolve_export(module, shared::WEBVIEW2_LOADER_EXPORT_CREATE_ENVIRONMENT);
    let (Some(version_proc), Some(create_proc)) = (version_proc, create_proc) else {
        unsafe {
            let _ = FreeLibrary(module);
        }
        return Err(format!(
            "{} does not export the required WebView2 loader functions",
            path.display()
        ));
    };

    // The loader DLL exports are C ABI functions with the signatures described
    // by the WebView2 loader header (`GetAvailableCoreWebView2BrowserVersionString`
    // and `CreateCoreWebView2EnvironmentWithOptions`).
    let get_available_version =
        unsafe { std::mem::transmute::<RawEntryProc, GetAvailableVersionFn>(version_proc) };
    let create_environment =
        unsafe { std::mem::transmute::<RawEntryProc, CreateEnvironmentWithOptionsFn>(create_proc) };

    Ok(Loader {
        module,
        get_available_version,
        create_environment,
    })
}

fn resolve_export(module: HMODULE, export_name: &str) -> Option<RawEntryProc> {
    let mut bytes = export_name.as_bytes().to_vec();
    bytes.push(0);
    unsafe { GetProcAddress(module, PCSTR::from_raw(bytes.as_ptr())) }
}

fn runtime_version(loader: &Loader) -> Result<String, String> {
    let mut raw: *mut u16 = ptr::null_mut();
    let hr = unsafe { (loader.get_available_version)(ptr::null(), &mut raw) };
    if hr < 0 || raw.is_null() {
        return Err(format!(
            "WebView2 Runtime is not available (HRESULT 0x{:08X})",
            hr as u32
        ));
    }
    let mut length = 0usize;
    unsafe {
        while *raw.add(length) != 0 {
            length += 1;
        }
        let slice = std::slice::from_raw_parts(raw, length);
        let version = String::from_utf16_lossy(slice);
        CoTaskMemFree(Some(raw.cast::<c_void>() as *const c_void));
        Ok(version)
    }
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_environment(
    loader: &Loader,
    user_data_dir: &Path,
) -> Result<ICoreWebView2Environment, String> {
    let user_data = wide_string(&user_data_dir.to_string_lossy());
    let create_fn = loader.create_environment;
    let slot: Rc<RefCell<Option<ICoreWebView2Environment>>> = Rc::new(RefCell::new(None));
    let slot_for_callback = Rc::clone(&slot);

    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            let hr = unsafe {
                create_fn(
                    ptr::null(),
                    user_data.as_ptr(),
                    ptr::null_mut(),
                    handler.as_raw(),
                )
            };
            if hr >= 0 {
                Ok(())
            } else {
                Err(webview2_com::Error::WindowsError(
                    windows::core::Error::from(HRESULT(hr)),
                ))
            }
        }),
        Box::new(move |error_code, environment| {
            error_code?;
            *slot_for_callback.borrow_mut() = environment;
            Ok(())
        }),
    )
    .map_err(|error| format!("CreateCoreWebView2EnvironmentWithOptions failed: {error}"))?;

    slot.borrow_mut()
        .take()
        .ok_or_else(|| "WebView2 environment callback returned no environment".to_owned())
}

fn create_controller(
    environment: &ICoreWebView2Environment,
    overlay: HWND,
) -> Result<ICoreWebView2Controller, String> {
    let environment = environment.clone();
    let slot: Rc<RefCell<Option<ICoreWebView2Controller>>> = Rc::new(RefCell::new(None));
    let slot_for_callback = Rc::clone(&slot);

    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            environment
                .CreateCoreWebView2Controller(overlay, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, controller| {
            error_code?;
            *slot_for_callback.borrow_mut() = controller;
            Ok(())
        }),
    )
    .map_err(|error| format!("CreateCoreWebView2Controller failed: {error}"))?;

    slot.borrow_mut()
        .take()
        .ok_or_else(|| "WebView2 controller callback returned no controller".to_owned())
}

fn configure_settings(webview: &ICoreWebView2) {
    if let Ok(settings) = unsafe { webview.Settings() } {
        unsafe {
            let _ = settings.SetAreDevToolsEnabled(false);
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
            let _ = settings.SetIsZoomControlEnabled(false);
            let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
            let _ = settings.SetIsBuiltInErrorPageEnabled(false);
        }
    }
}

fn attach_event_handlers(webview: &ICoreWebView2, role: WindowRole) -> Result<(), String> {
    let message_handler = WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
        if let Some(args) = args {
            let mut json = PWSTR::null();
            if unsafe { args.WebMessageAsJson(&mut json) }.is_ok() && !json.is_null() {
                let message = CoTaskMemPWSTR::from(json).to_string();
                handle_bridge_message(role, &message);
            }
        }
        Ok(())
    }));
    let mut message_token = 0_i64;
    unsafe { webview.add_WebMessageReceived(&message_handler, &mut message_token) }
        .map_err(|error| format!("add_WebMessageReceived failed: {error}"))?;

    let navigation_handler = NavigationCompletedEventHandler::create(Box::new(|_sender, args| {
        let mut success = false;
        if let Some(args) = args {
            let mut is_success = BOOL(0);
            if unsafe { args.IsSuccess(&mut is_success) }.is_ok() {
                success = is_success.as_bool();
            }
        }
        record_diagnostic(if success {
            shared::DIAG_EVENT_WEBVIEW_NAVIGATION_OK
        } else {
            shared::DIAG_EVENT_WEBVIEW_NAVIGATION_FAILED
        });
        Ok(())
    }));
    let mut navigation_token = 0_i64;
    unsafe { webview.add_NavigationCompleted(&navigation_handler, &mut navigation_token) }
        .map_err(|error| format!("add_NavigationCompleted failed: {error}"))?;

    let new_window_handler = NewWindowRequestedEventHandler::create(Box::new(|_sender, args| {
        if let Some(args) = args {
            let mut uri = PWSTR::null();
            if unsafe { args.Uri(&mut uri) }.is_ok() && !uri.is_null() {
                let uri = CoTaskMemPWSTR::from(uri).to_string();
                let _ = open_external_url(&uri);
            }
            let _ = unsafe { args.SetHandled(true) };
        }
        Ok(())
    }));
    let mut new_window_token = 0_i64;
    // External-link handling is best-effort; failing to attach it does not
    // prevent the assistant from working.
    let _ = unsafe { webview.add_NewWindowRequested(&new_window_handler, &mut new_window_token) };

    Ok(())
}

fn open_external_url(uri: &str) -> bool {
    if !(uri.starts_with("https://") || uri.starts_with("http://")) {
        return false;
    }
    let verb = wide_string(shared::SHELL_VERB_OPEN);
    let target = wide_string(uri);
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize > 32
}

fn add_init_script(webview: &ICoreWebView2, script: &str) -> Result<(), String> {
    let webview = webview.clone();
    let script = script.to_owned();
    AddScriptToExecuteOnDocumentCreatedCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            let script = CoTaskMemPWSTR::from(script.as_str());
            unsafe {
                webview.AddScriptToExecuteOnDocumentCreated(*script.as_ref().as_pcwstr(), &handler)
            }
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(|error_code, _id| error_code),
    )
    .map_err(|error| format!("AddScriptToExecuteOnDocumentCreated failed: {error}"))
}

fn navigate_to_string(webview: &ICoreWebView2, html: &str) -> Result<(), String> {
    let html = wide_string(html);
    unsafe { webview.NavigateToString(PCWSTR(html.as_ptr())) }
        .map_err(|error| format!("NavigateToString failed: {error}"))
}

fn navigate_to_url(webview: &ICoreWebView2, url: &str) -> Result<(), String> {
    let wide = wide_string(url);
    unsafe { webview.Navigate(PCWSTR(wide.as_ptr())) }
        .map_err(|error| format!("Navigate({url}) failed: {error}"))
}

fn overlay_bounds(overlay: HWND) -> RECT {
    let mut client = RECT::default();
    if unsafe { GetClientRect(overlay, &mut client) }.is_err() {
        return RECT {
            left: 0,
            top: 0,
            right: shared::OVERLAY_WIDTH,
            bottom: shared::OVERLAY_HEIGHT,
        };
    }
    RECT {
        left: 0,
        top: 0,
        right: client.right,
        bottom: client.bottom,
    }
}

fn mark_missing(prompt: PendingPrompt, diagnostic: &str) {
    PENDING_PROMPT.with(|cell| cell.set(prompt));
    record_diagnostic(diagnostic);
}

fn mark_failed() {
    record_diagnostic(shared::DIAG_EVENT_WEBVIEW_START_FAILED);
}

/// Builds the assistant URL for a native host window. Window A loads the app
/// shell only; Window B loads the chat thread and composer only. Both share the
/// same origin and user-data folder so localStorage stays in sync.
pub(crate) fn assistant_url_for_role(role: WindowRole) -> String {
    format!("{}?mode={}", shared::ASSISTANT_URL, role.url_mode())
}

fn create_webview_window(
    environment: &ICoreWebView2Environment,
    hwnd: HWND,
) -> Result<WebViewWindow, String> {
    let controller = create_controller(environment, hwnd)?;
    let webview = match unsafe { controller.CoreWebView2() } {
        Ok(webview) => webview,
        Err(error) => {
            unsafe {
                let _ = controller.Close();
            }
            return Err(format!("CoreWebView2 failed: {error}"));
        }
    };

    let bounds = overlay_bounds(hwnd);
    unsafe {
        let _ = controller.SetBounds(bounds);
        let _ = controller.SetIsVisible(true);
        let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
    configure_settings(&webview);

    Ok(WebViewWindow {
        controller,
        webview,
        hwnd,
        assistant_navigated: false,
    })
}

fn setup_webview_window(role: WindowRole) -> Result<(), String> {
    let webview = WEBVIEW_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|state| state.window(role))
            .map(|window| window.webview.clone())
    });
    let Some(webview) = webview else {
        return Err(format!("missing WebView2 window for {role:?}"));
    };
    attach_event_handlers(&webview, role)?;
    add_init_script(&webview, &bridge_bootstrap_js())?;
    navigate_to_string(&webview, &readiness_page_html())
}

/// Locates/loads the deployed loader, checks the runtime, and creates the
/// two WebView2 controllers hosted in Window A (app shell) and Window B (chat
/// companion) using one shared environment/user-data folder. On missing
/// loader/runtime the pending prompt is remembered and shown once the overlay
/// pair is first opened.
pub(crate) fn start(app: HWND, chat: HWND, local_app_data: Option<&Path>) -> StartOutcome {
    if WEBVIEW_STATE.with(|cell| cell.borrow().is_some()) {
        return StartOutcome::Ready;
    }

    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    else {
        mark_missing(
            PendingPrompt::Loader,
            shared::DIAG_EVENT_WEBVIEW_LOADER_MISSING,
        );
        return StartOutcome::MissingLoader;
    };

    let Some(loader_path) = locate_loader(&exe_dir, local_app_data) else {
        mark_missing(
            PendingPrompt::Loader,
            shared::DIAG_EVENT_WEBVIEW_LOADER_MISSING,
        );
        return StartOutcome::MissingLoader;
    };

    start_with_loader_path(app, chat, &loader_path, local_app_data)
}

/// True while WebView2 controllers own the host window client areas.
pub(crate) fn is_ready() -> bool {
    WEBVIEW_STATE.with(|cell| cell.borrow().is_some())
}

/// Starts both WebView2 assistant windows using an explicit loader DLL path.
/// The production `start` resolves this path from the helper/install directory;
/// tests use the loader built by `webview2-com-sys`.
fn start_with_loader_path(
    app: HWND,
    chat: HWND,
    loader_path: &Path,
    local_app_data: Option<&Path>,
) -> StartOutcome {
    if WEBVIEW_STATE.with(|cell| cell.borrow().is_some()) {
        return StartOutcome::Ready;
    }

    let loader = match load_loader(loader_path) {
        Ok(loader) => loader,
        Err(_) => {
            mark_missing(
                PendingPrompt::Loader,
                shared::DIAG_EVENT_WEBVIEW_LOADER_MISSING,
            );
            return StartOutcome::MissingLoader;
        }
    };

    if runtime_version(&loader).is_err() {
        mark_missing(
            PendingPrompt::Runtime,
            shared::DIAG_EVENT_WEBVIEW_RUNTIME_MISSING,
        );
        return StartOutcome::MissingRuntime;
    }

    let Some(local_app_data) = local_app_data else {
        mark_failed();
        return StartOutcome::Failed;
    };
    let user_data_dir = shared::data_dir(local_app_data).join(shared::WEBVIEW2_USER_DATA_DIR_NAME);
    if std::fs::create_dir_all(&user_data_dir).is_err() {
        mark_failed();
        return StartOutcome::Failed;
    }

    let environment = match create_environment(&loader, &user_data_dir) {
        Ok(environment) => environment,
        Err(_) => {
            mark_failed();
            return StartOutcome::Failed;
        }
    };
    let app_window = match create_webview_window(&environment, app) {
        Ok(window) => window,
        Err(_) => {
            mark_failed();
            return StartOutcome::Failed;
        }
    };
    let chat_window = match create_webview_window(&environment, chat) {
        Ok(window) => window,
        Err(_) => {
            drop(app_window);
            mark_failed();
            return StartOutcome::Failed;
        }
    };

    let state = WebViewState {
        loader: Some(loader),
        environment: Some(environment),
        app: Some(app_window),
        chat: Some(chat_window),
    };
    WEBVIEW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

    let setup_result =
        setup_webview_window(WindowRole::App).and_then(|()| setup_webview_window(WindowRole::Chat));
    if setup_result.is_err() {
        shutdown();
        mark_failed();
        return StartOutcome::Failed;
    }

    record_diagnostic(shared::DIAG_EVENT_WEBVIEW_READY);
    StartOutcome::Ready
}

/// Updates the WebView2 child bounds to match a host window's client area.
pub(crate) fn sync_bounds(host: HWND) {
    let controller = WEBVIEW_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|state| state.window_for_hwnd(host))
            .map(|window| window.controller.clone())
    });
    let Some(controller) = controller else {
        return;
    };
    let bounds = overlay_bounds(host);
    unsafe {
        let _ = controller.SetBounds(bounds);
    }
}

/// Releases the WebView2 controller, interfaces, and loader module. Idempotent.
pub(crate) fn shutdown() {
    let state = WEBVIEW_STATE.with(|cell| cell.borrow_mut().take());
    drop(state);
}

/// Shows the Microsoft WebView2 download prompt once if the loader or runtime
/// was missing at startup. The prompt is opened off the UI thread so the
/// helper's control window and message loop remain responsive.
pub(crate) fn show_download_prompt_once() {
    let prompt = PENDING_PROMPT.with(|cell| cell.get());
    let message = match prompt {
        PendingPrompt::None => return,
        PendingPrompt::Loader => format!(
            "{}\r\n\r\n{}\r\n\r\n{}",
            shared::MSG_WEBVIEW2_LOADER_MISSING,
            shared::WEBVIEW2_DOWNLOAD_URL,
            shared::MSG_WEBVIEW2_DOWNLOAD_PROMPT
        ),
        PendingPrompt::Runtime => format!(
            "{}\r\n\r\n{}\r\n\r\n{}",
            shared::MSG_WEBVIEW2_RUNTIME_MISSING,
            shared::WEBVIEW2_DOWNLOAD_URL,
            shared::MSG_WEBVIEW2_DOWNLOAD_PROMPT
        ),
    };
    let already_shown = PROMPT_SHOWN.with(|shown| shown.replace(true));
    if already_shown {
        return;
    }
    if std::env::var_os(SUPPRESS_PROMPT_ENV).is_some() {
        return;
    }
    std::thread::spawn(move || show_download_prompt(&message));
}

fn show_download_prompt(message: &str) {
    let text = wide_string(message);
    let caption = wide_string(shared::PRODUCT_NAME);
    let choice = unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND,
        )
    };
    if choice == IDYES {
        let verb = wide_string(shared::SHELL_VERB_OPEN);
        let url = wide_string(shared::WEBVIEW2_DOWNLOAD_URL);
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(url.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

/// Bridge message posted by the local readiness page or assistant page.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BridgeMessage {
    Ready { title: String },
    TypingCheck { ok: bool, text: String },
    Read { text: String },
    Sent { text: String },
    Error { message: String },
    SetAppOpacity { value: f64 },
    SetChatOpacity { value: f64 },
    HideWindow,
    ToggleSize,
    Unknown,
}

/// Parses a message received through `window.chrome.webview.postMessage`.
/// Both direct objects and JSON-string messages are accepted.
pub(crate) fn parse_bridge_message(json: &str) -> BridgeMessage {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return BridgeMessage::Unknown;
    };
    let value = match value {
        serde_json::Value::String(inner) => {
            serde_json::from_str::<serde_json::Value>(&inner).unwrap_or(serde_json::Value::Null)
        }
        other => other,
    };
    let Some(object) = value.as_object() else {
        return BridgeMessage::Unknown;
    };
    let kind = object.get("type").and_then(serde_json::Value::as_str);
    match kind {
        Some("ready") => BridgeMessage::Ready {
            title: string_field(object.get("title")),
        },
        Some("typing_check") => BridgeMessage::TypingCheck {
            ok: object
                .get("ok")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            text: string_field(object.get("text")),
        },
        Some("read") => BridgeMessage::Read {
            text: string_field(object.get("text")),
        },
        Some("sent") => BridgeMessage::Sent {
            text: string_field(object.get("text")),
        },
        Some("error") => BridgeMessage::Error {
            message: string_field(object.get("message")),
        },
        Some("set_app_opacity") => match object.get("value").and_then(serde_json::Value::as_f64) {
            Some(value) if value.is_finite() => BridgeMessage::SetAppOpacity { value },
            _ => BridgeMessage::Unknown,
        },
        Some("set_chat_opacity") => match object.get("value").and_then(serde_json::Value::as_f64) {
            Some(value) if value.is_finite() => BridgeMessage::SetChatOpacity { value },
            _ => BridgeMessage::Unknown,
        },
        Some("hide_window") => BridgeMessage::HideWindow,
        Some("toggle_size") => BridgeMessage::ToggleSize,
        _ => BridgeMessage::Unknown,
    }
}

fn string_field(value: Option<&serde_json::Value>) -> String {
    value
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn handle_bridge_message(role: WindowRole, json: &str) {
    match parse_bridge_message(json) {
        BridgeMessage::Ready { .. } => {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_READY);
        }
        BridgeMessage::TypingCheck { ok: true, .. } => {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_TYPING_CHECK_OK);
            navigate_to_assistant_if_needed(role);
        }
        BridgeMessage::TypingCheck { ok: false, .. } => {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_TYPING_CHECK_FAILED);
        }
        BridgeMessage::Read { .. } => record_diagnostic(shared::DIAG_EVENT_WEBVIEW_READ),
        BridgeMessage::Sent { .. } => record_diagnostic(shared::DIAG_EVENT_WEBVIEW_SENT),
        BridgeMessage::Error { .. } => {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_BRIDGE_ERROR);
        }
        BridgeMessage::SetAppOpacity { value } => {
            super::apply_app_opacity(value);
        }
        BridgeMessage::SetChatOpacity { value } => {
            super::apply_chat_opacity(value);
        }
        BridgeMessage::HideWindow => {
            super::hide_overlay();
        }
        BridgeMessage::ToggleSize => {
            super::toggle_overlay_size();
        }
        BridgeMessage::Unknown => {}
    }
}

fn navigate_to_assistant_if_needed(role: WindowRole) {
    let webview = WEBVIEW_STATE.with(|cell| {
        let mut borrowed = cell.borrow_mut();
        let state = borrowed.as_mut()?;
        let window = state.window_mut(role)?;
        if window.assistant_navigated {
            return None;
        }
        window.assistant_navigated = true;
        Some(window.webview.clone())
    });
    let Some(webview) = webview else {
        return;
    };
    let url = assistant_url_for_role(role);
    match navigate_to_url(&webview, &url) {
        Ok(()) => record_diagnostic(shared::DIAG_EVENT_WEBVIEW_ASSISTANT_NAVIGATION),
        Err(_) => record_diagnostic(shared::DIAG_EVENT_WEBVIEW_ASSISTANT_NAVIGATION_FAILED),
    }
}

fn execute_bridge_js_for(role: WindowRole, script: &str) -> bool {
    let Some(webview) = WEBVIEW_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|state| state.window(role))
            .map(|window| window.webview.clone())
    }) else {
        return false;
    };
    let script = wide_string(script);
    let handler = ExecuteScriptCompletedHandler::create(Box::new(|error_code, _result| {
        if error_code.is_err() {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_BRIDGE_ERROR);
        }
        Ok(())
    }));
    match unsafe { webview.ExecuteScript(PCWSTR(script.as_ptr()), &handler) } {
        Ok(()) => true,
        Err(_) => {
            record_diagnostic(shared::DIAG_EVENT_WEBVIEW_BRIDGE_ERROR);
            false
        }
    }
}

fn execute_bridge_js(script: &str) -> bool {
    execute_bridge_js_for(WindowRole::App, script)
}

fn json_js_string(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_else(|_| "\"\"".to_owned())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Builds the JavaScript call that inserts text through the bridge for the
/// local readiness diagnostic page. Runtime keyboard input is handled natively
/// by WebView2 and is never forwarded from the Win32 keyboard hook.
#[allow(dead_code)]
pub(crate) fn js_insert_text(text: &str) -> String {
    format!(
        "window.{} && window.{}.insert({});",
        shared::WEBVIEW2_BRIDGE_OBJECT,
        shared::WEBVIEW2_BRIDGE_OBJECT,
        json_js_string(text)
    )
}

pub(crate) fn js_request_send() -> String {
    format!(
        "window.{} && window.{}.send();",
        shared::WEBVIEW2_BRIDGE_OBJECT,
        shared::WEBVIEW2_BRIDGE_OBJECT
    )
}

pub(crate) fn js_request_read() -> String {
    format!(
        "window.{} && window.{}.reportRead();",
        shared::WEBVIEW2_BRIDGE_OBJECT,
        shared::WEBVIEW2_BRIDGE_OBJECT
    )
}

pub(crate) fn js_request_focus() -> String {
    format!(
        "window.{} && window.{}.focus();",
        shared::WEBVIEW2_BRIDGE_OBJECT,
        shared::WEBVIEW2_BRIDGE_OBJECT
    )
}

pub(crate) fn js_scroll_page(delta: i32) -> String {
    format!(
        "window.{} && window.{}.scroll({});",
        shared::WEBVIEW2_BRIDGE_OBJECT,
        shared::WEBVIEW2_BRIDGE_OBJECT,
        delta
    )
}

#[allow(dead_code)]
pub(crate) fn request_send() -> bool {
    execute_bridge_js(&js_request_send())
}

#[allow(dead_code)]
pub(crate) fn request_read() -> bool {
    execute_bridge_js(&js_request_read())
}

#[allow(dead_code)]
pub(crate) fn request_focus() -> bool {
    execute_bridge_js(&js_request_focus())
}

/// Moves keyboard focus to the requested WebView2 controller so typed input
/// reaches the embedded page after a host window is brought to the foreground.
pub(crate) fn focus_controller(role: WindowRole) -> bool {
    let controller = WEBVIEW_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|state| state.window(role))
            .map(|window| window.controller.clone())
    });
    let Some(controller) = controller else {
        return false;
    };
    unsafe {
        controller
            .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            .is_ok()
    }
}

/// Dispatches the page's chat-focus event and directly focuses the active chat
/// composer input so `Ctrl+Shift+B` lets the user start typing immediately.
pub(crate) fn js_focus_chat() -> String {
    r#"(function () {
  window.dispatchEvent(new CustomEvent('hulk-focus-chat'));
  var candidates = [
    document.getElementById('userMessageInput'),
    document.getElementById('adminMessageInput')
  ];
  for (var i = 0; i < candidates.length; i++) {
    var el = candidates[i];
    if (el && !el.disabled && el.getClientRects().length > 0) {
      try { el.scrollIntoView({ block: 'nearest' }); } catch (error) {}
      el.focus();
      return true;
    }
  }
  return false;
})();"#
        .to_owned()
}

pub(crate) fn focus_chat_input() -> bool {
    execute_bridge_js_for(WindowRole::Chat, &js_focus_chat())
}

#[allow(dead_code)]
pub(crate) fn scroll_page(delta: i32) -> bool {
    execute_bridge_js(&js_scroll_page(delta))
}

const BRIDGE_BOOTSTRAP_TEMPLATE: &str = r#"(function () {
  var bridgeName = "__BRIDGE__";
  if (window[bridgeName]) { return; }
  function isEditable(el) {
    if (!el) { return false; }
    var tag = (el.tagName || '').toLowerCase();
    return tag === 'textarea' || tag === 'input' || el.isContentEditable === true;
  }
  function findEditable() {
    var active = document.activeElement;
    if (isEditable(active)) { return active; }
    var candidates = document.querySelectorAll('textarea, input[type="text"], input[type="search"], input:not([type]), [contenteditable="true"], [contenteditable=""]');
    for (var i = 0; i < candidates.length; i++) {
      var candidate = candidates[i];
      if (!candidate.disabled && !candidate.readOnly) { return candidate; }
    }
    return null;
  }
  function post(message) {
    try {
      if (window.chrome && window.chrome.webview) { window.chrome.webview.postMessage(message); }
    } catch (error) {}
  }
  var bridge = {
    insert: function (text) {
      text = String(text == null ? '' : text);
      var el = findEditable();
      if (!el) { return false; }
      if (el.isContentEditable) {
        el.focus();
        var inserted = false;
        try { inserted = document.execCommand('insertText', false, text); } catch (error) { inserted = false; }
        if (!inserted) { el.textContent = (el.textContent || '') + text; }
        el.dispatchEvent(new Event('input', { bubbles: true }));
        return true;
      }
      var start = typeof el.selectionStart === 'number' ? el.selectionStart : el.value.length;
      var end = typeof el.selectionEnd === 'number' ? el.selectionEnd : el.value.length;
      el.value = el.value.slice(0, start) + text + el.value.slice(end);
      var cursor = start + text.length;
      try { if (typeof el.setSelectionRange === 'function') { el.setSelectionRange(cursor, cursor); } } catch (error) {}
      el.dispatchEvent(new Event('input', { bubbles: true }));
      return true;
    },
    read: function () {
      var el = findEditable();
      if (el) { return el.isContentEditable ? (el.innerText || '') : (el.value || ''); }
      return document.body ? (document.body.innerText || '') : '';
    },
    focus: function () {
      var el = findEditable();
      if (!el) { return false; }
      el.focus();
      return document.activeElement === el;
    },
    scroll: function (delta) {
      var amount = typeof delta === 'number' ? delta : 240;
      if (typeof window.scrollBy === 'function') { window.scrollBy(0, amount); }
      else if (document.documentElement) { document.documentElement.scrollTop += amount; }
      return true;
    },
    send: function () {
      var el = findEditable();
      var text = bridge.read();
      if (el && el.form && typeof el.form.requestSubmit === 'function') {
        el.form.requestSubmit();
      } else {
        var target = el || document.body || document.documentElement;
        if (target) {
          target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true, cancelable: true }));
        }
      }
      post({ type: 'sent', text: text });
      return true;
    },
    reportRead: function () {
      var text = bridge.read();
      post({ type: 'read', text: text });
      return text;
    },
    receiveText: function (text) { return bridge.insert(text); }
  };
  window[bridgeName] = bridge;
  function announce() {
    post({ type: 'ready', title: document.title || '' });
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', announce, { once: true });
  } else {
    announce();
  }
})();"#;

const READINESS_PAGE_TEMPLATE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>__PRODUCT__ readiness</title>
<style>
  body { background: #181a1c; color: #f0f0f0; font-family: "Segoe UI", sans-serif; margin: 16px; }
  h1 { font-size: 20px; margin: 0 0 8px; }
  p { font-size: 14px; line-height: 1.4; }
  label { display: block; margin: 12px 0 4px; font-size: 13px; }
  textarea { box-sizing: border-box; width: 100%; min-height: 110px; background: #24272b; color: #f0f0f0; border: 1px solid #4a4f55; padding: 8px; font: inherit; }
  button { margin: 8px 8px 0 0; padding: 6px 12px; background: #2f6f4e; color: #ffffff; border: 0; cursor: pointer; }
  pre { white-space: pre-wrap; word-break: break-word; background: #202327; padding: 8px; font-size: 12px; }
</style>
</head>
<body>
<h1>__PRODUCT__</h1>
<p id="hulk-smash-status">Checking local assistant readiness...</p>
<label for="hulk-smash-input">Typing check input</label>
<textarea id="hulk-smash-input" rows="5" spellcheck="false"></textarea>
<div>
  <button id="hulk-smash-check" type="button">Run typing check</button>
</div>
<pre id="hulk-smash-output"></pre>
<script>
(function () {
  function post(message) {
    try { if (window.chrome && window.chrome.webview) { window.chrome.webview.postMessage(message); } } catch (error) {}
  }
  function runCheck() {
    try {
      var bridge = window['__BRIDGE__'];
      var input = document.getElementById('hulk-smash-input');
      if (!bridge || !input) {
        post({ type: 'typing_check', ok: false, text: 'bridge unavailable' });
        return;
      }
      input.value = '';
      var focused = bridge.focus();
      var inserted = bridge.insert('__PRODUCT__ readiness check');
      bridge.scroll(24);
      var text = bridge.read();
      var ok = focused && inserted && text.indexOf('readiness check') !== -1;
      document.getElementById('hulk-smash-status').textContent = ok ? 'Local readiness check passed.' : 'Local readiness check failed.';
      document.getElementById('hulk-smash-output').textContent = text;
      post({ type: 'typing_check', ok: ok, text: text });
    } catch (error) {
      post({ type: 'typing_check', ok: false, text: String(error) });
    }
  }
  document.getElementById('hulk-smash-check').addEventListener('click', runCheck);
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', runCheck, { once: true });
  } else {
    runCheck();
  }
})();
</script>
</body>
</html>
"##;

/// Returns the bridge bootstrap script injected into every document.
pub(crate) fn bridge_bootstrap_js() -> String {
    BRIDGE_BOOTSTRAP_TEMPLATE.replace("__BRIDGE__", shared::WEBVIEW2_BRIDGE_OBJECT)
}

/// Returns the local readiness/typing-check page shown before the configured
/// assistant URL loads.
pub(crate) fn readiness_page_html() -> String {
    READINESS_PAGE_TEMPLATE
        .replace("__PRODUCT__", shared::PRODUCT_NAME)
        .replace("__BRIDGE__", shared::WEBVIEW2_BRIDGE_OBJECT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_candidates_prefer_helper_directory_and_fallback_to_install_dir() {
        let exe_dir = Path::new(r"C:\Example\app");
        let local = Path::new(r"C:\Users\Example\AppData\Local");
        let candidates = loader_candidates(exe_dir, Some(local));
        assert_eq!(
            candidates[0],
            exe_dir.join(shared::WEBVIEW2_LOADER_FILE_NAME)
        );
        assert_eq!(candidates[1], shared::loader_path(local));

        let same_dir_local = Path::new(r"C:\Example");
        // install_root(local) = C:\Example\HulkSmash, so app differs from exe_dir.
        let candidates = loader_candidates(exe_dir, Some(same_dir_local));
        assert_eq!(candidates.len(), 2);
        assert_ne!(candidates[0], candidates[1]);

        let no_local = loader_candidates(exe_dir, None);
        assert_eq!(no_local.len(), 1);
    }

    #[test]
    fn locate_loader_returns_existing_candidate_only() {
        let unique = format!(
            "hulk-smash-webview-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        );
        let root = std::env::temp_dir().join(unique);
        let exe_dir = root.join("exe");
        let local = root.join("local");
        std::fs::create_dir_all(&exe_dir).expect("create exe dir");
        std::fs::create_dir_all(shared::app_dir(&local)).expect("create installed app dir");

        assert!(locate_loader(&exe_dir, Some(&local)).is_none());

        let installed = shared::loader_path(&local);
        std::fs::write(&installed, b"placeholder").expect("seed installed loader");
        assert_eq!(
            locate_loader(&exe_dir, Some(&local)),
            Some(installed.clone())
        );

        let beside_helper = exe_dir.join(shared::WEBVIEW2_LOADER_FILE_NAME);
        std::fs::write(&beside_helper, b"placeholder").expect("seed beside-helper loader");
        assert_eq!(
            locate_loader(&exe_dir, Some(&local)),
            Some(beside_helper.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_loader_rejects_missing_file_and_missing_exports() {
        let missing = std::env::temp_dir().join(format!(
            "hulk-smash-missing-loader-{}.dll",
            std::process::id()
        ));
        assert!(load_loader(&missing).is_err());

        // An existing DLL without the WebView2 loader exports must be rejected
        // rather than treated as a usable loader.
        let kernel32 = Path::new(r"C:\Windows\System32\kernel32.dll");
        if kernel32.is_file() {
            assert!(load_loader(kernel32).is_err());
        }
    }

    fn built_loader_path() -> Option<PathBuf> {
        // webview2-com-sys copies the x64 WebView2Loader.dll into this
        // package's build directory during the build. Locate that built DLL
        // without relying on the current executable's directory.
        let out_dir = Path::new(env!("OUT_DIR"));
        let build_root = out_dir
            .ancestors()
            .find(|directory| directory.join("webview2-com-sys").is_dir())?
            .to_path_buf();
        let mut roots = vec![build_root.join("webview2-com-sys")];
        if let Ok(entries) = std::fs::read_dir(&build_root) {
            roots.extend(entries.flatten().filter_map(|entry| {
                let name = entry.file_name();
                name.to_str()
                    .is_some_and(|value| value.starts_with("webview2-com-sys"))
                    .then(|| entry.path())
            }));
        }
        for root in roots {
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let candidate = entry
                        .path()
                        .join("out")
                        .join("x64")
                        .join("WebView2Loader.dll");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            let direct = root.join("out").join("x64").join("WebView2Loader.dll");
            if direct.is_file() {
                return Some(direct);
            }
        }
        None
    }

    #[test]
    fn real_deployed_loader_probe_reports_runtime_present_or_absent() {
        let Some(loader_path) = built_loader_path() else {
            return;
        };
        let loader = load_loader(&loader_path).expect("load built WebView2Loader.dll");
        match runtime_version(&loader) {
            Ok(version) => {
                assert!(
                    version.chars().next().is_some_and(|ch| ch.is_ascii_digit()),
                    "unexpected runtime version string: {version:?}"
                );
            }
            Err(detail) => {
                assert!(
                    detail.contains("HRESULT"),
                    "unexpected runtime error: {detail}"
                );
            }
        }
    }

    #[test]
    fn webview_start_creates_controller_with_present_runtime_or_reports_missing() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        let Some(loader_path) = built_loader_path() else {
            return;
        };
        let loader = load_loader(&loader_path).expect("load built WebView2Loader.dll");
        let runtime_present = runtime_version(&loader).is_ok();
        drop(loader);

        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr.is_err() {
            return;
        }

        let class = wide_string("STATIC");
        let app_title = wide_string("Hulk-Smash WebView2 app test host");
        let chat_title = wide_string("Hulk-Smash WebView2 chat test host");
        let app = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(app_title.as_ptr()),
                WS_POPUP,
                0,
                0,
                640,
                480,
                None,
                None,
                None,
                None,
            )
        };
        let Ok(app) = app else {
            unsafe { CoUninitialize() };
            return;
        };
        let chat = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(chat_title.as_ptr()),
                WS_POPUP,
                0,
                0,
                420,
                560,
                None,
                None,
                None,
                None,
            )
        };
        let Ok(chat) = chat else {
            unsafe {
                let _ = DestroyWindow(app);
                CoUninitialize();
            }
            return;
        };

        let unique = format!(
            "hulk-smash-webview-start-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        );
        let local = std::env::temp_dir().join(unique);
        let outcome = start_with_loader_path(app, chat, &loader_path, Some(&local));
        if runtime_present {
            assert_eq!(outcome, StartOutcome::Ready);
            assert!(WEBVIEW_STATE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .is_some_and(|state| state.app.is_some() && state.chat.is_some())
            }));
            shutdown();
            assert!(WEBVIEW_STATE.with(|cell| cell.borrow().is_none()));
        } else {
            assert_eq!(outcome, StartOutcome::MissingRuntime);
            assert_eq!(
                PENDING_PROMPT.with(|cell| cell.get()),
                PendingPrompt::Runtime
            );
        }
        shutdown();
        unsafe {
            let _ = DestroyWindow(app);
            let _ = DestroyWindow(chat);
            CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn assistant_urls_request_shell_and_chat_modes() {
        assert_eq!(
            assistant_url_for_role(WindowRole::App),
            format!("{}?mode=shell", shared::ASSISTANT_URL)
        );
        assert_eq!(
            assistant_url_for_role(WindowRole::Chat),
            format!("{}?mode=chat", shared::ASSISTANT_URL)
        );
    }

    #[test]
    fn bridge_js_uses_central_namespace_and_escapes_text() {
        let text = "hello \"quoted\"\nline\u{2028}end";
        let script = js_insert_text(text);
        assert!(script.starts_with(&format!(
            "window.{} && window.{}.insert(",
            shared::WEBVIEW2_BRIDGE_OBJECT,
            shared::WEBVIEW2_BRIDGE_OBJECT
        )));
        assert!(script.contains("\\\"quoted\\\""));
        assert!(script.contains("\\nline"));
        assert!(script.contains("\\u2028"));
        assert!(!script.contains('\u{2028}'));

        assert!(js_request_send().contains(".send();"));
        assert!(js_request_read().contains(".reportRead();"));
        assert!(js_request_focus().contains(".focus();"));
        assert!(js_scroll_page(-240).contains(".scroll(-240);"));
        let chat_focus = js_focus_chat();
        assert!(chat_focus.contains("hulk-focus-chat"));
        assert!(chat_focus.contains("scrollIntoView"));
        assert!(chat_focus.contains(".focus();"));
    }

    #[test]
    fn bridge_messages_parse_objects_and_encoded_strings() {
        assert_eq!(
            parse_bridge_message(r#"{"type":"ready","title":"Hulk-Smash"}"#),
            BridgeMessage::Ready {
                title: "Hulk-Smash".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#""{\"type\":\"typing_check\",\"ok\":true,\"text\":\"typed\"}""#),
            BridgeMessage::TypingCheck {
                ok: true,
                text: "typed".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"typing_check","ok":false,"text":"missing"}"#),
            BridgeMessage::TypingCheck {
                ok: false,
                text: "missing".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"read","text":"abc"}"#),
            BridgeMessage::Read {
                text: "abc".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"sent","text":"abc"}"#),
            BridgeMessage::Sent {
                text: "abc".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"error","message":"boom"}"#),
            BridgeMessage::Error {
                message: "boom".to_owned()
            }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_app_opacity","value":0.55}"#),
            BridgeMessage::SetAppOpacity { value: 0.55 }
        );
        assert_eq!(
            parse_bridge_message(r#""{\"type\":\"set_app_opacity\",\"value\":0.4}""#),
            BridgeMessage::SetAppOpacity { value: 0.4 }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_app_opacity"}"#),
            BridgeMessage::Unknown
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_app_opacity","value":"0.5"}"#),
            BridgeMessage::Unknown
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_chat_opacity","value":0.55}"#),
            BridgeMessage::SetChatOpacity { value: 0.55 }
        );
        assert_eq!(
            parse_bridge_message(r#""{\"type\":\"set_chat_opacity\",\"value\":0.4}""#),
            BridgeMessage::SetChatOpacity { value: 0.4 }
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_chat_opacity"}"#),
            BridgeMessage::Unknown
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"set_chat_opacity","value":"0.5"}"#),
            BridgeMessage::Unknown
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"hide_window"}"#),
            BridgeMessage::HideWindow
        );
        assert_eq!(
            parse_bridge_message(r#""{\"type\":\"toggle_size\"}""#),
            BridgeMessage::ToggleSize
        );
        assert_eq!(parse_bridge_message("not json"), BridgeMessage::Unknown);
        assert_eq!(
            parse_bridge_message(r#"{"type":"other"}"#),
            BridgeMessage::Unknown
        );
    }

    #[test]
    fn readiness_page_and_bootstrap_include_bridge_helpers() {
        let bootstrap = bridge_bootstrap_js();
        assert!(bootstrap.contains(shared::WEBVIEW2_BRIDGE_OBJECT));
        for helper in [
            "insert:",
            "read:",
            "focus:",
            "scroll:",
            "send:",
            "reportRead:",
        ] {
            assert!(bootstrap.contains(helper), "missing bridge helper {helper}");
        }
        let page = readiness_page_html();
        assert!(page.contains(shared::PRODUCT_NAME));
        assert!(page.contains(shared::WEBVIEW2_BRIDGE_OBJECT));
        assert!(page.contains("hulk-smash-input"));
        assert!(page.contains("typing_check"));
        assert!(!page.contains("__PRODUCT__"));
        assert!(!page.contains("__BRIDGE__"));
    }

    #[test]
    fn shared_webview_constants_define_official_download_and_exports() {
        assert_eq!(
            shared::WEBVIEW2_LOADER_EXPORT_VERSION,
            "GetAvailableCoreWebView2BrowserVersionString"
        );
        assert_eq!(
            shared::WEBVIEW2_LOADER_EXPORT_CREATE_ENVIRONMENT,
            "CreateCoreWebView2EnvironmentWithOptions"
        );
        assert!(shared::WEBVIEW2_DOWNLOAD_URL.starts_with("https://"));
        assert!(shared::WEBVIEW2_DOWNLOAD_URL.contains("microsoft.com"));
        assert!(shared::MSG_WEBVIEW2_LOADER_MISSING.contains("WebView2Loader.dll"));
        assert!(shared::MSG_WEBVIEW2_RUNTIME_MISSING.contains("WebView2 Runtime"));
    }

    #[test]
    fn keyboard_text_forwarding_is_not_part_of_runtime_bridge() {
        super::super::input::uninstall_hook();
        assert!(!overlay_active_for_test());
    }

    fn overlay_active_for_test() -> bool {
        super::super::input::overlay_active()
    }

    #[test]
    fn hmodule_and_window_types_compile_for_prompt_and_hooks() {
        // Documents that the loader module handle is accepted by the prompt
        // and hook paths without loading any target payload.
        let _ = std::mem::size_of::<HMODULE>();
        let _ = std::mem::size_of::<HWND>();
    }
}
