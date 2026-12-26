//! Who on this PC has Daifuku. One install in Program Files serves every
//! user, so an uninstall takes only the user's own part while another one
//! still has it.

use std::path::{Path, PathBuf};

use daifuku_core::agents;

/// The folder in the install folder with one file per user who installed,
/// named by SID and holding that user's profile folder, or nothing once that
/// user uninstalled. Beside the programs only administrators can write it,
/// and it goes with them.
pub const FOLDER: &str = "users";

/// The most of another user's settings file read, in bytes.
const MAX_SETTINGS: u64 = 4 << 20;

/// The file that says the user `sid` has the Daifuku installed in `to`.
pub fn note_of(to: &Path, sid: &str) -> PathBuf {
    to.join(FOLDER).join(sid)
}

/// Writes that file for the user whose profile is `profile`.
pub fn note(file: &Path, profile: &Path) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, profile.to_string_lossy().as_bytes())
}

/// Empties that file: the user has uninstalled.
pub fn leave(file: &Path) -> std::io::Result<()> {
    note(file, Path::new(""))
}

/// What such a file says of its user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Noted {
    /// Has Daifuku.
    Has,
    /// Uninstalled.
    Left,
    /// The file cannot be read, or holds something else.
    Unclear,
    /// There is no file: never installed, or before there were such files.
    Nothing,
}

/// What the file at `file` says.
pub fn noted(file: &Path) -> Noted {
    match std::fs::read_to_string(file) {
        Ok(text) if text.trim().is_empty() => Noted::Left,
        Ok(text) if Path::new(text.trim()).is_absolute() => Noted::Has,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Noted::Nothing,
        _ => Noted::Unclear,
    }
}

/// The accounts with such a file, for when Windows does not list them, each
/// without its profile: the file names it.
pub fn accounts(to: &Path) -> Vec<(String, Option<PathBuf>)> {
    entries(&to.join(FOLDER))
        .into_iter()
        .filter_map(|file| Some((file.file_name()?.to_str()?.to_owned(), None)))
        .collect()
}

/// The profile of a user other than `sid`, whose own is `profile`, who still
/// has the Daifuku installed in `to`, among `accounts`, each a SID and its
/// profile, or `None` to take the one the user's file names. What that file
/// says decides, and one that is unclear counts as having it; the file itself
/// is returned when nothing says where the profile is. For an install before
/// those files, Daifuku's hooks in that profile do, or a logon task, which
/// `has_task` finds by SID. An account whose profile is gone has nothing.
pub fn other(
    to: &Path,
    sid: &str,
    profile: &Path,
    accounts: &[(String, Option<PathBuf>)],
    has_task: impl Fn(&str) -> bool,
) -> Option<PathBuf> {
    accounts.iter().find_map(|(theirs, folder)| {
        if theirs.eq_ignore_ascii_case(sid) {
            return None;
        }
        let file = note_of(to, theirs);
        let says = noted(&file);
        let named = || {
            let text = std::fs::read_to_string(&file).ok()?;
            (says == Noted::Has).then(|| PathBuf::from(text.trim()))
        };
        let Some(folder) = folder.clone().or_else(named) else {
            return (says == Noted::Unclear).then_some(file);
        };
        // An account that moved, as into a domain, can leave its old SID
        // with the same profile.
        let has = !super::install::same_path(&folder, profile)
            && folder.is_dir()
            && match says {
                Noted::Has | Noted::Unclear => true,
                Noted::Left => false,
                Noted::Nothing => has_hooks(&folder) || has_task(theirs),
            };
        has.then_some(folder)
    })
}

