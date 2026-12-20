//! Date and time formatting in the user's locale and time zone, like the built-in viewer.

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use windows::core::PCWSTR;

/// Formats a FILETIME (UTC) as local "short date long time", e.g. `05/12/2026 13:28:14`.
pub fn local_date_time(filetime: u64) -> String {
    // SAFETY: all pointers are to locals that outlive the calls, and output buffers are passed as slices with
    // their lengths. `dn`/`tn` count the NUL (0 means failure), so `max(1) - 1` stays within the 64-char buffers.
    unsafe {
        let ft = FILETIME {
            dwLowDateTime: filetime as u32,
            dwHighDateTime: (filetime >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
        let mut date = [0u16; 64];
        let mut time = [0u16; 64];
        let dn = GetDateFormatEx(
            PCWSTR::null(),
            DATE_SHORTDATE,
            Some(&local),
            PCWSTR::null(),
            Some(&mut date),
            PCWSTR::null(),
        );
        let tn = GetTimeFormatEx(
            PCWSTR::null(),
            TIME_FORMAT_FLAGS(0),
            Some(&local),
            PCWSTR::null(),
            Some(&mut time),
        );
        let d = String::from_utf16_lossy(&date[..(dn.max(1) - 1) as usize]);
        let t = String::from_utf16_lossy(&time[..(tn.max(1) - 1) as usize]);
        format!("{d} {t}")
    }
}

/// A FILETIME (UTC) as local time, for date pickers.
pub fn to_local_systemtime(filetime: u64) -> SYSTEMTIME {
    let ft = FILETIME {
        dwLowDateTime: filetime as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all pointers are to locals that outlive the calls.
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return utc;
        }
    }
    local
}

/// A local time from a date picker as a FILETIME (UTC).
pub fn from_local_systemtime(local: &SYSTEMTIME) -> Option<u64> {
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    // SAFETY: all pointers are to locals (or `local`) that outlive the calls.
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
    }
    Some(ft.dwLowDateTime as u64 | ((ft.dwHighDateTime as u64) << 32))
}
