//! Per-user registry entries: start with Windows and the magnet / .torrent
//! handler registration. Everything is written under HKEY_CURRENT_USER, so
//! no administrator rights are needed and nothing is machine-wide.
//!
//! Windows 10 and 11 keep the user's chosen default app in a protected
//! place that programs cannot overwrite, so registering only makes
//! PixelTorrent selectable in Windows' "Default apps" page; the caller
//! should open that page (`open_default_apps_settings`) afterwards.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_RoamingAppData, SHGetKnownFolderPath};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "PixelTorrent";
const APP_KEY: &str = r"Software\PixelTorrent";
const PROG_TORRENT: &str = "PixelTorrent.torrent";
const PROG_MAGNET: &str = "PixelTorrent.magnet";
/// Identity Windows uses to attribute toasts and keep them in the notification list.
pub const TOAST_APP_ID: &str = "PixelAxolotl.PixelTorrent";
const PROFILE_PREFIX: &str = "PixelAxolotl.PixelTorrent.Profile-";
const TOAST_KEYS: &str = r"Software\Classes\AppUserModelId";

static ACTIVE_APP_ID: OnceLock<String> = OnceLock::new();

fn default_data_dir() -> Option<PathBuf> {
    let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: valid output pointer; the returned buffer is freed below.
    let hr = unsafe {
        SHGetKnownFolderPath(&FOLDERID_RoamingAppData, 0, std::ptr::null_mut(), &mut raw)
    };
    if hr != 0 || raw.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: SHGetKnownFolderPath returns a NUL-terminated string.
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just checked to lie before the terminator.
    let units = unsafe { std::slice::from_raw_parts(raw, len) };
    let path = PathBuf::from(OsString::from_wide(units));
    // SAFETY: pair of the shell allocation returned above.
    unsafe { CoTaskMemFree(raw.cast()) };
    Some(path.join("pixeltorrent"))
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn app_id_for(dir: &Path, default: Option<&Path>) -> String {
    if default.is_some_and(|d| same_path(dir, d)) {
        return TOAST_APP_ID.to_owned();
    }
    let key = dir.to_string_lossy().to_ascii_lowercase();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{PROFILE_PREFIX}{hash:016x}")
}

/// Stable identity for this data folder: the real app id for the normal
/// profile, or a test-profile id so a temporary APPDATA leaves the real key alone.
pub fn app_id_for_data_dir(dir: &Path) -> String {
    app_id_for(dir, default_data_dir().as_deref())
}

pub fn set_active_app_id(id: String) {
    let _ = ACTIVE_APP_ID.set(id);
}

pub fn active_app_id() -> &'static str {
    ACTIVE_APP_ID
        .get()
        .map(String::as_str)
        .unwrap_or(TOAST_APP_ID)
}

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

/// Set a DWORD value, creating the key if needed.
fn set_dword(sub_key: &str, name: &str, value: u32) -> io::Result<()> {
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
        let name_w = wide(name);
        let data = value.to_le_bytes();
        let result = check(RegSetValueExW(
            key,
            name_w.as_ptr(),
            0,
            REG_DWORD,
            data.as_ptr(),
            data.len() as u32,
        ));
        RegCloseKey(key);
        result
    }
}

/// Register PixelTorrent's per-user app identity for Windows toast notices
/// (new-style notifications shown in Action Center), with an optional icon file.
fn register_toast_app_id(app_id: &str, icon: Option<&Path>) -> io::Result<()> {
    let key = format!(r"{TOAST_KEYS}\{app_id}");
    set_string(&key, Some("DisplayName"), "PixelTorrent")?;
    set_dword(&key, "ShowInSettings", 1)?;
    if let Some(icon) = icon {
        set_string(&key, Some("IconUri"), &icon.to_string_lossy())?;
    }
    Ok(())
}

/// A missing key already means removed.
fn check_removed(code: u32) -> io::Result<()> {
    if code == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        check(code)
    }
}

fn delete_tree(sub_key: &str) -> io::Result<()> {
    let sub = wide(sub_key);
    // SAFETY: valid NUL-terminated key path.
    check_removed(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, sub.as_ptr()) })
}

/// Names of the keys directly under `sub_key`; none when it does not exist.
fn sub_keys(sub_key: &str) -> Vec<String> {
    let sub = wide(sub_key);
    let mut key: HKEY = std::ptr::null_mut();
    let mut names = Vec::new();
    // SAFETY: all pointers are valid for the calls; `key` is closed below.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return names;
        }
        // Key names are at most 255 characters.
        let mut name = [0u16; 256];
        loop {
            let mut len = name.len() as u32;
            let code = RegEnumKeyExW(
                key,
                names.len() as u32,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if code != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        RegCloseKey(key);
    }
    names
}

fn get_string(sub_key: &str, name: &str) -> Option<String> {
    let (sub, name) = (wide(sub_key), wide(name));
    let mut data = vec![0u16; 1024];
    let mut bytes = (data.len() * 2) as u32;
    // SAFETY: `bytes` holds the size of `data`; the call never writes more.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let end = data.iter().position(|unit| *unit == 0)?;
    (code == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&data[..end]))
}

