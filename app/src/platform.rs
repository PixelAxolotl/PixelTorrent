use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
fn data_root() -> PathBuf {
    super::desktop::data_root().unwrap_or_else(|e| super::fatal(e.to_string()))
}

/// The portable folder beside the program when that is switched on, else the
/// user's usual profile. Settled once per run.
pub fn data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let normal = normal_data_dir();
        let Some(program) = pixeltorrent::portable::program_dir() else {
            return normal;
        };
        let now = pixeltorrent::rss::now_unix();
        pixeltorrent::portable::choose(&program, &normal, now).unwrap_or_else(|e| {
            super::fatal(format!(
                "Portable mode is on, but {e}.\n\nMove PixelTorrent to a folder you can write to, \
                 or delete {} beside it to use the usual profile, which was left as it was.",
                pixeltorrent::portable::MARKER
            ))
        })
    })
    .clone()
}

fn normal_data_dir() -> PathBuf {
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

/// Windows keeps the last frame of a minimized window: it shows in the taskbar
/// preview and when the window opens again. Hide that frame until a new one is
/// on screen. Call on the thread of the window.
#[cfg(windows)]
pub fn hide_minimized_frame(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_FORCE_ICONIC_REPRESENTATION, DWMWA_TRANSITIONS_FORCEDISABLED,
    };
    use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, KillTimer, SetLayeredWindowAttributes, SetTimer, SetWindowLongW,
        GWL_EXSTYLE, LWA_ALPHA, WM_NCDESTROY, WM_QUERYOPEN, WM_TIMER, WS_EX_LAYERED,
    };

    const ID: usize = 0x5054_4C4B;
    // Windows can drop the first frames after a restore, so draw a few unseen
    // and go on for a second.
    const UNSEEN_FRAMES: usize = 3;
    const FRAMES: usize = 25;
    const FRAME_MS: u32 = 40;

    unsafe fn icon_instead_of_frame(hwnd: HWND, on: bool) {
        let on = i32::from(on);
        for attribute in [
            DWMWA_FORCE_ICONIC_REPRESENTATION,
            DWMWA_TRANSITIONS_FORCEDISABLED,
        ] {
            DwmSetWindowAttribute(hwnd, attribute as u32, (&raw const on).cast(), 4);
        }
    }

    // Not DWMWA_CLOAK or alpha 0: what is drawn in such a window is lost.
    unsafe fn set_transparent(hwnd: HWND, on: bool) {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED as i32;
        if on {
            SetWindowLongW(hwnd, GWL_EXSTYLE, style | layered);
            SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        } else {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            SetWindowLongW(hwnd, GWL_EXSTYLE, style & !layered);
        }
    }

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        drawn: usize,
    ) -> LRESULT {
        match msg {
            // Without the timer nothing would show the window again.
            WM_QUERYOPEN if SetTimer(hwnd, ID, FRAME_MS, None) != 0 => {
                set_transparent(hwnd, true);
            }
            WM_TIMER if wparam == ID => {
                if drawn == UNSEEN_FRAMES {
                    set_transparent(hwnd, false);
                    icon_instead_of_frame(hwnd, false);
                }
                if drawn < FRAMES {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    SetWindowSubclass(hwnd, Some(proc), ID, drawn + 1);
                } else {
                    KillTimer(hwnd, ID);
                    RemoveWindowSubclass(hwnd, Some(proc), ID);
                }
                return 0;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(proc), ID);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    // SAFETY: a live window of this thread; `proc` takes itself off again.
    unsafe {
        // Still running when the window is minimized again right away.
        KillTimer(hwnd, ID);
        if SetWindowSubclass(hwnd, Some(proc), ID, 0) != 0 {
            icon_instead_of_frame(hwnd, true);
        }
    }
}

/// Open a web page in the default browser.
pub fn open_url(url: &str) -> io::Result<()> {
    if !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an https address",
        ));
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe").arg(url).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        launch(Command::new("open").arg(url))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        launch(Command::new("xdg-open").arg(url))
    }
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

/// Reads the clipboard, asked once a second.
#[cfg(unix)]
#[derive(Default)]
pub struct ClipboardReader {
    clipboard: Option<arboard::Clipboard>,
    failed: bool,
}

#[cfg(unix)]
impl ClipboardReader {
    /// Nothing to forget: every look reads the text.
    pub fn forget(&mut self) {}

    /// The text on the clipboard, empty when it holds none. `None` when it
    /// cannot be read; the first time in a row is logged.
    pub fn changed(&mut self) -> Option<String> {
        let read = match &mut self.clipboard {
            Some(clipboard) => clipboard.get_text(),
            None => arboard::Clipboard::new().and_then(|new| self.clipboard.insert(new).get_text()),
        };
        match read {
            Ok(text) => {
                self.failed = false;
                Some(text)
            }
            Err(arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure) => {
                Some(String::new())
            }
            Err(e) => {
                if !std::mem::replace(&mut self.failed, true) {
                    log::warn!("cannot read the clipboard: {e}");
                }
                None
            }
        }
    }
}

#[cfg(windows)]
pub use pixeltorrent::clipboard::Reader as ClipboardReader;
