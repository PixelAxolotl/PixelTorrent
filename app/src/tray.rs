//! Notification-area (tray) icon with balloon/toast notices.
//!
//! A hidden window on its own thread owns the icon and its message loop.
//! The icon is the exe's own icon resource (id 1, see `build.rs`); builds
//! without it (tests, non-MSVC) fall back to Windows' stock application icon.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, RegisterClassW, RegisterWindowMessageW, SendMessageW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION, MF_STRING, MSG,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

const TRAY_MSG: u32 = WM_APP + 1;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;
const ICON_ID: u32 = 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;

/// What the user asked for through the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// Show the main window (icon click or notice click).
    Open,
    /// Quit the app (icon menu).
    Quit,
}

/// Which icon variant to show: the dark-tile one (resource 1) or the light-tile one (resource 2).
static DARK: AtomicBool = AtomicBool::new(true);
static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);
static CALLBACK: OnceLock<Box<dyn Fn(TrayEvent) + Send + Sync>> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn copy_into(dst: &mut [u16], src: &str) {
    let max = dst.len().saturating_sub(1);
    for (slot, unit) in dst.iter_mut().zip(src.encode_utf16().take(max)) {
        *slot = unit;
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is plain data; all-zero is a valid empty value.
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = ICON_ID;
    nid
}

fn load_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    let id: usize = if DARK.load(Ordering::SeqCst) { 1 } else { 2 };
    // SAFETY: loading our own resource by integer id, then a stock icon as fallback.
    unsafe {
        let own = LoadIconW(GetModuleHandleW(std::ptr::null()), id as *const u16);
        if own.is_null() {
            LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
        } else {
            own
        }
    }
}

/// Pick the tray icon variant to match the app theme; safe to call before
/// the tray exists (the choice is used when it starts).
pub fn set_dark(dark: bool) {
    DARK.store(dark, Ordering::SeqCst);
    let hwnd = HWND_CELL.load(Ordering::SeqCst) as HWND;
    if hwnd.is_null() {
        return;
    }
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_ICON;
    nid.hIcon = load_icon();
    // SAFETY: `nid` is fully initialised.
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn add_icon(hwnd: HWND) {
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = TRAY_MSG;
    nid.hIcon = load_icon();
    copy_into(&mut nid.szTip, "PixelTorrent");
    // SAFETY: `nid` is fully initialised.
    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn emit(event: TrayEvent) {
    if let Some(cb) = CALLBACK.get() {
        cb(event);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == TRAY_MSG {
        match (lparam as u32) & 0xFFFF {
            m if m == WM_LBUTTONUP || m == WM_LBUTTONDBLCLK || m == NIN_BALLOONUSERCLICK => {
                emit(TrayEvent::Open);
            }
            m if m == WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                let open = wide("Open PixelTorrent");
                let quit = wide("Quit");
                AppendMenuW(menu, MF_STRING, MENU_OPEN, open.as_ptr());
                AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                // Required so the menu closes when the user clicks elsewhere.
                SetForegroundWindow(hwnd);
                let picked = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    std::ptr::null(),
                );
                DestroyMenu(menu);
                match picked as usize {
                    MENU_OPEN => emit(TrayEvent::Open),
                    MENU_QUIT => emit(TrayEvent::Quit),
                    _ => {}
                }
            }
            _ => {}
        }
        return 0;
    }
    if msg == TASKBAR_CREATED.load(Ordering::Relaxed) as u32 && msg != 0 {
        // Explorer restarted: its notification area is empty again.
        add_icon(hwnd);
        return 0;
    }
    if msg == WM_CLOSE {
        let nid = base_data(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
    if msg == WM_DESTROY {
        windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Handle to the running tray icon. Dropping it removes the icon.
pub struct Tray;

impl Tray {
    /// Create the icon on its own thread. `on_event` runs on that thread, so
    /// it should only hand the event to the UI thread. Only one tray can
    /// exist per process.
    pub fn start<F>(on_event: F) -> io::Result<Tray>
    where
        F: Fn(TrayEvent) + Send + Sync + 'static,
    {
        CALLBACK
            .set(Box::new(on_event))
            .map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "tray already started"))?;
        let (tx, rx) = std::sync::mpsc::channel::<io::Result<()>>();
        std::thread::spawn(move || {
            // SAFETY: standard window-class registration and message loop;
            // every pointer passed lives for the call.
            unsafe {
                let class_name = wide("PixelTorrentTrayWindow");
                let hinstance = GetModuleHandleW(std::ptr::null());
                let mut wc: WNDCLASSW = std::mem::zeroed();
                wc.lpfnWndProc = Some(wndproc);
                wc.hInstance = hinstance;
                wc.lpszClassName = class_name.as_ptr();
                RegisterClassW(&wc);
                let title = wide("PixelTorrent tray");
                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinstance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    let _ = tx.send(Err(io::Error::last_os_error()));
                    return;
                }
                HWND_CELL.store(hwnd as isize, Ordering::SeqCst);
                let tb = wide("TaskbarCreated");
                TASKBAR_CREATED.store(
                    RegisterWindowMessageW(tb.as_ptr()) as isize,
                    Ordering::SeqCst,
                );
                add_icon(hwnd);
                let _ = tx.send(Ok(()));
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        rx.recv()
            .map_err(|_| io::Error::other("tray thread ended early"))??;
        Ok(Tray)
    }

    /// Show a balloon/toast notice. `warning` picks the warning glyph.
    pub fn notify(&self, title: &str, body: &str, warning: bool) {
        let hwnd = HWND_CELL.load(Ordering::SeqCst) as HWND;
        if hwnd.is_null() {
            return;
        }
        let mut nid = base_data(hwnd);
        nid.uFlags = NIF_INFO;
        if warning {
            nid.dwInfoFlags = 2; // NIIF_WARNING
        } else {
            // NIIF_USER | NIIF_LARGE_ICON: show the PixelTorrent logo, not the blue "i".
            nid.dwInfoFlags = 0x4 | 0x20;
            nid.hBalloonIcon = load_icon();
        }
        copy_into(&mut nid.szInfoTitle, title);
        copy_into(&mut nid.szInfo, body);
        // SAFETY: `nid` is fully initialised.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let hwnd = HWND_CELL.load(Ordering::SeqCst) as HWND;
        if !hwnd.is_null() {
            // SAFETY: synchronous call into our own window; the proc removes the icon
            // before this returns, so the icon never outlives the process.
            unsafe {
                SendMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }
}
