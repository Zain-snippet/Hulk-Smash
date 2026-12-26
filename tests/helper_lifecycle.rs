//! Native helper lifecycle integration tests: single-instance mutex, control
//! window stop message, and clean exit without touching the user's profile.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_ENDSESSION};
use windows::core::PCWSTR;

const CONTROL_STOP_MESSAGE: u32 = 0x8001;
const CONTROL_STOP_WPARAM: usize = 2;

struct TempProfile(PathBuf);

impl TempProfile {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hulk-smash-helper-profile-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create isolated LOCALAPPDATA");
        Self(dir)
    }
}

impl Drop for TempProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn control_window() -> Option<windows::Win32::Foundation::HWND> {
    let class = wide("HulkSmashWnd");
    unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()).ok() }
}

fn wait_for_control_window(timeout: Duration) -> Option<windows::Win32::Foundation::HWND> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(window) = control_window() {
            return Some(window);
        }
        thread::sleep(Duration::from_millis(25));
    }
    None
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(_) => return None,
        }
    }
    None
}

fn stop_helper(child: &mut Child) {
    if let Some(window) = control_window() {
        unsafe {
            let _ = PostMessageW(
                Some(window),
                CONTROL_STOP_MESSAGE,
                WPARAM(CONTROL_STOP_WPARAM),
                LPARAM(0),
            );
        }
    }
    if wait_for_exit(child, Duration::from_secs(5)).is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("helper did not exit after stop control message");
    }
}

#[test]
fn helper_is_single_instance_and_stops_cleanly_on_control_message() {
    let binary = env!("CARGO_BIN_EXE_hulk-helper");
    let profile = TempProfile::new();
    let mut first = Command::new(binary)
        .env("LOCALAPPDATA", &profile.0)
        .env("HULK_SMASH_NO_WEBVIEW2_PROMPT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn hulk-helper");
    let Some(window) = wait_for_control_window(Duration::from_secs(10)) else {
        let _ = first.kill();
        let _ = first.wait();
        panic!("helper control window did not appear");
    };

    // A second instance must observe the single-instance mutex and exit
    // successfully without creating its own control window.
    let mut second = Command::new(binary)
        .env("LOCALAPPDATA", &profile.0)
        .env("HULK_SMASH_NO_WEBVIEW2_PROMPT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn second hulk-helper");
    let second_status = wait_for_exit(&mut second, Duration::from_secs(10));
    if second_status.is_none() {
        let _ = second.kill();
        let _ = second.wait();
    }
    let second_status = second_status.expect("second instance should exit");
    assert!(
        second_status.success(),
        "second instance exit: {second_status:?}"
    );

    // The first instance is still alive. A Windows end-session notification
    // must make it exit cleanly.
    assert!(
        first.try_wait().expect("poll first helper").is_none(),
        "first helper exited while second instance was tested"
    );
    unsafe {
        let _ = PostMessageW(Some(window), WM_ENDSESSION, WPARAM(1), LPARAM(0));
    }
    let status = wait_for_exit(&mut first, Duration::from_secs(10));
    if status.is_none() {
        let _ = first.kill();
        let _ = first.wait();
    }
    let status = status.expect("helper should exit after end-session notification");
    assert!(
        status.success(),
        "helper end-session exit status: {status:?}"
    );

    // A new instance starts after the previous owner exits and stops cleanly
    // when signalled with the shared uninstall/stop control message.
    let mut second_run = Command::new(binary)
        .env("LOCALAPPDATA", &profile.0)
        .env("HULK_SMASH_NO_WEBVIEW2_PROMPT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn hulk-helper for control stop");
    let Some(window) = wait_for_control_window(Duration::from_secs(10)) else {
        let _ = second_run.kill();
        let _ = second_run.wait();
        panic!("helper control window did not reappear");
    };
    unsafe {
        let _ = PostMessageW(
            Some(window),
            CONTROL_STOP_MESSAGE,
            WPARAM(CONTROL_STOP_WPARAM),
            LPARAM(0),
        );
    }
    let status = wait_for_exit(&mut second_run, Duration::from_secs(10));
    if status.is_none() {
        stop_helper(&mut second_run);
    }
    let status = status.expect("helper should exit after stop message");
    assert!(status.success(), "helper exit status: {status:?}");
}
