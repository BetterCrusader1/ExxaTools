//! ExxaTools library: every module the binary and the tests use.

pub mod appmanifest;
pub mod cdp;
pub mod depots;
pub mod desktop;
pub mod diagnose;
pub mod diagnostics;
pub mod doctor;
pub mod engine;
pub mod http;
pub mod hubcap;
pub mod live;
pub mod lua;
pub mod paths;
pub mod pins;
pub mod plans;
pub mod plugins;
pub mod providers;
pub mod selftest;
pub mod server;
pub mod sources;
pub mod state;
pub mod steam;
pub mod steamctl;
pub mod steamdb;
pub mod steamui;
pub mod storage;
pub mod ui;
pub mod updater;
pub mod vdf;
pub mod verify;
pub mod vfsys;
pub mod watch;

/// Compatibility entry point for callers of `window::run`.
pub mod window {
    pub use crate::ui::run;
}

pub fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
