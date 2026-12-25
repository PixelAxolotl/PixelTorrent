//! Connects the callbacks of the main window, by area. Each `wire` only reads the
//! form, calls the library and shows the result; the calendar and automation
//! wire themselves in `calendar_ui.rs` and `automation_ui.rs`.

pub mod downloader;
pub mod feeds;
pub mod magnets;
pub mod palette_tools;
pub mod review;
pub mod settings;
pub mod system;
pub mod tools;
pub mod torrents;
