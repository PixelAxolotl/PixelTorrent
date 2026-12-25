//! Notification-area (tray) icon with balloon/toast notices.
//!
//! A hidden window on its own thread owns the icon and its message loop.
//! The icon is the exe's own icon resource (id 1, see `build.rs`); builds
//! without it (tests, non-MSVC) fall back to Windows' stock application icon.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::HSTRING;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, RegisterClassW, RegisterWindowMessageW, SendMessageW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_QUERYENDSESSION,
    WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

const TRAY_MSG: u32 = WM_APP + 1;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;
const ICON_ID: u32 = 1;
const MENU_OPEN: usize = 1;
const MENU_ADD_FILE: usize = 2;
const MENU_ADD_LINK: usize = 3;
const MENU_TOGGLE_PAUSE: usize = 4;
const MENU_QUIT: usize = 5;

/// What the user asked for through the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// Show the main window (notice click or menu).
    Open,
    /// Show the window, or hide it when it is already in front.
    Toggle,
    /// Pick a .torrent file to add.
    AddFile,
    /// Show the window and focus the magnet-link box.
    AddLink,
    /// Pause every active/queued job, or resume all paused jobs.
    TogglePauseAll,
    /// Quit the app (icon menu).
    Quit,
}

/// Which icon variant to show: the dark-tile one (resource 1) or the light-tile one (resource 2).
static DARK: AtomicBool = AtomicBool::new(true);
static ALL_PAUSED: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);
static DOUBLE_CLICK_UP: AtomicBool = AtomicBool::new(false);
static TOOLTIP: OnceLock<Mutex<String>> = OnceLock::new();
static CALLBACK: OnceLock<Box<dyn Fn(TrayEvent) + Send + Sync>> = OnceLock::new();
static SESSION_END: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
/// Shown toasts that stay clickable.
const MAX_LIVE_TOASTS: usize = 20;
/// Shown toasts stay alive so Windows can deliver their Activated event.
static LIVE_TOASTS: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());

fn tooltip_cache() -> &'static Mutex<String> {
    TOOLTIP.get_or_init(|| Mutex::new(String::new()))
}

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

