//! The tasks the daemon handed out from fleets' backlogs.
//!
//! A backlog is the user's own file, so the daemon reads it, and the claims
//! folder beside it, with the user's rights and never writes there. Which
//! task went to which terminal is the daemon's own record, kept with its
//! state in its locked folder.

use std::io::Read;
use std::path::{Path, PathBuf};

use daifuku_core::backlog::{self, Task};
use daifuku_core::config::{folder_key, io_reason};
use daifuku_core::saved::Stamp;
use serde::{Deserialize, Serialize};

/// The most tasks handed out at once, across every backlog.
pub const MAX_CLAIMS: usize = 256;

/// The largest backlog read.
const MAX_BACKLOG: u64 = 4 * 1024 * 1024;

/// One task handed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    /// The backlog it is in, as the config names it.
    pub backlog: PathBuf,
    /// Its id there.
    pub id: String,
    /// The terminal it went to, 0 once that closed.
    pub window: u64,
    /// The session it went to.
    pub session: String,
    /// When, by the start of Windows and its interrupt time; none from a
    /// version that kept the clock time.
    #[serde(default)]
    pub since: Stamp,
    /// The fleet it was handed out for, so the claim follows that fleet's
    /// backlog when the config names another file; none from a version that
    /// did not keep it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet: Option<String>,
    /// The backlog its agent was told of, once the claim moved on to another
    /// file: what it marks there counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<PathBuf>,
    /// Its agent marked it finished there. It is no longer that agent's, and
    /// not given out again while the other file still lists it as open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub over: bool,
}

/// A backlog as read.
#[derive(Debug, Default)]
pub struct Backlog {
    /// Its tasks, in the file's order.
    pub tasks: Vec<Task>,
    /// The open ones a folder in `claims` beside the file says someone else
    /// took, as agents that claim by hand mark them.
    pub taken: Vec<String>,
}

/// Reads the backlog at `path`, with the rights of the user at the desktop
/// when the daemon runs `elevated`: a link in the user's folders then leads
/// nowhere the user could not read anyway.
///
/// # Errors
///
/// One plain sentence, when the file cannot be read.
pub fn read(path: &Path, elevated: bool) -> Result<Backlog, String> {
    if elevated {
        daifuku_win::process::as_shell_user(|| read_as_user(path))
            .map_err(|e| format!("could not read it with your rights: {}", io_reason(&e)))?
    } else {
        read_as_user(path)
    }
}

/// Whether there is no file at `path`, asked with the same rights as [`read`]:
/// an elevated daemon does not see a drive the user mapped.
pub fn gone(path: &Path, elevated: bool) -> bool {
    let gone = || std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if elevated {
        daifuku_win::process::as_shell_user(gone).unwrap_or(false)
    } else {
        gone()
    }
}

fn read_as_user(path: &Path) -> Result<Backlog, String> {
    let file = std::fs::File::open(path).map_err(|e| io_reason(&e))?;
    let mut bytes = Vec::new();
    file.take(MAX_BACKLOG + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_reason(&e))?;
    if bytes.len() as u64 > MAX_BACKLOG {
        return Err("it is larger than 4 MiB".to_owned());
    }
    let text = daifuku_core::config::decode(&bytes).map_err(|e| io_reason(&e))?;
    let tasks = backlog::parse(&text);
    let claims = path.parent().map(|d| d.join("claims"));
    let taken = tasks
        .iter()
        .filter(|t| t.is_open())
        .filter(|t| claims.as_ref().is_some_and(|c| c.join(&t.id).is_dir()))
        .map(|t| t.id.clone())
        .collect();
    Ok(Backlog { tasks, taken })
}

/// Every task handed out, and where they are kept.
#[derive(Debug, Default)]
pub struct Queue {
    /// Oldest first.
    claims: Vec<Claim>,
    /// Where the claims are kept across a restart, `None` when they are not,
    /// as for the daemon's other state.
    pub file: Option<PathBuf>,
    /// The last save failed, so the next look tries it again.
    unsaved: std::cell::Cell<bool>,
    /// Claims, as backlog key and task id, whose task the last read of its
    /// backlog did not list, and the look that was. One such read may be a
    /// file caught halfway through a rewrite; a claim goes only when a read
    /// of a later look agrees.
    missing: Vec<(Vec<String>, String, u64)>,
    /// Which look this is: see [`Queue::next_look`].
    look: u64,
}

impl Queue {
    /// The tasks handed out from the backlog at `path`.
    pub fn claims_in<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a Claim> {
        let key = folder_key(path);
        self.claims
            .iter()
            .filter(move |c| folder_key(&c.backlog) == key)
    }

