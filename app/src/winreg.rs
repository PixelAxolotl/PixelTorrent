//! Per-user registry entries: start with Windows and the magnet / .torrent
//! handler registration. Everything is written under HKEY_CURRENT_USER, so
//! no administrator rights are needed and nothing is machine-wide.
//!
//! Windows 10 and 11 keep the user's chosen default app in a protected
//! place that programs cannot overwrite, so registering only makes
//! PixelTorrent selectable in Windows' "Default apps" page; the caller
//! should open that page (`open_default_apps_settings`) afterwards.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "PixelTorrent";
const APP_KEY: &str = r"Software\PixelTorrent";
const PROG_TORRENT: &str = "PixelTorrent.torrent";
const PROG_MAGNET: &str = "PixelTorrent.magnet";

/// Value stored in the Run key: the exe, started hidden in the tray.
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" --minimized", exe.display())
}

/// Shell open command for a file or link passed as `%1`.
pub fn open_command(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

/// Set a string value (`name` of `None` is the key's default value),
/// creating the key if needed.
fn set_string(sub_key: &str, name: Option<&str>, value: &str) -> io::Result<()> {
    let sub = wide(sub_key);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: all pointers are valid for the call; `key` is closed below.
    unsafe {
        check(RegCreateKeyExW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        ))?;
        let name_w = name.map(wide);
        let data = wide(value);
        let result = check(RegSetValueExW(
            key,
            name_w.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        ));
        RegCloseKey(key);
        result
    }
}

/// Add or remove the "start with Windows" entry.
pub fn set_autostart(enable: bool, exe: &Path) -> io::Result<()> {
    if enable {
        return set_string(RUN_KEY, Some(RUN_NAME), &run_value(exe));
    }
    let sub = wide(RUN_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: valid pointers; the key is closed before returning.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_WRITE, &mut key) != ERROR_SUCCESS {
            return Ok(());
        }
        let name = wide(RUN_NAME);
        let code = RegDeleteValueW(key, name.as_ptr());
        RegCloseKey(key);
        // A missing value already means "off".
        if code == ERROR_SUCCESS || code == 2 {
            Ok(())
        } else {
            check(code)
        }
    }
}

/// Register PixelTorrent as a candidate handler for `magnet:` links and
/// `.torrent` files.
pub fn register_handlers(exe: &Path) -> io::Result<()> {
    let cmd = open_command(exe);
    let classes = r"Software\Classes";
    // magnet: URL protocol.
    set_string(&format!(r"{classes}\magnet"), None, "URL:Magnet Protocol")?;
    set_string(&format!(r"{classes}\magnet"), Some("URL Protocol"), "")?;
    set_string(&format!(r"{classes}\magnet\shell\open\command"), None, &cmd)?;
    // ProgIds used by the Default apps page.
    for prog in [PROG_TORRENT, PROG_MAGNET] {
        set_string(
            &format!(r"{classes}\{prog}"),
            None,
            if prog == PROG_TORRENT {
                "BitTorrent file"
            } else {
                "Magnet link"
            },
        )?;
        set_string(&format!(r"{classes}\{prog}\shell\open\command"), None, &cmd)?;
    }
    // .torrent extension.
    set_string(&format!(r"{classes}\.torrent"), None, PROG_TORRENT)?;
    set_string(
        &format!(r"{classes}\.torrent"),
        Some("Content Type"),
        "application/x-bittorrent",
    )?;
    // Capabilities so the app shows up under Default apps.
    let caps = format!(r"{APP_KEY}\Capabilities");
    set_string(&caps, Some("ApplicationName"), "PixelTorrent")?;
    set_string(
        &caps,
        Some("ApplicationDescription"),
        "Torrent and magnet downloader that follows RSS feeds",
    )?;
    set_string(
        &format!(r"{caps}\FileAssociations"),
        Some(".torrent"),
        PROG_TORRENT,
    )?;
    set_string(
        &format!(r"{caps}\UrlAssociations"),
        Some("magnet"),
        PROG_MAGNET,
    )?;
    set_string(
        r"Software\RegisteredApplications",
        Some("PixelTorrent"),
        &caps,
    )
}

/// Remove PixelTorrent's own registrations (ProgIds, capabilities, Default
/// apps entry). The shared `magnet` and `.torrent` class keys are left
/// alone because another program may have taken them over; pick a
/// different default in Windows' Default apps page to move away from us.
pub fn unregister_handlers() -> io::Result<()> {
    for sub in [
        r"Software\Classes\PixelTorrent.torrent",
        r"Software\Classes\PixelTorrent.magnet",
        APP_KEY,
    ] {
        let s = wide(sub);
        // SAFETY: valid NUL-terminated key path; missing keys just error.
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, s.as_ptr());
        }
    }
    let sub = wide(r"Software\RegisteredApplications");
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: valid pointers; the key is closed before returning.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_WRITE, &mut key) == ERROR_SUCCESS {
            let name = wide("PixelTorrent");
            RegDeleteValueW(key, name.as_ptr());
            RegCloseKey(key);
        }
    }
    Ok(())
}

/// Open Windows' "Default apps" settings page.
pub fn open_default_apps_settings() {
    let _ = std::process::Command::new("explorer.exe")
        .arg("ms-settings:defaultapps")
        .spawn();
}
