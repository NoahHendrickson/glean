//! Plain text to and from the clipboard, for the feedback form's text box.
//! Only Unicode text is read; anything else on the clipboard is ignored.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};

/// `CF_UNICODETEXT`.
const UNICODE_TEXT: u32 = 13;
/// More than this is not read: the box holds 4000 characters.
const MAX_UNITS: usize = 64 * 1024;

/// The clipboard's text, if it holds any.
pub fn get_text(owner: HWND) -> Option<String> {
    unsafe {
        IsClipboardFormatAvailable(UNICODE_TEXT).ok()?;
        OpenClipboard(Some(owner)).ok()?;
        let text = read(GetClipboardData(UNICODE_TEXT).ok());
        let _ = CloseClipboard();
        text
    }
}

/// Reads the text in a clipboard handle, up to its NUL or `MAX_UNITS`.
unsafe fn read(handle: Option<HANDLE>) -> Option<String> {
    let global = HGLOBAL(handle?.0);
    unsafe {
        let ptr = GlobalLock(global) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let units = (GlobalSize(global) / 2).min(MAX_UNITS);
        let slice = std::slice::from_raw_parts(ptr, units);
        let len = slice.iter().position(|&c| c == 0).unwrap_or(units);
        let text = String::from_utf16_lossy(&slice[..len]);
        let _ = GlobalUnlock(global);
        Some(text)
    }
}

/// Puts `text` on the clipboard. Returns true if it is there; a failure
/// (the clipboard is busy, say) is logged and otherwise ignored. The text
/// is in memory before the clipboard is emptied, so a failure there leaves
/// what was on it.
pub fn set_text(owner: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let Some(global) = filled(&wide) else { return false };
        if OpenClipboard(Some(owner)).is_err() {
            log::debug!("overlay: the clipboard is busy");
            let _ = GlobalFree(Some(global));
            return false;
        }
        let _ = EmptyClipboard();
        // The clipboard owns the memory once this succeeds; until then it
        // is ours to free.
        let done = SetClipboardData(UNICODE_TEXT, Some(HANDLE(global.0))).is_ok();
        if !done {
            let _ = GlobalFree(Some(global));
        }
        let _ = CloseClipboard();
        done
    }
}

/// Movable memory holding `wide`, as the clipboard takes it; None if it
/// can't be had.
unsafe fn filled(wide: &[u16]) -> Option<HGLOBAL> {
    unsafe {
        let global = match GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            Ok(global) => global,
            Err(e) => {
                log::debug!("overlay: clipboard memory: {e}");
                return None;
            }
        };
        let ptr = GlobalLock(global) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(global));
            return None;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(global);
        Some(global)
    }
}
