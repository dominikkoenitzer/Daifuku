//! The accounts with a profile on this PC, as Windows lists them.

use std::io;
use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, RegEnumKeyExW, RegOpenKeyExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::apps::{Key, read_text};
use crate::environment::check;
use crate::wide::{from_wide, to_wide};

/// The key under `HKEY_LOCAL_MACHINE` with one key per account, named by SID.
const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";

/// The SID and the profile folder of every person's account that has signed
/// in on this PC, wherever that folder is, `None` for one whose folder does
/// not read. Any user may read it.
///
/// # Errors
///
/// When the list cannot be read.
pub fn profiles() -> io::Result<Vec<(String, Option<PathBuf>)>> {
    let path = to_wide(PROFILES);
    let mut key = HKEY::default();
    // SAFETY: path is NUL terminated and key is a valid out pointer.
    check(unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            None,
            KEY_ENUMERATE_SUB_KEYS,
            &raw mut key,
        )
    })?;
    let key = Key(key);
    let mut all = Vec::new();
    for index in 0.. {
        // The longest name a key may have, with its NUL.
        let mut name = [0u16; 256];
        let mut len = 256u32;
        // SAFETY: the key is open, and name has room for len characters.
        let read = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &raw mut len,
                None,
                None,
                None,
                None,
            )
        };
        if read == ERROR_NO_MORE_ITEMS {
            break;
        }
        if read != ERROR_SUCCESS {
            check(read)?;
        }
        let sid = from_wide(&name);
        if is_person(&sid) {
            let folder = read_text(&format!(r"{PROFILES}\{sid}"), "ProfileImagePath");
            all.push((sid, folder.map(PathBuf::from)));
        }
    }
    Ok(all)
}

/// Whether `sid` is a person's account, on this PC, in a domain or in Entra,
/// and not a service's, nor the copy Windows sets aside under `.bak` when a
/// profile did not load.
fn is_person(sid: &str) -> bool {
    (sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-"))
        && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_and_set_aside_copies_are_nobodys_account() {
        assert!(is_person("S-1-5-21-1-2-3-1001"));
        assert!(is_person("S-1-12-1-1-2-3-4"));
        for not in ["S-1-5-18", "S-1-5-21-1-2-3-1001.bak", "", "S-1-5-80-1"] {
            assert!(!is_person(not), "{not}");
        }
    }

    #[test]
    fn whoever_runs_this_is_listed_with_the_own_profile() {
        let sid = crate::setup::user_sid().unwrap();
        // A service account, as some build machines use, is left out.
        if !is_person(&sid) {
            return;
        }
        let all = profiles().unwrap();
        let (_, folder) = all
            .iter()
            .find(|(s, _)| s.eq_ignore_ascii_case(&sid))
            .unwrap_or_else(|| panic!("{sid}: {all:?}"));
        let folder = folder.as_ref().unwrap();
        assert!(folder.is_absolute() && folder.is_dir(), "{folder:?}");
    }
}