/// Whether an agent's settings in `profile` have Daifuku's hooks. Read as
/// administrator from folders their user can change, so no link is followed,
/// and nothing but the answer leaves here.
fn has_hooks(profile: &Path) -> bool {
    let itself = |p: &Path| std::fs::symlink_metadata(p).ok();
    [[".claude", "settings.json"], [".codex", "hooks.json"]]
        .iter()
        .any(|[folder, name]| {
            let folder = profile.join(folder);
            let file = folder.join(name);
            itself(profile).is_some_and(|m| m.is_dir())
                && itself(&folder).is_some_and(|m| m.is_dir())
                && itself(&file).is_some_and(|m| m.is_file() && m.len() <= MAX_SETTINGS)
                && std::fs::read(&file)
                    .ok()
                    .and_then(|b| daifuku_core::config::decode(&b).ok())
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .is_some_and(|mut s| agents::remove_hooks(&mut s) > 0)
        })
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.path()).collect()
}

/// Deletes from the data folder `dir`, shared by every user, the files an
/// elevated daemon keeps for `sid` alone. Returns how many went.
pub fn remove_own_files(dir: &Path, sid: &str) -> std::io::Result<usize> {
    let mut removed = 0;
    for file in own_files(dir, sid) {
        std::fs::remove_file(file)?;
        removed += 1;
    }
    Ok(removed)
}