/// The "choose your app mode" setting of Windows; `None` when not set.
pub fn apps_use_light_theme() -> Option<bool> {
    let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value = 0u32;
    let mut bytes = 4u32;
    // SAFETY: `value` is the four bytes that `bytes` says.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut bytes,
        )
    };
    (code == ERROR_SUCCESS).then_some(value != 0)
}

/// Whether `path` is really gone, not just on a drive or share that cannot be
/// reached now.
fn is_gone(path: &Path) -> bool {
    path.ancestors().last().is_some_and(Path::exists) && matches!(path.try_exists(), Ok(false))
}

/// Remove the toast identities of test profiles whose folder (with the icon)
/// is gone. The app's own identity never matches the profile prefix.
pub fn remove_stale_profile_app_ids() -> io::Result<()> {
    remove_stale_profiles_in(TOAST_KEYS)
}

fn remove_stale_profiles_in(root: &str) -> io::Result<()> {
    let mut result = Ok(());
    for name in sub_keys(root) {
        let key = format!(r"{root}\{name}");
        if name.starts_with(PROFILE_PREFIX)
            && get_string(&key, "IconUri").is_some_and(|icon| is_gone(Path::new(&icon)))
        {
            result = result.and(delete_tree(&key));
        }
    }
    result
}

/// Register or remove the toast identity according to the notice setting.
pub fn sync_toast_app_id(app_id: &str, enabled: bool, icon: Option<&Path>) -> io::Result<()> {
    if enabled {
        register_toast_app_id(app_id, icon)
    } else {
        delete_tree(&format!(r"{TOAST_KEYS}\{app_id}"))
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
    let mut keys = vec![
        r"Software\Classes\PixelTorrent.torrent".to_owned(),
        r"Software\Classes\PixelTorrent.magnet".to_owned(),
        APP_KEY.to_owned(),
        format!(r"Software\Classes\AppUserModelId\{TOAST_APP_ID}"),
    ];
    let active = format!(r"Software\Classes\AppUserModelId\{}", active_app_id());
    if !keys.contains(&active) {
        keys.push(active);
    }
    for sub in keys {
        let s = wide(&sub);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn key_exists(app_id: &str) -> bool {
        sub_keys(TOAST_KEYS).iter().any(|name| name == app_id)
    }

    #[test]
    fn non_default_data_dirs_get_a_distinct_app_id() {
        let real = Path::new(r"C:\Users\Someone\AppData\Roaming\pixeltorrent");
        assert_eq!(app_id_for(real, Some(real)), TOAST_APP_ID);
        let profile = Path::new(r"C:\Temp\pt-profile\AppData\Roaming\pixeltorrent");
        let id = app_id_for(profile, Some(real));
        assert_ne!(id, TOAST_APP_ID);
        assert!(id.starts_with(&format!("{TOAST_APP_ID}.Profile-")));
        assert_eq!(id, app_id_for(profile, Some(real)));
    }

    #[test]
    fn toast_identity_is_registered_and_removed_with_the_notice_setting() {
        let id = "PixelAxolotl.PixelTorrent.UnitTestProfile";
        sync_toast_app_id(id, false, None).unwrap();
        sync_toast_app_id(id, true, None).unwrap();
        assert!(key_exists(id));
        sync_toast_app_id(id, false, None).unwrap();
        assert!(!key_exists(id));
    }

    #[test]
    fn a_failed_key_removal_is_an_error_and_a_missing_key_is_not() {
        assert!(check_removed(ERROR_SUCCESS).is_ok());
        assert!(check_removed(ERROR_FILE_NOT_FOUND).is_ok());
        let denied = check_removed(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED);
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn only_profile_identities_without_their_icon_are_removed() {
        let root = format!(
            r"Software\Classes\PixelTorrentUnitTest-{}",
            std::process::id()
        );
        let here = std::env::current_exe().unwrap();
        let gone = here.with_file_name("no-such-icon.ico");
        let unplugged = ('A'..='Z')
            .map(|drive| std::path::PathBuf::from(format!(r"{drive}:\")))
            .find(|root| !root.exists())
            .unwrap()
            .join(r"profile\icon.ico");
        let ids = [
            (format!("{PROFILE_PREFIX}gone1"), Some(&gone)),
            (format!("{PROFILE_PREFIX}gone2"), Some(&gone)),
            (format!("{PROFILE_PREFIX}kept"), Some(&here)),
            (format!("{PROFILE_PREFIX}no-icon"), None),
            (format!("{PROFILE_PREFIX}unplugged"), Some(&unplugged)),
            (TOAST_APP_ID.to_owned(), Some(&gone)),
            (format!("{TOAST_APP_ID}.Other"), Some(&gone)),
        ];
        for (id, icon) in &ids {
            let key = format!(r"{root}\{id}");
            set_string(&key, Some("DisplayName"), "PixelTorrent").unwrap();
            if let Some(icon) = icon {
                set_string(&key, Some("IconUri"), &icon.to_string_lossy()).unwrap();
            }
        }

        let result = remove_stale_profiles_in(&root);
        let mut left = sub_keys(&root);
        delete_tree(&root).unwrap();

        result.unwrap();
        left.sort();
        let mut expected: Vec<String> = ids[2..].iter().map(|(id, _)| id.clone()).collect();
        expected.sort();
        assert_eq!(left, expected);
    }
}