    /// Lets go of the tasks from `path` its backlog now lists as finished, or
    /// has not listed on two reads in a row, a look or more apart. True when
    /// any went. A backlog
    /// that lists no task at all lets go of none: it may be one read halfway
    /// through a rewrite, and so may one that lists only the first tasks.
    pub fn settle(&mut self, path: &Path, backlog: &Backlog) -> bool {
        if backlog.tasks.is_empty() {
            return false;
        }
        let key = folder_key(path);
        let before = self.claims.len();
        let mut missing_now = Vec::new();
        let missing_before = std::mem::take(&mut self.missing);
        self.claims.retain(|c| {
            if folder_key(&c.backlog) != key {
                return true;
            }
            match backlog.tasks.iter().find(|t| t.id == c.id) {
                Some(task) => !task.is_finished(),
                None => {
                    let first = missing_before
                        .iter()
                        .find(|(k, id, _)| *k == key && *id == c.id)
                        .map_or(self.look, |&(_, _, look)| look);
                    // A sweep can come right after the read, so one more has
                    // to lie between.
                    let again = first + 1 < self.look;
                    if !again {
                        missing_now.push((key.clone(), c.id.clone(), first));
                    }
                    !again
                }
            }
        });
        self.missing = missing_before
            .into_iter()
            // What this file lacked of a claim that moved away from it is for
            // `finish` to know.
            .filter(|(k, id, _)| {
                *k != key
                    || self.claims.iter().any(|c| {
                        c.id == *id
                            && c.was.as_ref().is_some_and(|w| folder_key(w) == key)
                            && folder_key(&c.backlog) != key
                    })
            })
            .chain(missing_now)
            .collect();
        self.claims.len() != before
    }

    /// A sweep passed: a read from now on counts as another one than those
    /// before. Two listings in a row are no two reads.
    pub const fn next_look(&mut self) {
        self.look += 1;
    }

    /// The backlogs to read again now: the ones that lacked a task that is
    /// handed out two sweeps ago. Only then, so one that stays empty or away
    /// is not read on every sweep.
    pub fn in_doubt(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = Vec::new();
        for c in &self.claims {
            for file in std::iter::once(&c.backlog).chain(&c.was) {
                let key = folder_key(file);
                let due = |(k, id, look): &(Vec<String>, String, u64)| {
                    *k == key && *id == c.id && look + 2 == self.look
                };
                if self.missing.iter().any(due) && !paths.contains(file) {
                    paths.push(file.clone());
                }
            }
        }
        paths
    }