/// Update the hover tooltip; repeated identical text is ignored.
pub fn set_tooltip(text: &str) {
    {
        let mut last = tooltip_cache().lock().unwrap_or_else(|e| e.into_inner());
        if *last == text {
            return;
        }
        *last = text.to_owned();
    }
    let hwnd = HWND_CELL.load(Ordering::SeqCst) as HWND;
    if hwnd.is_null() {
        return;
    }
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_TIP;
    copy_into(&mut nid.szTip, text);
    // SAFETY: `nid` is fully initialised.
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Remember whether the tray menu should offer "Pause all" or "Resume all", and
/// whether the app lock greys it out.
pub fn set_all_paused(paused: bool, locked: bool) {
    ALL_PAUSED.store(paused, Ordering::SeqCst);
    LOCKED.store(locked, Ordering::SeqCst);
}

fn add_icon(hwnd: HWND) {
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = TRAY_MSG;
    nid.hIcon = load_icon();
    let cached = tooltip_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let tip = if cached.is_empty() {
        "PixelTorrent"
    } else {
        cached.as_str()
    };
    copy_into(&mut nid.szTip, tip);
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

/// What to save when Windows shuts down, restarts or signs out. It runs on the
/// tray thread and must finish there: the process can end as soon as it returns.
pub fn on_session_end(save: impl Fn() + Send + Sync + 'static) {
    let _ = SESSION_END.set(Box::new(save));
}

fn session_end() {
    if let Some(save) = SESSION_END.get() {
        save();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == TRAY_MSG {
        match (lparam as u32) & 0xFFFF {
            m if m == WM_LBUTTONDOWN => {
                DOUBLE_CLICK_UP.store(false, Ordering::SeqCst);
            }
            // A double-click opens the window and swallows the trailing
            // button-up so it cannot toggle the window straight back.
            m if m == WM_LBUTTONUP => {
                if !DOUBLE_CLICK_UP.swap(false, Ordering::SeqCst) {
                    emit(TrayEvent::Toggle);
                }
            }
            m if m == WM_LBUTTONDBLCLK => {
                DOUBLE_CLICK_UP.store(true, Ordering::SeqCst);
                emit(TrayEvent::Open);
            }
            m if m == NIN_BALLOONUSERCLICK => {
                emit(TrayEvent::Open);
            }
            m if m == WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                let open = wide("Open PixelTorrent");
                let add_file = wide("Add file…");
                let add_link = wide("Add link…");
                let pause_all = wide(if ALL_PAUSED.load(Ordering::SeqCst) {
                    "Resume all"
                } else {
                    "Pause all"
                });
                let quit = wide("Quit");
                AppendMenuW(menu, MF_STRING, MENU_OPEN, open.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(menu, MF_STRING, MENU_ADD_FILE, add_file.as_ptr());
                AppendMenuW(menu, MF_STRING, MENU_ADD_LINK, add_link.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                let pause_flags = if LOCKED.load(Ordering::SeqCst) {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                };
                AppendMenuW(menu, pause_flags, MENU_TOGGLE_PAUSE, pause_all.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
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
                    MENU_ADD_FILE => emit(TrayEvent::AddFile),
                    MENU_ADD_LINK => emit(TrayEvent::AddLink),
                    MENU_TOGGLE_PAUSE => emit(TrayEvent::TogglePauseAll),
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
    // No window is closed at shutdown, so this is the only notice. Saved on the
    // question too, in case the process ends before this window gets the rest.
    if msg == WM_QUERYENDSESSION {
        session_end();
        return 1;
    }
    if msg == WM_ENDSESSION {
        if wparam != 0 {
            session_end();
        }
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

    /// Show a notice as a Windows toast so it stays in the notification list,
    /// falling back to a tray balloon if WinRT refuses it.
    pub fn notify(&self, title: &str, body: &str, warning: bool) {
        if let Err(e) = show_toast(title, body) {
            log::warn!("Windows toast refused ({e}); falling back to tray balloon");
            self.notify_balloon(title, body, warning);
        }
    }

    fn notify_balloon(&self, title: &str, body: &str, warning: bool) {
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
        send_notice(
            nid,
            |nid| unsafe { Shell_NotifyIconW(NIM_MODIFY, nid) } != 0,
        );
    }
}

/// Escape text for the toast XML document.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// ToastGeneric XML for a title and body, escaped for an XML document.
pub fn toast_xml(title: &str, body: &str) -> String {
    format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        xml_escape(title),
        xml_escape(body)
    )
}

/// Clicking a toast opens the window while the app is still running.
fn toast_activated(
    _sender: windows::core::Ref<'_, ToastNotification>,
    _args: windows::core::Ref<'_, windows::core::IInspectable>,
) -> windows::core::Result<()> {
    emit(TrayEvent::Open);
    Ok(())
}

/// Send a Windows toast under PixelTorrent's registered AppUserModelID.
pub fn show_toast(title: &str, body: &str) -> windows::core::Result<()> {
    // WinRT calls need this thread initialized; an existing STA is fine too.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(toast_xml(title, body)))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.Activated(&TypedEventHandler::new(toast_activated))?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
        crate::winreg::active_app_id(),
    ))?;
    notifier.Show(&toast)?;
    keep_newest(
        &mut LIVE_TOASTS.lock().unwrap_or_else(|e| e.into_inner()),
        toast,
    );
    Ok(())
}

fn keep_newest<T>(shown: &mut Vec<T>, new: T) {
    shown.push(new);
    let extra = shown.len().saturating_sub(MAX_LIVE_TOASTS);
    shown.drain(..extra);
}

/// Windows can refuse a custom icon, and the notice still has to get through.
fn send_notice(mut nid: NOTIFYICONDATAW, mut send: impl FnMut(&NOTIFYICONDATAW) -> bool) {
    if send(&nid) {
        return;
    }
    log::warn!("Windows refused the tray notice");
    if !nid.hBalloonIcon.is_null() {
        nid.dwInfoFlags = 1; // NIIF_INFO
        nid.hBalloonIcon = std::ptr::null_mut();
        if !send(&nid) {
            log::warn!("Windows refused the plain tray notice too");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_logo_notice_is_sent_again_without_the_logo() {
        let mut nid = base_data(std::ptr::null_mut());
        nid.dwInfoFlags = 0x4 | 0x20;
        nid.hBalloonIcon = std::ptr::dangling_mut();
        let mut sent = Vec::new();
        send_notice(nid, |n| {
            sent.push((n.dwInfoFlags, n.hBalloonIcon.is_null()));
            sent.len() > 1
        });
        assert_eq!(sent, [(0x24, false), (1, true)]);
    }

    #[test]
    fn only_the_newest_twenty_toasts_are_kept() {
        let mut shown = Vec::new();
        for n in 1..=25 {
            keep_newest(&mut shown, n);
        }
        assert_eq!(shown, (6..=25).collect::<Vec<_>>());
    }

    #[test]
    fn toast_xml_escapes_title_and_body() {
        let xml = toast_xml("A & B <x>", "\"done\" 'ok'");
        assert!(xml.contains("<text>A &amp; B &lt;x&gt;</text>"), "{xml}");
        assert!(
            xml.contains("<text>&quot;done&quot; &apos;ok&apos;</text>"),
            "{xml}"
        );
        assert!(xml.starts_with("<toast><visual><binding template=\"ToastGeneric\">"));
    }

    #[test]
    fn activating_a_toast_requests_opening_the_window() {
        static OPENED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let _ = CALLBACK.set(Box::new(|event| {
            if event == TrayEvent::Open {
                OPENED.fetch_add(1, Ordering::SeqCst);
            }
        }));
        let doc = XmlDocument::new().unwrap();
        doc.LoadXml(&HSTRING::from(toast_xml("Title", "Body")))
            .unwrap();
        let toast = ToastNotification::CreateToastNotification(&doc).unwrap();
        let sender = windows::core::Ref::from(&toast);
        let args = windows::core::Ref::<windows::core::IInspectable>::default();
        toast_activated(sender, args).unwrap();
        assert_eq!(OPENED.load(Ordering::SeqCst), 1);
    }
}
