//! Keyboard hook, clipboard capture, key/text translation, and forwarding to
//! the active overlay's WebView2 bridge.
//!
//! A `WH_KEYBOARD_LL` hook is installed on the helper UI thread. It only routes
//! text while the overlay is visible (`overlay_active`), ignores injected
//! events, translates printable keys with the foreground keyboard layout via
//! `ToUnicodeEx`, and captures `Ctrl+V` clipboard text through
//! `CF_UNICODETEXT`. Captured text is forwarded through `webview::forward_text`
//! and the hook always calls `CallNextHookEx`; target applications are never
//! modified.

use std::cell::Cell;

use windows::Win32::Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VIRTUAL_KEY, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::shared;

use super::record_diagnostic;

thread_local! {
    static OVERLAY_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static OVERLAY_HWND: Cell<isize> = const { Cell::new(0) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
}

/// Updates whether the overlay currently accepts forwarded input.
pub(crate) fn set_overlay_active(active: bool, overlay: HWND) {
    OVERLAY_ACTIVE.with(|flag| flag.set(active));
    OVERLAY_HWND.with(|handle| handle.set(if active { overlay.0 as isize } else { 0 }));
}

/// True while the overlay is visible and accepting input.
pub(crate) fn overlay_active() -> bool {
    OVERLAY_ACTIVE.with(|flag| flag.get())
}

/// Installs the low-level keyboard hook on the calling (UI) thread.
/// Idempotent.
pub(crate) fn install_hook(_control: HWND) -> bool {
    if HOOK.with(|cell| cell.get()) != 0 {
        return true;
    }
    let module: Option<HINSTANCE> = unsafe { GetModuleHandleW(None) }.ok().map(Into::into);
    match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), module, 0) } {
        Ok(hook) => {
            HOOK.with(|cell| cell.set(hook.0 as isize));
            record_diagnostic(shared::DIAG_EVENT_HOOK_INSTALLED);
            true
        }
        Err(_) => {
            record_diagnostic(shared::DIAG_EVENT_HOOK_FAILED);
            false
        }
    }
}

/// Removes any installed keyboard hook during helper shutdown. Idempotent.
pub(crate) fn uninstall_hook() {
    let raw = HOOK.with(|cell| cell.replace(0));
    OVERLAY_ACTIVE.with(|flag| flag.set(false));
    OVERLAY_HWND.with(|handle| handle.set(0));
    if raw != 0 {
        let hook = HHOOK(raw as *mut core::ffi::c_void);
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
        record_diagnostic(shared::DIAG_EVENT_HOOK_UNINSTALLED);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyRoute {
    Ignore,
    ClipboardPaste,
    TypeText,
}

/// Decides whether a keyboard event should be translated, treated as a
/// clipboard paste, or ignored. Only overlay-active, non-injected key-down
/// events are eligible; Ctrl/Alt/Win combinations other than Ctrl+V are not
/// treated as typed text.
fn classify_key(
    message: u32,
    virtual_key: u32,
    injected: bool,
    overlay_active: bool,
    ctrl_down: bool,
    alt_down: bool,
    win_down: bool,
) -> KeyRoute {
    if !overlay_active || injected {
        return KeyRoute::Ignore;
    }
    if message != WM_KEYDOWN && message != WM_SYSKEYDOWN {
        return KeyRoute::Ignore;
    }
    if virtual_key == u32::from(VK_V.0) && ctrl_down && !alt_down && !win_down {
        return KeyRoute::ClipboardPaste;
    }
    if ctrl_down || alt_down || win_down {
        return KeyRoute::Ignore;
    }
    KeyRoute::TypeText
}

fn key_is_down(key: VIRTUAL_KEY) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(key.0)) } as u16 & 0x8000) != 0
}

