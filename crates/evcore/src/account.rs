//! SID -> "DOMAIN\name", cached. Lookups can be slow (domain controllers), so they only run on worker threads.

use crate::wide::{Wide, from_wide};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{LookupAccountNameW, LookupAccountSidW, PSID, SID_NAME_USE};
use windows::core::{PCWSTR, PWSTR};

fn cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The account name for a SID string like `S-1-5-18`, or the SID itself if it can't be resolved.
pub fn account_name(sid: &str) -> String {
    if let Some(name) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(sid) {
        return name.clone();
    }
    let name = lookup(sid).unwrap_or_else(|| sid.to_string());
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(sid.to_string(), name.clone());
    name
}

/// The SID string of an account name like `NT AUTHORITY\SYSTEM` or `alice`, if Windows knows it.
pub fn sid_of(name: &str) -> Option<String> {
    // SAFETY: `w` outlives the calls. `sid` and `domain` are passed with their lengths (bytes and chars).
    // `text` is allocated by ConvertSidToStringSidW and freed once with LocalFree after it is copied.
    unsafe {
        let w = Wide::new(name);
        let mut sid = [0u8; 68]; // SECURITY_MAX_SID_SIZE
        let mut domain = [0u16; 256];
        let mut sid_len = sid.len() as u32;
        let mut domain_len = domain.len() as u32;
        let mut use_ = SID_NAME_USE::default();
        let psid = PSID(sid.as_mut_ptr().cast());
        LookupAccountNameW(
            PCWSTR::null(),
            w.pcwstr(),
            Some(psid),
            &mut sid_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut use_,
        )
        .ok()?;
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(psid, &mut text).ok()?;
        let out = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        out
    }
}

fn lookup(sid: &str) -> Option<String> {
    // SAFETY: `w` outlives the call. `psid` is allocated by ConvertStringSidToSidW and freed once with LocalFree
    // after its last use. `name` and `domain` are passed with their lengths in chars.
    unsafe {
        let w = Wide::new(sid);
        let mut psid = PSID::default();
        ConvertStringSidToSidW(w.pcwstr(), &mut psid).ok()?;
        let mut name = [0u16; 256];
        let mut domain = [0u16; 256];
        let mut name_len = name.len() as u32;
        let mut domain_len = domain.len() as u32;
        let mut use_ = SID_NAME_USE::default();
        let ok = LookupAccountSidW(
            PCWSTR::null(),
            psid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut use_,
        );
        let _ = LocalFree(Some(HLOCAL(psid.0)));
        ok.ok()?;
        let n = from_wide(&name);
        let d = from_wide(&domain);
        Some(if d.is_empty() { n } else { format!("{d}\\{n}") })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_and_sids_go_both_ways() {
        let name = super::account_name("S-1-5-18");
        assert_ne!(name, "S-1-5-18");
        assert_eq!(super::sid_of(&name).as_deref(), Some("S-1-5-18"));
        assert_eq!(super::sid_of("no such account here 42"), None);
    }
}
