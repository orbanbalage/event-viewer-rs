//! UTF-16 helpers for Win32 calls.

use windows::core::PCWSTR;

/// A NUL-terminated UTF-16 string that lives as long as this value.
#[derive(Clone)]
pub struct Wide(Vec<u16>);

impl Wide {
    pub fn new(s: &str) -> Self {
        Wide(s.encode_utf16().chain(std::iter::once(0)).collect())
    }

    pub fn pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// Reads a NUL-terminated UTF-16 string from a buffer (stops at the first NUL or the end).
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Reads a NUL-terminated UTF-16 string from a raw pointer.
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated UTF-16 string.
pub unsafe fn from_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller guarantees `p` points to a NUL-terminated UTF-16 string, so every element up to and
    // including the NUL is readable, and the first `len` form a valid slice.
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}
