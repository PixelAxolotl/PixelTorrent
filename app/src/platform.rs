use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
fn data_root() -> PathBuf {
    super::desktop::data_root().unwrap_or_else(|e| super::fatal(e.to_string()))
}

pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    let root = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(unix)]
    let root = data_root();
    root.join("pixeltorrent")
}

/// The system is waiting for its programs to end.
pub fn shutting_down() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        // SAFETY: reads a system value.
        unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
    }
    #[cfg(unix)]
    false
}

/// The DHT file of older versions, for the profile that used it: not for one
/// that a changed environment points to.
pub fn shared_dht_file(data_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let normal = super::desktop::app_id_for_data_dir(data_dir) == super::desktop::TOAST_APP_ID;
    #[cfg(unix)]
    let normal = std::env::home_dir().is_some_and(|home| {
        let root = match cfg!(target_os = "macos") {
            true => "Library/Application Support",
            false => ".local/share",
        };
        data_dir == home.join(root).join("pixeltorrent")
    });
    if !normal {
        return None;
    }
    librqbit::dht::PersistentDht::default_persistence_filename().ok()
}

pub fn qb_dir() -> Option<String> {
    #[cfg(windows)]
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    #[cfg(unix)]
    let root = data_root();
    super::commands::default_qb_dir(root.to_str())
}

#[cfg(windows)]
pub fn open(path: &Path, select: bool) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("explorer.exe");
    if select {
        cmd.raw_arg(format!(r#"/select,"{}""#, path.display()));
    } else {
        cmd.arg(path);
    }
    cmd.spawn().map(|_| ())
}

#[cfg(unix)]
fn launch(cmd: &mut Command) -> io::Result<()> {
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        if let Ok(status) = child.wait() {
            if !status.success() {
                log::warn!("Desktop command exited with {status}");
            }
        }
    });
    Ok(())
}

#[cfg(unix)]
pub fn open(path: &Path, select: bool) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if select {
            cmd.arg("-R");
        }
        launch(cmd.arg(path))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let target = if select {
            path.parent().unwrap_or(&path)
        } else {
            &path
        };
        launch(Command::new("xdg-open").arg(target))
    }
}

#[cfg(unix)]
pub fn notify(title: &str, body: &str, warning: bool) {
    #[cfg(target_os = "macos")]
    let result = {
        let _ = warning;
        launch(Command::new("osascript").args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            "--",
            title,
            body,
        ]))
    };
    #[cfg(not(target_os = "macos"))]
    let result = launch(Command::new("notify-send").args([
        "-a",
        "PixelTorrent",
        "-u",
        if warning { "critical" } else { "normal" },
        "--",
        title,
        body,
    ]));
    if let Err(e) = result {
        log::warn!("Desktop notification unavailable: {e}");
    }
}

#[cfg(target_os = "macos")]
pub fn tray_host_available() -> bool {
    true
}

#[cfg(target_os = "linux")]
pub fn tray_host_available() -> bool {
    // Never hide the only window on desktops without a StatusNotifier host.
    Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--timeout",
            "1",
            "--dest",
            "org.kde.StatusNotifierWatcher",
            "--object-path",
            "/StatusNotifierWatcher",
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            "org.kde.StatusNotifierWatcher",
            "IsStatusNotifierHostRegistered",
        ])
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"(<true>,)"))
}

#[cfg(unix)]
pub fn copy_text(text: &str) -> Result<(), arboard::Error> {
    // X11 needs the clipboard owner to stay alive after copying.
    thread_local! {
        static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
    }
    CLIPBOARD.with_borrow_mut(|slot| match slot {
        Some(clipboard) => clipboard.set_text(text),
        None => slot.insert(arboard::Clipboard::new()?).set_text(text),
    })
}
