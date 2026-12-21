//! Plain-text access to the Windows clipboard (no extra crate).

use std::io;

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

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
