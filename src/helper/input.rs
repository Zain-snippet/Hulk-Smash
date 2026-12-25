//! Keyboard hook, clipboard capture, key/text translation, and forwarding to
//! the active overlay's WebView bridge belong to Milestone 4.
//!
//! Milestone 3 provides the overlay-active gate used by the helper lifecycle;
//! the Win32 hook and forwarding are implemented in Milestone 4.

use windows::Win32::Foundation::HWND;

/// Updates whether the overlay currently accepts forwarded input.
pub(crate) fn set_overlay_active(active: bool, _control: HWND) {
    OVERLAY_ACTIVE.with(|flag| flag.set(active));
}

/// True while the overlay is visible and accepting input.
#[allow(dead_code)]
pub(crate) fn overlay_active() -> bool {
    OVERLAY_ACTIVE.with(|flag| flag.get())
}

/// Removes any installed keyboard hook during helper shutdown.
pub(crate) fn uninstall_hook() {}

thread_local! {
    static OVERLAY_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
