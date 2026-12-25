//! Native helper process for Hulk-Smash.
//!
//! Milestone 2 handles the shared `--uninstall` entry point. Lifecycle, tray,
//! overlay, input, WebView2, account, update, network, and telemetry behavior
//! belong to later milestones and remain explicit stubs for now.

use std::ffi::OsString;
use std::process::ExitCode;

use crate::shared::{self, SystemHost};

pub mod auth;
pub mod input;
pub mod net;
pub mod telemetry;
pub mod update;
pub mod webview;

/// Runs the helper.
///
/// `--uninstall` runs the same uninstall routine as setup, including deferred
/// deletion of the running helper executable. Without that switch the helper
/// is still a no-op until Milestone 3.
pub fn run() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if shared::uninstall_requested(&args) {
        let quiet = shared::quiet_requested(&args);
        let mut host = SystemHost;
        return shared::exit_code(shared::run_uninstall(quiet, &mut host));
    }

    ExitCode::SUCCESS
}
