//! The browser of the person.

use std::env::var_os;
use std::process::Stdio;

use emptiness_core::programs;

/// By their whole path: a command could have put another program of that name into a folder of `PATH`.
const OPENER: &str = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "/usr/bin/xdg-open" };

/// Opens a page. Says whether there was a way to.
pub fn open(page: &str) -> bool {
    let mut opener = programs::start(OPENER);
    opener.arg(page).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    has_screen() && opener.spawn().is_ok()
}

/// Whether the person sits at this computer. Without a desktop Linux would open a browser made of text, in the middle of
/// this program.
fn has_screen() -> bool {
    let is_desktop = cfg!(target_os = "macos") || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| var_os(v).is_some());
    is_desktop && var_os("SSH_CONNECTION").is_none()
}