/// Translates a virtual key/scan code to text using the active keyboard layout.
fn translate_key(virtual_key: u32, scan_code: u32) -> Option<String> {
    let mut key_state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut key_state) }.is_err() {
        return None;
    }
    // Low-level hooks observe the event before the target receives it, so make
    // the key-down bit explicit for the key being translated.
    if (virtual_key as usize) < key_state.len() {
        key_state[virtual_key as usize] |= 0x80;
    }
    let mut buffer = [0u16; 16];
    let layout = Some(unsafe { GetKeyboardLayout(0) });
    let count = unsafe { ToUnicodeEx(virtual_key, scan_code, &key_state, &mut buffer, 0, layout) };
    if count <= 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..count as usize]);
    let filtered: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    (!filtered.is_empty()).then_some(filtered)
}

/// Reads Unicode text from the clipboard without clearing or modifying it.
fn read_clipboard_text() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)) }.is_err() {
        return None;
    }
    unsafe { OpenClipboard(None) }.ok()?;
    let result = read_open_clipboard_text();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn read_open_clipboard_text() -> Option<String> {
    let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT.0)) }.ok()?;
    let global = HGLOBAL(handle.0);
    let pointer = unsafe { GlobalLock(global) } as *const u16;
    if pointer.is_null() {
        return None;
    }
    let bytes = unsafe { GlobalSize(global) };
    let units = bytes / std::mem::size_of::<u16>();
    let text = if units == 0 {
        String::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(pointer, units) };
        let length = slice.iter().position(|unit| *unit == 0).unwrap_or(units);
        String::from_utf16_lossy(&slice[..length])
    };
    unsafe {
        let _ = GlobalUnlock(global);
    }
    Some(text)
}

fn sanitize_forward_text(text: &str) -> Option<&str> {
    if text.is_empty() || text == "\0" {
        return None;
    }
    // Clipboard text can contain NULs; strip them and cap to the bounded
    // forwarding limit at a UTF-8 boundary.
    let trimmed_nuls = text.trim_matches('\0');
    if trimmed_nuls.is_empty() {
        return None;
    }
    let limit = shared::INPUT_FORWARD_TEXT_LIMIT.min(trimmed_nuls.len());
    let mut end = limit;
    while end > 0 && !trimmed_nuls.is_char_boundary(end) {
        end -= 1;
    }
    Some(&trimmed_nuls[..end])
}

fn forward_text(text: &str) -> bool {
    let Some(text) = sanitize_forward_text(text) else {
        return false;
    };
    let forwarded = super::webview::forward_text(text);
    if forwarded {
        record_diagnostic(shared::DIAG_EVENT_INPUT_OK);
    }
    forwarded
}

#[cfg(test)]
fn shortcut_is_paste(virtual_key: u32) -> bool {
    VIRTUAL_KEY(virtual_key as u16) == VK_V
}

fn escape_hides_overlay(message: u32, virtual_key: u32, injected: bool) -> bool {
    if injected || message != WM_KEYDOWN || virtual_key != shared::KEY_ESCAPE_VK {
        return false;
    }
    let raw = OVERLAY_HWND.with(|handle| handle.get());
    if raw == 0 {
        return false;
    }
    let overlay = HWND(raw as *mut core::ffi::c_void);
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return false;
    }
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    root == overlay || foreground == overlay
}