/// Those files: `state-<SID>.json` and its like, with what a broken one was
/// put aside as.
fn own_files(dir: &Path, sid: &str) -> Vec<PathBuf> {
    let mine = format!("-{sid}.");
    let of_mine = |p: &PathBuf| {
        p.is_file()
            && p.file_name()
                .is_some_and(|n| n.to_string_lossy().contains(&mine))
    };
    entries(dir).into_iter().filter(of_mine).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANNA: &str = "S-1-5-21-1-2-3-1001";
    const BEN: &str = "S-1-5-21-1-2-3-1002";

    struct Pc(PathBuf);

    impl Pc {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("daifuku-users-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["program", "Users/anna", "Users/ben"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            Self(dir)
        }

        fn program(&self) -> PathBuf {
            self.0.join("program")
        }

        fn profile(&self, user: &str) -> PathBuf {
            self.0.join("Users").join(user)
        }

        fn installs(&self, sid: &str, user: &str) {
            note(&note_of(&self.program(), sid), &self.profile(user)).unwrap();
        }

        fn hooks(&self, user: &str, program: &str) {
            let dir = self.profile(user).join(".claude");
            std::fs::create_dir_all(&dir).unwrap();
            let settings = serde_json::json!({"hooks": {"Stop": [{"hooks": [
                {"type": "command", "command": program, "args": ["hook"]}
            ]}]}});
            std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
        }

        /// Who but Anna has it, by folder name, on a PC with the accounts
        /// `sids`, where only those in `tasks` have a logon task.
        fn other_of(&self, accounts: &[(&str, PathBuf)], tasks: &[&str]) -> Option<String> {
            let accounts: Vec<_> = accounts
                .iter()
                .map(|(sid, folder)| ((*sid).to_owned(), Some(folder.clone())))
                .collect();
            let found = other(
                &self.program(),
                ANNA,
                &self.profile("anna"),
                &accounts,
                |sid| tasks.contains(&sid),
            );
            found.map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        }

        /// The same when Windows does not list the accounts.
        fn other_by_files(&self) -> Option<String> {
            let to = self.program();
            let found = other(&to, ANNA, &self.profile("anna"), &accounts(&to), |_| false);
            found.map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        }

        /// The same with Anna's and Ben's accounts, and no task.
        fn other(&self) -> Option<String> {
            let of = |sid, user| (sid, self.profile(user));
            self.other_of(&[of(ANNA, "anna"), of(BEN, "ben")], &[])
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const EXE: &str = r"C:\Program Files\Daifuku\daifuku.exe";

    #[test]
    fn another_user_has_it_until_that_one_uninstalls_or_the_profile_goes() {
        let pc = Pc::new("noted");
        assert_eq!(pc.other(), None, "nobody");
        pc.installs(ANNA, "anna");
        assert_eq!(pc.other(), None, "only her own");
        pc.installs(BEN, "ben");
        assert_eq!(pc.other().as_deref(), Some("ben"));
        // Without Windows' list, or with no folder in it, the file says where.
        assert_eq!(pc.other_by_files(), pc.other());
        let bens = note_of(&pc.program(), BEN);
        assert_eq!(noted(&bens), Noted::Has);
        leave(&bens).unwrap();
        assert_eq!(noted(&bens), Noted::Left);
        assert_eq!(pc.other(), None, "Ben uninstalled");
        // His settings came back from a copy, hooks and all.
        pc.hooks("ben", EXE);
        assert_eq!(pc.other(), None, "Ben uninstalled all the same");
        pc.installs(BEN, "ben");
        std::fs::remove_dir_all(pc.profile("ben")).unwrap();
        assert_eq!(pc.other(), None, "Ben's profile is gone");
    }

    #[test]
    fn a_user_whose_install_left_no_file_is_known_by_the_hooks_or_the_task() {
        let pc = Pc::new("hooks");
        pc.hooks("anna", EXE);
        assert_eq!(pc.other(), None, "her own hooks");
        assert_eq!(noted(&note_of(&pc.program(), ANNA)), Noted::Nothing);
        pc.hooks("ben", r"C:\Tools\other.exe");
        assert_eq!(pc.other(), None, "hooks of something else");
        let ben = (BEN, pc.profile("ben"));
        assert_eq!(pc.other_of(&[ben], &[BEN]).as_deref(), Some("ben"));
        pc.hooks("ben", EXE);
        assert_eq!(pc.other().as_deref(), Some("ben"));
    }

    #[test]
    fn a_folder_that_is_no_accounts_profile_does_not_keep_the_program() {
        let pc = Pc::new("old");
        pc.hooks("anna.old", EXE);
        assert_eq!(pc.other(), None, "a copy of a profile");
        // The SID her account had before it moved into a domain.
        let moved = [(BEN, pc.profile("anna"))];
        pc.hooks("anna", EXE);
        assert_eq!(pc.other_of(&moved, &[]), None, "her own profile");
        // Windows may name another folder for her than her session does.
        let hers = [(ANNA, pc.profile("ben"))];
        assert_eq!(pc.other_of(&hers, &[ANNA]), None, "her own account");
        // An account's profile counts wherever it is.
        let far = pc.0.join("other drive/ben");
        std::fs::create_dir_all(pc.0.join("other drive")).unwrap();
        pc.hooks("ben", EXE);
        std::fs::rename(pc.profile("ben"), &far).unwrap();
        assert_eq!(pc.other_of(&[(BEN, far)], &[]).as_deref(), Some("ben"));
    }

    #[test]
    fn a_file_that_says_nothing_clear_leaves_the_program() {
        let pc = Pc::new("unclear");
        pc.installs(BEN, "ben");
        let bens = note_of(&pc.program(), BEN);
        std::fs::write(&bens, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(noted(&bens), Noted::Unclear);
        assert_eq!(pc.other().as_deref(), Some("ben"));
        assert_eq!(pc.other_by_files().as_deref(), Some(BEN), "the file itself");
        leave(&bens).unwrap();
        assert_eq!(pc.other_by_files(), None);
    }

    #[test]
    fn a_purge_for_one_user_takes_only_that_users_files() {
        let pc = Pc::new("purge");
        let data = pc.program();
        let mine = [format!("state-{ANNA}.json"), format!("peers-{ANNA}.json")];
        // One SID can start as another one does.
        let kept = [
            "daifuku.json".to_owned(),
            format!("state-{BEN}.json"),
            format!("state-{ANNA}0.json"),
        ];
        for name in mine.iter().chain(&kept) {
            std::fs::write(data.join(name), "{}").unwrap();
        }
        assert_eq!(remove_own_files(&data, ANNA).unwrap(), 2);
        assert!(kept.iter().all(|n| data.join(n).is_file()));
        assert!(!mine.iter().any(|n| data.join(n).exists()));
    }
}
