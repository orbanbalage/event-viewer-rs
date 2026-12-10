//! SID -> "DOMAIN\name", cached. Lookups can be slow (domain controllers), so they only run on worker threads.

use crate::wide::{Wide, from_wide};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{LookupAccountSidW, PSID, SID_NAME_USE};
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
