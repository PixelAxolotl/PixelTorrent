//! Plain-text access to the Windows clipboard (no extra crate).

use std::io;

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

// CF_UNICODETEXT from Win32_System_Ole (literal keeps that feature off).
const CF_UNICODETEXT: u32 = 13;

/// Replace the clipboard contents with `text`.
pub fn set_text(text: &str) -> io::Result<()> {
    let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the handle is checked, filled within its size, and given to the
    // clipboard (or freed on failure); the clipboard is always closed. The
    // memory is prepared before opening the clipboard so a failed allocation
    // never empties what the user already had.
    unsafe {
        let len = units.len() * std::mem::size_of::<u16>();
        let handle = GlobalAlloc(GMEM_MOVEABLE, len);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ptr = GlobalLock(handle) as *mut u16;
        if ptr.is_null() {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            return Err(err);
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
        GlobalUnlock(handle);

        if OpenClipboard(std::ptr::null_mut()) == 0 {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            return Err(err);
        }
        if EmptyClipboard() == 0 {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            CloseClipboard();
            return Err(err);
        }
        if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
            let err = io::Error::last_os_error();
            GlobalFree(handle);
            CloseClipboard();
            return Err(err);
        }
        CloseClipboard();
    }
    Ok(())
}

/// Longer text is not read.
const MAX_UNITS: usize = 512 * 1024;

/// Reads the clipboard when it changed.
#[derive(Default)]
pub struct Reader {
    /// Sequence number of what was read last.
    seen: Option<u32>,
}

impl Reader {
    /// Read again next time, changed or not.
    pub fn forget(&mut self) {
        self.seen = None;
    }

    /// The text on the clipboard if it changed since the last call; empty when
    /// it holds no text, or something its owner hides from other programs.
    /// `None` also when another program has the clipboard open: ask again.
    pub fn changed(&mut self) -> Option<String> {
        // SAFETY: no arguments, no pointers.
        let now = unsafe { GetClipboardSequenceNumber() };
        if self.seen == Some(now) {
            return None;
        }
        let text = if hidden_from_monitors() {
            String::new()
        } else {
            read_text()?
        };
        self.seen = Some(now);
        Some(text)
    }
}

/// Password managers mark what they copy with this format.
fn hidden_from_monitors() -> bool {
    let name: Vec<u16> = "ExcludeClipboardContentFromMonitorProcessing"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    unsafe {
        let format = RegisterClipboardFormatW(name.as_ptr());
        format != 0 && IsClipboardFormatAvailable(format) != 0
    }
}

/// `None` when the clipboard cannot be opened right now.
fn read_text() -> Option<String> {
    // SAFETY: the data belongs to the clipboard and is only read, within its
    // size, while the clipboard is open; the clipboard is always closed.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut text = String::new();
        let handle = GetClipboardData(CF_UNICODETEXT);
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let len = GlobalSize(handle) / std::mem::size_of::<u16>();
                if len <= MAX_UNITS {
                    let units = std::slice::from_raw_parts(ptr, len);
                    let end = units.iter().position(|u| *u == 0).unwrap_or(len);
                    text = String::from_utf16_lossy(&units[..end]);
                }
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        Some(text)
    }
}
