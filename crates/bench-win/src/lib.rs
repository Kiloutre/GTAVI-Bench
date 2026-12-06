// SPDX-License-Identifier: GPL-3.0-or-later
//! GTAVI-Bench Windows platform layer.
//!
//! Everything that touches Windows lives here; bench-core stays portable. Rules every module keeps:
//! no mouse or keyboard input to the desktop, no focus changes, no desktop capture, and process
//! control only ever acts on a process this crate started (by PID). Detection is static: an
//! executable is read, never run.

pub mod audio;
pub mod camera;
pub mod clipboard;
pub mod clues;
pub mod collectors;
pub mod console;
pub mod crashguard;
pub mod desktop;
pub mod emergency;
pub mod etw;
pub mod framewatch;
pub mod gates;
pub mod inputguard;
pub mod imageio;
pub mod keyfile;
pub mod layerid;
pub mod mempress;
pub mod pressprobe;
pub mod nvdrs;
pub mod overlay;
pub mod pdh;
pub mod shadercache;
pub mod sysinfo;
pub mod toast;
pub mod updater;
pub mod stills;
pub mod video;
pub mod winguard;
pub mod winproc;

pub(crate) mod util;

/// The crate's error: a message (Windows error codes are folded into the text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error(format!("{} ({:#010x})", e.message(), e.code().0 as u32))
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error(s.to_string())
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error(s)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