unsafe extern "system" fn keyboard_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && overlay_active() {
        let message = wparam.0 as u32;
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = (event.flags.0 & LLKHF_INJECTED.0) != 0;
        if escape_hides_overlay(message, event.vkCode, injected) {
            super::hide_overlay();
            return LRESULT(1);
        }
        let route = classify_key(
            message,
            event.vkCode,
            injected,
            true,
            key_is_down(VK_CONTROL),
            key_is_down(VK_MENU),
            key_is_down(VK_LWIN) || key_is_down(VK_RWIN),
        );
        match route {
            KeyRoute::ClipboardPaste => {
                if let Some(text) = read_clipboard_text() {
                    if forward_text(&text) {
                        record_diagnostic(shared::DIAG_EVENT_INPUT_CLIPBOARD);
                    }
                }
            }
            KeyRoute::TypeText => {
                if let Some(text) = translate_key(event.vkCode, event.scanCode) {
                    let _ = forward_text(&text);
                }
            }
            KeyRoute::Ignore => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_key_gates_inactive_injected_and_hotkey_events() {
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x41, false, false, false, false, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x41, true, true, false, false, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x41, false, true, false, false, false),
            KeyRoute::TypeText
        );
        assert_eq!(
            classify_key(WM_SYSKEYDOWN, 0x41, false, true, false, true, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x41, false, true, true, false, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x41, false, true, false, false, true),
            KeyRoute::Ignore
        );
        // Key-up and unrelated messages never forward text.
        assert_eq!(
            classify_key(0x0101, 0x41, false, true, false, false, false),
            KeyRoute::Ignore
        );
    }

    #[test]
    fn classify_key_recognizes_only_ctrl_v_as_clipboard_paste() {
        let v = u32::from(VK_V.0);
        assert_eq!(
            classify_key(WM_KEYDOWN, v, false, true, true, false, false),
            KeyRoute::ClipboardPaste
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, v, false, true, true, true, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, v, true, true, true, false, false),
            KeyRoute::Ignore
        );
        assert_eq!(
            classify_key(WM_KEYDOWN, 0x43, false, true, true, false, false),
            KeyRoute::Ignore
        );
        // Plain v is still typed text.
        assert_eq!(
            classify_key(WM_KEYDOWN, v, false, true, false, false, false),
            KeyRoute::TypeText
        );
    }

    #[test]
    fn escape_only_hides_for_real_keydown_when_overlay_is_registered() {
        assert!(!escape_hides_overlay(
            WM_KEYDOWN,
            shared::KEY_ESCAPE_VK,
            true
        ));
        assert!(!escape_hides_overlay(
            WM_KEYDOWN,
            shared::KEY_ESCAPE_VK,
            false
        ));
        OVERLAY_HWND.with(|handle| handle.set(1));
        // With no foreground overlay window in this test process, escape is
        // not intercepted; classification tests still cover non-Esc keys.
        assert!(!escape_hides_overlay(0x0101, shared::KEY_ESCAPE_VK, false));
        OVERLAY_HWND.with(|handle| handle.set(0));
    }

    #[test]
    fn forward_text_sanitizes_empty_nul_and_bounds() {
        assert_eq!(sanitize_forward_text(""), None);
        assert_eq!(sanitize_forward_text("\0"), None);
        assert_eq!(sanitize_forward_text("hello"), Some("hello"));
        assert_eq!(sanitize_forward_text("\0hello\0"), Some("hello"));

        let long = "a".repeat(shared::INPUT_FORWARD_TEXT_LIMIT + 16);
        let bounded = sanitize_forward_text(&long).expect("bounded text");
        assert_eq!(bounded.len(), shared::INPUT_FORWARD_TEXT_LIMIT);

        let mut unicode = "é".repeat(shared::INPUT_FORWARD_TEXT_LIMIT);
        unicode.push('x');
        let bounded = sanitize_forward_text(&unicode).expect("bounded unicode");
        assert!(bounded.len() <= shared::INPUT_FORWARD_TEXT_LIMIT);
        assert!(bounded.is_char_boundary(bounded.len()));
    }

    #[test]
    fn overlay_gate_and_uninstall_are_idempotent() {
        OVERLAY_ACTIVE.with(|flag| flag.set(false));
        assert!(!overlay_active());
        set_overlay_active(true, HWND(std::ptr::null_mut()));
        assert!(overlay_active());
        set_overlay_active(false, HWND(std::ptr::null_mut()));
        assert!(!overlay_active());
        uninstall_hook();
        uninstall_hook();
    }

    #[test]
    fn keys_map_to_expected_virtual_key_constants() {
        assert!(shortcut_is_paste(u32::from(VK_V.0)));
        assert!(!shortcut_is_paste(0x43));
        let _ = std::mem::size_of::<KBDLLHOOKSTRUCT>();
    }
}
