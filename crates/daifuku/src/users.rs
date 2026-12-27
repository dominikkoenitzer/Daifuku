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

/// The profile the file at `file` names, `None` when it is not there.
fn noted(file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(PathBuf::from(text.trim()))
}

/// Whether the file says that its user has Daifuku.
pub fn has_it(file: &Path) -> bool {
    noted(file).is_some_and(|p| p.is_absolute())
}

/// Whether the file says that its user uninstalled. One whose install left
/// no file has not.
pub fn has_left(file: &Path) -> bool {
    noted(file).is_some_and(|p| p.as_os_str().is_empty())
}

/// Whether a user other than `sid`, whose profile is `profile`, still has
/// the Daifuku installed in `to`: one whose install left its file, as long
/// as that profile is there, or, for an install before those files, one
/// with Daifuku's hooks in the settings in a profile beside this one.
pub fn others(to: &Path, sid: &str, profile: &Path) -> bool {
    let still = entries(&to.join(FOLDER)).into_iter().any(|file| {
        let own = file
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(sid));
        !own && has_it(&file) && noted(&file).is_some_and(|p| p.is_dir())
    });
    still
        || profile.parent().is_some_and(|all| {
            entries(all)
                .into_iter()
                .any(|p| !super::install::same_path(&p, profile) && has_hooks(&p))
        })
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.path()).collect()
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

        /// Whether another user than Anna has it.
        fn others(&self) -> bool {
            others(&self.program(), ANNA, &self.profile("anna"))
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn another_user_has_it_until_that_one_uninstalls_or_the_account_goes() {
        let pc = Pc::new("noted");
        assert!(!pc.others(), "nobody");
        pc.installs(ANNA, "anna");
        assert!(!pc.others(), "only her own");
        pc.installs(BEN, "ben");
        assert!(pc.others());
        let bens = note_of(&pc.program(), BEN);
        assert!(has_it(&bens) && !has_left(&bens));
        leave(&bens).unwrap();
        assert!(!pc.others(), "Ben uninstalled");
        assert!(!has_it(&bens) && has_left(&bens));
        pc.installs(BEN, "ben");
        std::fs::remove_dir_all(pc.profile("ben")).unwrap();
        assert!(!pc.others(), "Ben's account is gone");
    }

    #[test]
    fn a_user_whose_install_left_no_file_is_known_by_the_hooks() {
        let pc = Pc::new("hooks");
        let exe = r"C:\Program Files\Daifuku\daifuku.exe";
        pc.hooks("anna", exe);
        assert!(!pc.others(), "her own hooks");
        let hers = note_of(&pc.program(), ANNA);
        assert!(!has_it(&hers) && !has_left(&hers), "nothing is noted");
        pc.hooks("ben", r"C:\Tools\other.exe");
        assert!(!pc.others(), "hooks of something else");
        pc.hooks("ben", exe);
        assert!(pc.others());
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