    /// Every file a task handed out is in, or its agent was told of.
    pub fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for f in self
            .claims
            .iter()
            .flat_map(|c| std::iter::once(&c.backlog).chain(&c.was))
        {
            if !files.contains(f) {
                files.push(f.clone());
            }
        }
        files
    }

    /// Takes over what the backlog at `path`, which claims moved away from,
    /// says is finished, or does not list on two reads as [`Queue::settle`]
    /// counts them. True when anything is.
    pub fn finish(&mut self, path: &Path, backlog: &Backlog) -> bool {
        if backlog.tasks.is_empty() {
            return false;
        }
        let key = folder_key(path);
        let mut changed = false;
        for c in &mut self.claims {
            let told = c.was.as_ref().is_some_and(|w| folder_key(w) == key);
            if !told || c.over {
                continue;
            }
            let seen = |(k, id, _): &(Vec<String>, String, u64)| *k == key && *id == c.id;
            let first = self.missing.iter().position(seen);
            let over = match backlog.tasks.iter().find(|t| t.id == c.id) {
                Some(task) => task.is_finished(),
                None => first.is_some_and(|i| self.missing[i].2 + 1 < self.look),
            };
            let listed = backlog.tasks.iter().any(|t| t.id == c.id);
            match first {
                Some(i) if over || listed => {
                    self.missing.swap_remove(i);
                }
                None if !listed => self.missing.push((key.clone(), c.id.clone(), self.look)),
                _ => {}
            }
            c.over = over;
            changed |= over;
        }
        changed
    }

    /// Takes the claims of `fleets`, each with the backlog its config names
    /// now, along when that is another file than the one they were handed out
    /// from and no fleet names the old one any more. `read` reads a backlog,
    /// `None` for one that is gone. A claim moves when the old file is gone or
    /// has the same line for the task as the new one; the same id in another
    /// project's file is another task. Else it stays with the old file. True
    /// when any claim changed.
    pub fn follow(
        &mut self,
        fleets: &[(String, PathBuf)],
        read: impl Fn(&Path) -> Option<Result<Backlog, String>>,
    ) -> bool {
        let named: Vec<Vec<String>> = fleets.iter().map(|(_, p)| folder_key(p)).collect();
        let mut olds: Vec<PathBuf> = Vec::new();
        for c in &self.claims {
            let left = c.fleet.is_some() && !named.contains(&folder_key(&c.backlog));
            if left && !olds.contains(&c.backlog) {
                olds.push(c.backlog.clone());
            }
        }
        let mut changed = false;
        for old in olds {
            let there = read(&old);
            let line = |b: &Option<Result<Backlog, String>>, id: &str| {
                let tasks = &b.as_ref()?.as_ref().ok()?.tasks;
                tasks.iter().find(|t| t.id == id).cloned()
            };
            let claims = std::mem::take(&mut self.claims);
            let taken = |all: &[Claim], path: &Path, id: &str| {
                let key = folder_key(path);
                all.iter()
                    .any(|c| c.id == id && folder_key(&c.backlog) == key)
            };
            let all = claims.clone();
            self.claims = claims
                .into_iter()
                .map(|mut c| {
                    let to = fleets.iter().find(|(name, _)| {
                        c.fleet
                            .as_ref()
                            .is_some_and(|f| f.eq_ignore_ascii_case(name))
                    });
                    let Some((_, to)) = to.filter(|_| c.backlog == old) else {
                        return c;
                    };
                    let same = || {
                        let before = line(&there, &c.id);
                        before.is_some() && before == line(&read(to), &c.id)
                    };
                    if (there.is_none() || same()) && !taken(&all, to, &c.id) {
                        // The one its agent was told of, however often it
                        // moves on.
                        if c.was.is_none() && there.is_some() {
                            c.was = Some(c.backlog.clone());
                        }
                        c.backlog.clone_from(to);
                        changed = true;
                    }
                    c
                })
                .collect();
        }
        changed
    }

    /// The task the session `session` wherever it runs still works on, or
    /// terminal `w` once the session it went to no longer runs, as after a
    /// clear or a restart there. `running` says whether a session still runs.
    pub fn held(&self, w: u64, session: &str, running: impl Fn(&str) -> bool) -> Option<&Claim> {
        self.claims
            .iter()
            .filter(|c| !c.over)
            .find(|c| c.session == session || (w != 0 && c.window == w && !running(&c.session)))
    }

    /// The first open task of the backlog at `path` that nobody has: not
    /// handed out and not taken by hand. None while [`MAX_CLAIMS`] are out.
    pub fn next<'a>(&self, path: &Path, backlog: &'a Backlog) -> Option<&'a Task> {
        if self.full() {
            return None;
        }
        self.first_open(path, backlog)
    }

    /// The same task, also while [`MAX_CLAIMS`] are out.
    pub fn first_open<'a>(&self, path: &Path, backlog: &'a Backlog) -> Option<&'a Task> {
        // Claims are kept by id, so only the first task of an id goes out.
        let mut seen = std::collections::HashSet::new();
        backlog
            .tasks
            .iter()
            .filter(|&t| seen.insert(t.id.as_str()))
            .filter(|t| t.is_open())
            .find(|t| !backlog.taken.contains(&t.id) && self.claim_on(path, &t.id).is_none())
    }

    /// The claim on the task `id` of the backlog at `path`: handed out from
    /// that file, or from another one with its agent told of this one, which has
    /// not finished it there.
    pub fn claim_on<'a>(&'a self, path: &'a Path, id: &str) -> Option<&'a Claim> {
        let key = folder_key(path);
        self.claims_in(path).find(|c| c.id == id).or_else(|| {
            self.claims.iter().find(|c| {
                c.id == id && !c.over && c.was.as_ref().is_some_and(|w| folder_key(w) == key)
            })
        })
    }

    /// Whether [`MAX_CLAIMS`] are out already, so no more go out.
    pub fn full(&self) -> bool {
        self.claims.len() >= MAX_CLAIMS
    }

    /// Hands a task out. False when [`MAX_CLAIMS`] are out already.
    pub fn claim(&mut self, claim: Claim) -> bool {
        if self.full() {
            return false;
        }
        self.claims.push(claim);
        true
    }

    /// The backlogs the task `id` is handed out from, each once.
    pub fn backlogs_with(&self, id: &str) -> Vec<&Path> {
        let mut keys = Vec::new();
        self.claims
            .iter()
            .filter(|c| c.id == id)
            .filter(|c| {
                let key = folder_key(&c.backlog);
                let new = !keys.contains(&key);
                if new {
                    keys.push(key);
                }
                new
            })
            .map(|c| c.backlog.as_path())
            .collect()
    }

    /// Takes back the task `id` handed out from the backlog at `path`. How
    /// many went.
    pub fn release(&mut self, path: &Path, id: &str) -> usize {
        let key = folder_key(path);
        let before = self.claims.len();
        self.claims
            .retain(|c| c.id != id || folder_key(&c.backlog) != key);
        before - self.claims.len()
    }

    /// Terminal `w` closed: its tasks stay with the sessions they went to,
    /// which may come back in another one. True when any did.
    pub fn window_closed(&mut self, w: u64) -> bool {
        let mut changed = false;
        for c in self.claims.iter_mut().filter(|c| c.window == w && w != 0) {
            c.window = 0;
            changed = true;
        }
        changed
    }

    /// The terminals that fail `alive` are gone, as [`Queue::window_closed`]
    /// says for one. True when a task's was.
    pub fn windows_gone(&mut self, alive: impl Fn(u64) -> bool) -> bool {
        let mut changed = false;
        for c in self.claims.iter_mut().filter(|c| c.window != 0) {
            if !alive(c.window) {
                c.window = 0;
                changed = true;
            }
        }
        changed
    }

    /// Reads [`Queue::file`]. A terminal that fails `alive` is gone, so its
    /// handle, which Windows may give a new window, holds nothing.
    ///
    /// A file whose text is no list of claims is put aside, so the next save neither loses it nor
    /// waits for it. One that cannot be opened stays, and nothing is saved over it.
    pub fn load(&mut self, alive: impl Fn(u64) -> bool) {
        let Some(file) = self.file.clone() else {
            return;
        };
        let read = crate::daemon::read_while_held(&file).and_then(|text| {
            serde_json::from_str::<Vec<Claim>>(&text)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        });
        match read {
            Ok(mut claims) => {
                claims.retain(|c| backlog::id_ok(&c.id));
                claims.truncate(MAX_CLAIMS);
                self.claims = claims;
                self.forget_windows_of_other_starts(daifuku_win::clock::boot_id());
                self.windows_gone(alive);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData && put_aside(&file) => {
                tracing::warn!(path = %file.display(), error = %e, "the tasks file does not read; it was put aside as .unreadable");
            }
            Err(e) => {
                tracing::warn!(path = %file.display(), error = %e, "the tasks file does not read; it stays as it is and the tasks are not saved until the daemon starts again");
                self.file = None;
            }
        }
    }

    /// Lets every claim made in another start of Windows, or in one not
    /// known, forget its terminal: handles mean nothing across a restart, and
    /// a new terminal that happens to get the same one must not count as
    /// holding the task. The claim stays with its session.
    fn forget_windows_of_other_starts(&mut self, boot_id: u64) {
        for c in &mut self.claims {
            if c.since.boot_id == 0 || c.since.boot_id != boot_id {
                c.window = 0;
            }
        }
    }

    /// [`Queue::save`] again when the last one failed.
    pub fn save_again(&self, sddl: &str) {
        if self.unsaved.get() {
            self.save(sddl);
        }
    }

    /// Writes [`Queue::file`], made with the access list `sddl` as the saved
    /// state is. A failure is logged once, until one works again.
    pub fn save(&self, sddl: &str) {
        let Some(file) = &self.file else { return };
        let written = serde_json::to_string_pretty(&self.claims)
            .map_err(std::io::Error::other)
            .and_then(|text| crate::daemon::replace_file(file, &text, sddl));
        let failed = written.is_err();
        if let Err(e) = written
            && !self.unsaved.get()
        {
            tracing::warn!(path = %file.display(), error = %e, "could not save the tasks, trying again");
        }
        self.unsaved.set(failed);
    }
}

