//! Pokey: two friends, two computers, one shared desktop.
//!
//! See `docs/DESIGN.md` for the design.

pub mod app;
pub mod autostart;
pub mod config;
pub mod desktop;
pub mod eject;
pub mod fake_friend;
pub mod files;
pub mod icon;
#[cfg(target_os = "linux")]
pub mod kde;
pub mod keys;
pub mod lend;
pub mod link;
pub mod logs;
pub mod pairing;
pub mod party;
pub mod permissions;
pub mod problems;
pub mod protocol;
pub mod sound;
#[cfg(any(windows, target_os = "macos"))]
pub mod systray;
#[cfg(target_os = "linux")]
pub mod tray;
pub mod ui;
pub mod update;
pub mod visit;
pub mod watchdog;
