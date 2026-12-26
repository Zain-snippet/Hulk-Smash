//! Low-level keyboard hook for the overlay host window.
//!
//! The hook exists only so `Esc` can dismiss the overlay while focus is inside
//! the WebView2 child window. Printable characters, shortcuts, and clipboard
//! paste are handled natively by WebView2; never forward key events or text
//! through the JS bridge from this hook or every character will be inserted
//! twice.

use std::cell::Cell;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
};

use crate::shared;

use super::record_diagnostic;

thread_local! {
    static OVERLAY_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static OVERLAY_HWNDS: Cell<[isize; 2]> = const { Cell::new([0, 0]) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
}

/// Tracks both host windows (app shell and chat companion) so `Esc` hides the
/// synchronized pair regardless of which window owns keyboard focus.
pub(crate) fn set_overlay_windows_active(active: bool, windows: [HWND; 2]) {
    OVERLAY_ACTIVE.with(|flag| flag.set(active));
    OVERLAY_HWNDS.with(|handles| {
        handles.set(if active {
            [windows[0].0 as isize, windows[1].0 as isize]
        } else {
            [0, 0]
        })
    });
}

/// True while the overlay is visible and accepting overlay-level shortcuts.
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
    OVERLAY_HWNDS.with(|handles| handles.set([0, 0]));
    if raw != 0 {
        let hook = HHOOK(raw as *mut core::ffi::c_void);
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
        record_diagnostic(shared::DIAG_EVENT_HOOK_UNINSTALLED);
    }
}

fn escape_hides_overlay(message: u32, virtual_key: u32, injected: bool) -> bool {
    if injected || message != WM_KEYDOWN || virtual_key != shared::KEY_ESCAPE_VK {
        return false;
    }
    let handles = OVERLAY_HWNDS.with(|cell| cell.get());
    if handles == [0, 0] {
        return false;
    }
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return false;
    }
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    handles.into_iter().filter(|raw| *raw != 0).any(|raw| {
        root == HWND(raw as *mut core::ffi::c_void)
            || foreground == HWND(raw as *mut core::ffi::c_void)
    })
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
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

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
        assert!(!escape_hides_overlay(
            WM_KEYDOWN,
            u32::from(VK_ESCAPE.0),
            false
        ));
        OVERLAY_HWNDS.with(|handles| handles.set([1, 0]));
        // With no foreground overlay window in this test process, escape is
        // not intercepted; harmless in production where the host is foreground.
        assert!(!escape_hides_overlay(
            WM_KEYDOWN,
            shared::KEY_ESCAPE_VK,
            false
        ));
        OVERLAY_HWNDS.with(|handles| handles.set([0, 0]));
    }

    #[test]
    fn overlay_gate_and_uninstall_are_idempotent() {
        OVERLAY_ACTIVE.with(|flag| flag.set(false));
        assert!(!overlay_active());
        set_overlay_windows_active(
            true,
            [HWND(std::ptr::null_mut()), HWND(std::ptr::null_mut())],
        );
        assert!(overlay_active());
        set_overlay_windows_active(false, [HWND::default(), HWND::default()]);
        assert!(!overlay_active());
        uninstall_hook();
        uninstall_hook();
    }

    #[test]
    fn escape_virtual_key_constant_matches_shared_value() {
        assert_eq!(shared::KEY_ESCAPE_VK, u32::from(VK_ESCAPE.0));
        let _ = std::mem::size_of::<KBDLLHOOKSTRUCT>();
    }
}