/// Renames `file` to its first free name ending in `.unreadable` or `.unreadable.<n>`. True when it went.
pub(crate) fn put_aside(file: &Path) -> bool {
    let mut aside = file.with_extension("json.unreadable");
    let mut n = 1;
    while aside.exists() {
        n += 1;
        aside = file.with_extension(format!("json.unreadable.{n}"));
    }
    let went = std::fs::rename(file, &aside).is_ok();
    if went {
        crate::daemon::keep_day_only(&aside);
    }
    went
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r"C:\work\BACKLOG.md";

    #[test]
    fn a_backlog_that_cannot_be_read_says_why_without_an_error_number() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        for path in [here.to_path_buf(), here.join("no-such-backlog.md")] {
            let said = read(&path, false).unwrap_err();
            assert!(!said.is_empty() && !said.contains("os error"), "{said}");
        }
    }

    fn backlog(text: &str) -> Backlog {
        Backlog {
            tasks: backlog::parse(text),
            taken: Vec::new(),
        }
    }

    fn claim(id: &str, window: u64, session: &str) -> Claim {
        Claim {
            backlog: PathBuf::from(FILE),
            id: id.to_owned(),
            window,
            session: session.to_owned(),
            since: Stamp::default(),
            fleet: None,
            was: None,
            over: false,
        }
    }

    const TEXT: &str = "\
### A1. First | owner: | status: open
### A2. Second | owner: | status: open
### A3. Third | owner: | status: open
";

    #[test]
    fn the_next_task_is_the_first_open_one_nobody_has() {
        let mut q = Queue::default();
        let mut b = backlog(TEXT);
        assert_eq!(q.next(Path::new(FILE), &b).unwrap().id, "A1");
        assert!(q.claim(claim("A1", 7, "s1")));
        b.taken.push("A2".to_owned());
        assert_eq!(q.next(Path::new(FILE), &b).unwrap().id, "A3");
        // The same file, written another way, is the same backlog.
        assert_eq!(
            q.next(Path::new(r"c:\WORK\backlog.md"), &b).unwrap().id,
            "A3"
        );
        // Another backlog's claims are its own.
        assert_eq!(
            q.next(Path::new(r"C:\other\BACKLOG.md"), &b).unwrap().id,
            "A1"
        );
    }

    #[test]
    fn a_task_is_let_go_once_its_backlog_says_it_is_finished_or_drops_it() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        q.claim(claim("A2", 8, "s2"));
        q.claim(claim("A3", 9, "s3"));
        let now = "\
### A1. First | owner: crew-1 | status: running
### A2. Second | owner: crew-2 | status: done, merged
";
        // Done goes at once; a task the file no longer lists goes on the
        // second read that agrees, since one read may be a file cut short.
        assert!(q.settle(Path::new(FILE), &backlog(now)));
        let left: Vec<&str> = q.claims.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(left, ["A1", "A3"]);
        q.next_look();
        q.next_look();
        assert!(q.settle(Path::new(FILE), &backlog(now)));
        let left: Vec<&str> = q.claims.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(left, ["A1"]);
        assert!(!q.settle(Path::new(FILE), &backlog(now)));
    }

    #[test]
    fn an_empty_read_does_not_let_go_of_claims() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        q.claim(claim("A2", 8, "s2"));
        // Read between the truncate and the write of a rewrite, or after
        // only its first lines went out.
        for cut in ["", "# Backlog\n\nNotes", "### A1"] {
            assert!(!q.settle(Path::new(FILE), &backlog(cut)), "{cut:?}");
            assert_eq!(q.claims.len(), 2, "{cut:?}");
        }
        assert!(q.held(7, "other", |_| false).is_some());
        // Once the file lists tasks again, a dropped one is let go on the
        // second read that agrees.
        assert!(!q.settle(Path::new(FILE), &backlog(&TEXT.replace("A2", "B2"))));
        q.next_look();
        q.next_look();
        assert!(q.settle(Path::new(FILE), &backlog(&TEXT.replace("A2", "B2"))));
        let left: Vec<&str> = q.claims.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(left, ["A1"]);
    }

    #[test]
    fn a_read_cut_after_some_tasks_keeps_the_claims_of_the_rest() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        q.claim(claim("A2", 8, "s2"));
        let cut = &TEXT[..TEXT.find("### A2").expect("TEXT lists A2")];
        assert!(
            !q.settle(Path::new(FILE), &backlog(cut)),
            "one cut read lets go of nothing"
        );
        assert_eq!(q.claims.len(), 2);
        // The whole file again: A2 is back, and a later cut read starts over.
        assert!(!q.settle(Path::new(FILE), &backlog(TEXT)));
        assert!(!q.settle(Path::new(FILE), &backlog(cut)));
        assert_eq!(q.claims.len(), 2);
        // A read right after may catch the same rewrite.
        assert!(!q.settle(Path::new(FILE), &backlog(cut)));
        // The sweep can come right after it, so the one after that decides.
        q.next_look();
        assert!(q.in_doubt().is_empty());
        assert!(!q.settle(Path::new(FILE), &backlog(cut)));
        q.next_look();
        assert_eq!(q.in_doubt(), [PathBuf::from(FILE)]);
        // Missing on the next look too: now it really went.
        assert!(q.settle(Path::new(FILE), &backlog(cut)));
        let left: Vec<&str> = q.claims.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(left, ["A1"]);
    }

    #[test]
    fn a_claim_follows_its_fleet_s_backlog_and_never_another_task_of_its_id() {
        const NEW: &str = r"D:\new\BACKLOG.md";
        let mine = |id: &str| Claim {
            fleet: Some("crew".into()),
            ..claim(id, 7, "s1")
        };
        let fleets = [("Crew".to_owned(), PathBuf::from(NEW))];
        // What each file holds, and `None` for the old one once it is gone.
        let follow = |old: Option<&str>, new: &str, c: Claim| {
            let mut q = Queue::default();
            q.claim(c);
            q.follow(&fleets, |p| {
                if p == Path::new(NEW) {
                    Some(Ok(backlog(new)))
                } else {
                    old.map(|text| Ok(backlog(text)))
                }
            });
            q.claims
                .iter()
                .map(|c| c.backlog.clone())
                .collect::<Vec<_>>()
        };
        let (here, there) = ([PathBuf::from(FILE)], [PathBuf::from(NEW)]);
        assert_eq!(follow(None, TEXT, mine("A1")), there, "moved away");
        assert_eq!(follow(Some(TEXT), TEXT, mine("A1")), there, "copied");
        let other = TEXT.replace("First", "Something else");
        assert_eq!(follow(Some(TEXT), &other, mine("A1")), here, "another task");
        assert_eq!(follow(Some(TEXT), "", mine("A1")), here);
        // It waits for its own file to say that it is finished.
        let done = TEXT.replace("status: open", "status: done");
        assert_eq!(follow(Some(&done), TEXT, mine("A1")), here);
        // One that does not say whose it is stays, and so does one whose
        // file a fleet still names.
        assert_eq!(follow(None, TEXT, claim("A1", 7, "s1")), here);
        let mut q = Queue::default();
        q.claim(mine("A1"));
        let named = [
            ("crew".to_owned(), PathBuf::from(NEW)),
            ("docs".to_owned(), PathBuf::from(FILE)),
        ];
        assert!(!q.follow(&named, |_| None));
        // Already out from the new file: it is not out twice there.
        let mut q = Queue::default();
        q.claim(mine("A1"));
        q.claim(Claim {
            backlog: PathBuf::from(NEW),
            ..claim("A1", 8, "s2")
        });
        q.follow(&fleets, |_| None);
        assert_eq!(q.claims_in(Path::new(NEW)).count(), 1);
    }

    #[test]
    fn a_claim_back_on_the_file_it_was_told_of_is_not_let_go_on_one_cut_read() {
        const NEW: &str = r"D:\new\BACKLOG.md";
        let cut = &TEXT[..TEXT.find("### A2").expect("TEXT lists A2")];
        // A stop and a listing may read the same rewrite; only the sweep also runs `finish`.
        for (reads_of_the_cut, sweep) in [(1, false), (2, false), (2, true)] {
            let mut q = Queue::default();
            q.claim(Claim {
                fleet: Some("crew".into()),
                ..claim("A2", 7, "s1")
            });
            // The fleet names a copy, then its own file again.
            let there = [("crew".to_owned(), PathBuf::from(NEW))];
            assert!(q.follow(&there, |_| Some(Ok(backlog(TEXT)))));
            let back = [("crew".to_owned(), PathBuf::from(FILE))];
            assert!(q.follow(&back, |_| Some(Ok(backlog(TEXT)))));
            q.next_look();
            for _ in 0..reads_of_the_cut {
                assert!(!q.settle(Path::new(FILE), &backlog(cut)));
            }
            // The next read lists it again, and much later one other rewrite is caught cut.
            q.next_look();
            assert!(!q.settle(Path::new(FILE), &backlog(TEXT)));
            if sweep {
                assert!(!q.finish(Path::new(FILE), &backlog(TEXT)));
            }
            q.next_look();
            q.next_look();
            assert!(
                !q.settle(Path::new(FILE), &backlog(cut)),
                "one cut read lets go of nothing, after {reads_of_the_cut}, sweep {sweep}"
            );
            assert!(q.held(7, "s1", |_| true).is_some());
        }
    }

    #[test]
    fn a_task_that_moved_on_does_not_go_out_again_from_the_file_its_agent_was_told_of() {
        const NEW: &str = r"D:\new\BACKLOG.md";
        let mut q = Queue::default();
        q.claim(Claim {
            fleet: Some("crew".into()),
            ..claim("A1", 7, "s1")
        });
        let moved = [("crew".to_owned(), PathBuf::from(NEW))];
        assert!(q.follow(&moved, |_| Some(Ok(backlog(TEXT)))), "copied");
        // A later config lets another fleet work through the old file.
        let shared = [
            ("crew".to_owned(), PathBuf::from(NEW)),
            ("docs".to_owned(), PathBuf::from(FILE)),
        ];
        assert!(!q.follow(&shared, |_| Some(Ok(backlog(TEXT)))));
        for file in [NEW, FILE, r"c:\WORK\backlog.md"] {
            assert_eq!(
                q.next(Path::new(file), &backlog(TEXT)).unwrap().id,
                "A2",
                "{file}"
            );
            // `daifuku task` shows who has it there.
            assert_eq!(q.claim_on(Path::new(file), "A1").unwrap().window, 7);
        }
        // Finished there, then set back to open.
        let done = TEXT.replacen("status: open", "status: done", 1);
        assert!(q.finish(Path::new(FILE), &backlog(&done)));
        assert!(q.claim_on(Path::new(FILE), "A1").is_none());
        assert_eq!(q.next(Path::new(FILE), &backlog(TEXT)).unwrap().id, "A1");
        assert_eq!(q.next(Path::new(NEW), &backlog(TEXT)).unwrap().id, "A2");
    }

    #[test]
    fn a_backlog_in_doubt_is_read_again_once() {
        let mut q = Queue::default();
        q.claim(claim("A9", 7, "s1"));
        assert!(!q.settle(Path::new(FILE), &backlog(TEXT)));
        let due: Vec<usize> = (0..4)
            .map(|_| {
                q.next_look();
                q.in_doubt().len()
            })
            .collect();
        assert_eq!(due, [0, 1, 0, 0], "also when it could not be read then");
    }

    #[test]
    fn what_an_agent_marks_in_the_file_it_was_told_of_counts() {
        const NEW: &str = r"D:\new\BACKLOG.md";
        let mut q = Queue::default();
        q.claim(Claim {
            fleet: Some("crew".into()),
            ..claim("A1", 7, "s1")
        });
        let fleets = [("crew".to_owned(), PathBuf::from(NEW))];
        assert!(q.follow(&fleets, |_| Some(Ok(backlog(TEXT)))), "copied");
        assert_eq!(q.files(), [PathBuf::from(NEW), PathBuf::from(FILE)]);
        assert!(!q.finish(Path::new(FILE), &backlog(TEXT)), "still open");
        assert!(q.held(7, "s1", |_| true).is_some());
        let done = TEXT.replacen("status: open", "status: done", 1);
        assert!(q.finish(Path::new(FILE), &backlog(&done)));
        // Its agent is free, and nobody else is given it from the copy.
        assert!(q.held(7, "s1", |_| true).is_none());
        let next = backlog(TEXT);
        assert_eq!(q.next(Path::new(NEW), &next).unwrap().id, "A2");
        assert!(!q.finish(Path::new(FILE), &backlog(&done)), "said once");

        // Taken out there instead, and after a second move.
        let mut q = Queue::default();
        q.claim(Claim {
            fleet: Some("crew".into()),
            ..claim("A1", 7, "s1")
        });
        q.follow(&fleets, |_| Some(Ok(backlog(TEXT))));
        let third = [("crew".to_owned(), PathBuf::from(r"D:\third\BACKLOG.md"))];
        q.follow(&third, |_| Some(Ok(backlog(TEXT))));
        assert_eq!(q.claims[0].was.as_deref(), Some(Path::new(FILE)));
        let out = TEXT.replace("A1", "Z9");
        assert!(!q.finish(Path::new(FILE), &backlog(&out)), "one read");
        q.next_look();
        assert!(!q.finish(Path::new(FILE), &backlog(&out)), "right after");
        q.next_look();
        assert_eq!(q.in_doubt(), [PathBuf::from(FILE)]);
        assert!(!q.finish(Path::new(FILE), &backlog("")), "cut short");
        assert!(q.finish(Path::new(FILE), &backlog(&out)));
        assert!(q.held(7, "s1", |_| true).is_none());
        // Back in between: it starts over.
        let mut q = Queue::default();
        q.claim(Claim {
            was: Some(PathBuf::from(FILE)),
            backlog: PathBuf::from(NEW),
            ..claim("A1", 7, "s1")
        });
        assert!(!q.finish(Path::new(FILE), &backlog(&out)));
        assert!(!q.finish(Path::new(FILE), &backlog(TEXT)));
        q.next_look();
        q.next_look();
        assert!(!q.finish(Path::new(FILE), &backlog(&out)));
    }

    #[test]
    fn a_claim_from_another_start_of_windows_forgets_its_terminal() {
        let mut q = Queue::default();
        let mut now = claim("A1", 7, "s1");
        now.since = Stamp {
            boot_id: 42,
            ticks: 1,
        };
        let mut before = claim("A2", 8, "s2");
        before.since = Stamp {
            boot_id: 41,
            ticks: 1,
        };
        let unknown = claim("A3", 9, "s3");
        q.claim(now);
        q.claim(before);
        q.claim(unknown);
        q.forget_windows_of_other_starts(42);
        let windows: Vec<u64> = q.claims.iter().map(|c| c.window).collect();
        assert_eq!(windows, [7, 0, 0]);
        // A new terminal that got handle 8 holds nothing; the session still does.
        assert!(q.held(8, "other", |_| false).is_none());
        assert!(q.held(0, "s2", |_| true).is_some());
    }

    #[test]
    fn a_terminal_or_its_session_holds_its_task() {
        let mut q = Queue::default();
        let ended = |_: &str| false;
        q.claim(claim("A1", 7, "s1"));
        assert!(q.held(7, "other", ended).is_some());
        assert!(q.held(8, "s1", ended).is_some());
        assert!(q.held(8, "s2", ended).is_none());
        // A closed terminal's task stays with its session alone.
        assert!(q.window_closed(7));
        assert!(q.held(7, "other", ended).is_none());
        assert!(q.held(0, "other", ended).is_none());
        assert!(q.held(9, "s1", ended).is_some());
    }

    #[test]
    fn a_second_session_in_a_held_terminal_is_not_held() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        let both_run = |s: &str| s == "s1" || s == "s2";
        assert!(q.held(7, "s2", both_run).is_none());
        assert!(q.held(7, "s1", both_run).is_some());
    }

    #[test]
    fn a_new_session_in_a_held_terminal_holds_its_task() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        // After a clear or a restart only the new session runs there.
        let new_only = |s: &str| s == "s2";
        assert_eq!(q.held(7, "s2", new_only).unwrap().id, "A1");
        assert!(q.held(8, "s2", new_only).is_none());
    }

    #[test]
    fn a_restored_claim_for_a_window_that_is_gone_loses_its_window() {
        let dir = std::env::temp_dir().join(format!("daifuku-claims-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tasks.json");
        // Saved in this start of Windows: the daemon restarted, Windows did not.
        let this_start = Stamp {
            boot_id: daifuku_win::clock::boot_id(),
            ticks: 1,
        };
        let saved: Vec<Claim> = [claim("A1", 7, "s1"), claim("A2", 8, "s2")]
            .into_iter()
            .map(|c| Claim {
                since: this_start,
                ..c
            })
            .collect();
        std::fs::write(&file, serde_json::to_string(&saved).unwrap()).unwrap();
        let mut q = Queue {
            file: Some(file),
            ..Queue::default()
        };
        q.load(|w| w == 7);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            q.held(7, "other", |_| false).map(|c| c.id.as_str()),
            Some("A1")
        );
        assert!(
            q.held(8, "other", |_| false).is_none(),
            "a new window got the handle"
        );
        assert_eq!(
            q.held(9, "s2", |_| false).map(|c| c.id.as_str()),
            Some("A2")
        );
        assert_eq!(q.claims[1].window, 0);
    }

    #[test]
    fn a_tasks_file_that_does_not_read_is_kept_aside_and_the_next_claims_are_saved() {
        let dir = std::env::temp_dir().join(format!("daifuku-claims-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tasks.json");
        // As a version this one cannot read might have written it; then empty, cut and not text.
        let newer = br#"{"claims": [{"backlog": "C:\\work\\BACKLOG.md", "id": "A1"}]}"#;
        let all = [&newer[..], b"", br#"[{"backlog": "C:"#, b"\xff\xfe["];
        for kept in all {
            std::fs::write(&file, kept).unwrap();
            let start = || {
                let mut q = Queue {
                    file: Some(file.clone()),
                    ..Queue::default()
                };
                q.load(|_| false);
                q
            };
            let mut q = start();
            assert!(q.claim(claim("A2", 7, "s2")));
            q.save(&daifuku_win::setup::private_file_sddl(None, false));
            // The daemon starts again: A2 is still out.
            assert_eq!(start().claims_in(Path::new(FILE)).count(), 1);
        }
        for (kept, end) in all.iter().zip(["", ".2", ".3", ".4"]) {
            let aside = std::fs::read(dir.join(format!("tasks.json.unreadable{end}"))).unwrap();
            assert_eq!(aside, *kept, "the claims it holds are not lost");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_terminal_found_gone_keeps_its_task_with_the_session_alone() {
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        q.claim(claim("A2", 8, "s2"));
        assert!(q.windows_gone(|w| w == 7));
        assert!(!q.windows_gone(|w| w == 7));
        assert!(q.held(7, "other", |_| false).is_some());
        assert!(q.held(8, "other", |_| false).is_none());
        assert!(q.held(9, "s2", |_| false).is_some());
    }

    #[test]
    fn a_released_task_goes_out_again_while_it_is_open() {
        let mut q = Queue::default();
        let b = backlog(TEXT);
        q.claim(claim("A1", 7, "s1"));
        assert_eq!(q.release(Path::new(FILE), "A1"), 1);
        assert_eq!(q.release(Path::new(FILE), "A1"), 0);
        assert_eq!(q.next(Path::new(FILE), &b).unwrap().id, "A1");
    }

    #[test]
    fn release_takes_back_one_backlogs_task_only() {
        const OTHER: &str = r"C:\other\BACKLOG.md";
        let mut q = Queue::default();
        q.claim(claim("A1", 7, "s1"));
        q.claim(Claim {
            backlog: PathBuf::from(OTHER),
            ..claim("A1", 8, "s2")
        });
        assert_eq!(q.backlogs_with("A1").len(), 2);
        assert_eq!(q.release(Path::new(r"c:\WORK\backlog.md"), "A1"), 1);
        assert_eq!(q.claims_in(Path::new(FILE)).count(), 0);
        assert_eq!(q.claims_in(Path::new(OTHER)).count(), 1);
        assert_eq!(q.backlogs_with("A1"), [Path::new(OTHER)]);
        assert_eq!(q.release(Path::new(FILE), "A1"), 0);
    }

    #[test]
    fn only_the_first_task_of_a_repeated_id_goes_out() {
        let q = Queue::default();
        let b = backlog(
            "\
### A1. First | owner: crew-1 | status: done
### A1. Again | owner: | status: open
### A2. Second | owner: | status: open
",
        );
        assert_eq!(q.next(Path::new(FILE), &b).unwrap().id, "A2");
    }

    #[test]
    fn no_more_than_the_cap_go_out() {
        let mut q = Queue::default();
        for i in 0..MAX_CLAIMS {
            assert!(q.claim(claim(&format!("T{i}"), 1, "s")));
        }
        assert!(!q.claim(claim("X", 1, "s")));
    }

    #[test]
    fn with_the_cap_out_no_task_is_next() {
        let mut q = Queue::default();
        for i in 0..MAX_CLAIMS {
            assert!(q.claim(Claim {
                backlog: PathBuf::from(r"C:\other\BACKLOG.md"),
                ..claim(&format!("T{i}"), 1, "s")
            }));
        }
        assert!(q.next(Path::new(FILE), &backlog(TEXT)).is_none());
        assert!(q.release(Path::new(r"C:\other\BACKLOG.md"), "T0") == 1);
        assert!(q.next(Path::new(FILE), &backlog(TEXT)).is_some());
    }

    #[test]
    fn a_backlog_and_its_claims_folder_are_read() {
        let dir = std::env::temp_dir().join(format!("daifuku-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("claims").join("A2")).unwrap();
        let file = dir.join("BACKLOG.md");
        std::fs::write(&file, TEXT).unwrap();
        let b = read(&file, false).unwrap();
        assert_eq!(b.tasks.len(), 3);
        assert_eq!(b.taken, ["A2"]);
        std::fs::write(&file, vec![b'x'; usize::try_from(MAX_BACKLOG).unwrap() + 1]).unwrap();
        assert!(read(&file, false).unwrap_err().contains("4 MiB"));
        assert!(read(&dir.join("missing.md"), false).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
