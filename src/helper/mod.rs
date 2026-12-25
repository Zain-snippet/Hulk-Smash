//! Native helper process for Hulk-Smash.
//!
//! Milestone 1 stub: no lifecycle, tray, overlay, input, WebView2, account,
//! update, network, or telemetry behavior is implemented yet.

pub mod auth;
pub mod input;
pub mod net;
pub mod telemetry;
pub mod update;
pub mod webview;

/// Runs the helper.
///
/// Milestone 1 no-op. Lifecycle implementation belongs to later milestones.
pub fn run() {}
