//! What the daemon knows of each account's limits: the latest numbers a
//! status line reported for it, and which terminal runs on which account.
//!
//! An account is its Claude Code folder, as the status line found it. Its
//! name comes from the config each time it is asked for, so renaming an
//! account or adding one for a folder already reported needs no new report.

use std::path::{Path, PathBuf};

use daifuku_core::config::{Config, LimitWindow, LocalTime, folder_key};
use daifuku_core::protocol::{AccountUsage, FleetEvent, UsageReport, WindowUsage};
use daifuku_core::saved::Stamp;
use daifuku_core::usage::{Change, FIVE_HOURS, Limits, SEVEN_DAYS, Seen, Window};
use serde::{Deserialize, Serialize};

/// The most accounts kept: more than anyone signs in with, few enough that
/// a stream of made-up folders cannot grow the daemon.
const MAX_ACCOUNTS: usize = 16;

/// The most terminals whose account is kept, the most recent ones.
const MAX_WINDOWS: usize = 256;

/// The longest folder taken, in characters.
const MAX_FOLDER: usize = 1024;

/// One account's latest numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Its Claude Code folder, as the status line wrote it.
    folder: String,
    /// When they were reported, by the start of Windows and its interrupt
    /// time; none from a version that kept the clock time.
    #[serde(default)]
    since: Stamp,
    limits: Limits,
}

/// The latest numbers of every account, and the account of every terminal
/// a status line reported from.
#[derive(Debug, Default)]
pub struct Book {
    /// Oldest report first.
    entries: Vec<Entry>,
    /// Terminal windows and their account's folder, least recent first.
    windows: Vec<(u64, String)>,
    /// The last report of each terminal, as [`Book::windows`]: a status line
    /// drawn again says the same as before.
    said: Vec<(u64, Limits)>,
    /// What [`Book::watch`] last saw of each account's windows.
    seen: Vec<(Vec<String>, LimitWindow, Seen)>,
    /// Where the numbers are kept across a restart, `None` when they are
    /// not, as for the daemon's other state.
    pub file: Option<PathBuf>,
}

impl Book {
    /// Takes in one report, `window` being the terminal it came from as the
    /// daemon checked it, and `at` now. True when an account's numbers
    /// changed, and so perhaps its warning.
    pub fn note(&mut self, report: &UsageReport, window: Option<u64>, at: Stamp) -> bool {
        let folder = report.folder.trim();
        if folder.is_empty() || folder.chars().count() > MAX_FOLDER {
            return false;
        }
        if let Some(w) = window {
            self.windows.retain(|(x, _)| *x != w);
            if self.windows.len() >= MAX_WINDOWS {
                self.windows.remove(0);
            }
            self.windows.push((w, folder.to_owned()));
        }
        if report.usage.is_empty() {
            return false;
        }
        let before = window.and_then(|w| {
            let i = self.said.iter().position(|(x, _)| *x == w)?;
            Some(self.said.remove(i).1)
        });
        if let Some(w) = window {
            if self.said.len() >= MAX_WINDOWS {
                self.said.remove(0);
            }
            self.said.push((w, report.usage));
        }
        let key = folder_key(Path::new(folder));
        let old = self
            .entries
            .iter()
            .position(|e| folder_key(Path::new(&e.folder)) == key)
            .map(|i| self.entries.remove(i));
        if old.is_none() && self.entries.len() >= MAX_ACCOUNTS {
            self.entries.remove(0);
        }
        // A window the report left out keeps its last number until it
        // resets: Claude Code reports each one only once it knows it.
        let limits = Limits {
            five_hour: newer(
                report.usage.five_hour,
                old.as_ref().and_then(|e| e.limits.five_hour),
                before.map(|b| b.five_hour),
                FIVE_HOURS,
            ),
            seven_day: newer(
                report.usage.seven_day,
                old.as_ref().and_then(|e| e.limits.seven_day),
                before.map(|b| b.seven_day),
                SEVEN_DAYS,
            ),
        };
        let changed = old.as_ref().is_none_or(|e| e.limits != limits);
        self.entries.push(Entry {
            folder: folder.to_owned(),
            since: at,
            limits,
        });
        changed
    }

    /// The folder of the account terminal `w` last reported from.
    pub fn folder_of(&self, w: u64) -> Option<&str> {
        self.windows
            .iter()
            .find(|(x, _)| *x == w)
            .map(|(_, f)| f.as_str())
    }

    /// Every terminal and its account's folder, for the daemon's save.
    pub fn terminals(&self) -> &[(u64, String)] {
        &self.windows
    }

    /// Takes back the terminals' accounts a save kept, only of the terminals
    /// that pass `alive`.
    pub fn take_back_terminals(&mut self, kept: Vec<(u64, String)>, alive: impl Fn(u64) -> bool) {
        self.windows.clear();
        for (w, folder) in kept {
            let folder = folder.trim();
            if alive(w) && !folder.is_empty() && folder.chars().count() <= MAX_FOLDER {
                self.windows.retain(|(x, _)| *x != w);
                self.windows.push((w, folder.to_owned()));
            }
        }
        let over = self.windows.len().saturating_sub(MAX_WINDOWS);
        self.windows.drain(..over);
    }

    /// Whether the account in `folder` has reached the `warn` the config
    /// gives it.
    pub fn warning(&self, config: &Config, folder: &Path, now: u64) -> bool {
        let Some(warn) = config.account_in(folder).and_then(|(_, a)| a.warn) else {
            return false;
        };
        let key = folder_key(folder);
        self.entries
            .iter()
            .find(|e| folder_key(Path::new(&e.folder)) == key)
            .is_some_and(|e| e.limits.reaches(warn, now))
    }

    /// The latest numbers of the account in `folder`.
    pub fn limits(&self, folder: &Path) -> Option<Limits> {
        let key = folder_key(folder);
        self.entries
            .iter()
            .find(|e| folder_key(Path::new(&e.folder)) == key)
            .map(|e| e.limits)
    }

    /// Every account, most recently reported first, for `daifuku status`:
    /// `now` the wall clock its windows reset by, `at` the daemon's now.
    pub fn status(&self, config: &Config, now: u64, at: Stamp) -> Vec<AccountUsage> {
        self.entries
            .iter()
            .rev()
            .map(|e| {
                let folder = Path::new(&e.folder);
                let account = config.account_in(folder);
                AccountUsage {
                    account: account.map(|(n, _)| n.to_owned()),
                    folder: e.folder.clone(),
                    age_seconds: e.since.seconds_before(at),
                    five_hour: e.limits.five_hour.map(|w| window(w, FIVE_HOURS, now)),
                    seven_day: e.limits.seven_day.map(|w| window(w, SEVEN_DAYS, now)),
                    warn: account.and_then(|(_, a)| a.warn),
                    warning: self.warning(config, folder, now),
                    unreported: account
                        .map(|(_, a)| e.limits.unreported(&a.stop_at))
                        .unwrap_or_default()
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                }
            })
            .collect()
    }

    /// What changed in each account's windows since the last look: one
    /// reached its stop, started over or may take more. Nothing on the
    /// first look at a window, as after a restart.
    pub fn watch(&mut self, config: &Config, time: LocalTime) -> Vec<FleetEvent> {
        let mut seen = Vec::new();
        let mut events = Vec::new();
        for e in &self.entries {
            let folder = Path::new(&e.folder);
            let key = folder_key(folder);
            let account = config.account_in(folder);
            let rules = account.map_or(&[][..], |(_, a)| a.stop_at.as_slice());
            for (kind, w) in [
                (LimitWindow::FiveHour, e.limits.five_hour),
                (LimitWindow::SevenDay, e.limits.seven_day),
            ] {
                let Some(w) = w else { continue };
                let before = self
                    .seen
                    .iter()
                    .find(|(k, x, _)| *k == key && *x == kind)
                    .map(|(_, _, s)| *s);
                let (now, change) = w.watch(kind, rules, time, before);
                seen.push((key.clone(), kind, now));
                let account = account.map(|(n, _)| n.to_owned());
                let folder = e.folder.clone();
                events.extend(change.map(|c| match c {
                    Change::Limit { used, share } => FleetEvent::Limit {
                        account,
                        folder,
                        limit: kind,
                        used,
                        share,
                    },
                    Change::Reset { used } => FleetEvent::Reset {
                        account,
                        folder,
                        limit: kind,
                        used,
                    },
                    Change::TopUp {
                        used,
                        share,
                        resets_in_seconds,
                    } => FleetEvent::TopUp {
                        account,
                        folder,
                        limit: kind,
                        used,
                        share,
                        resets_in_seconds,
                    },
                }));
            }
        }
        self.seen = seen;
        events
    }

    /// Reads [`Book::file`]. An account whose windows have all reset since
    /// has nothing left worth showing and is dropped.
    ///
    /// A file whose text is no list of accounts is put aside, as the tasks file is. One that
    /// cannot be opened stays, and nothing is saved over it.
    pub fn load(&mut self, now: u64) {
        let Some(file) = self.file.clone() else {
            return;
        };
        let read = crate::daemon::read_while_held(&file).and_then(|text| {
            serde_json::from_str::<Vec<Entry>>(&text)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        });
        match read {
            Ok(mut entries) => {
                entries.retain(|e| {
                    [e.limits.five_hour, e.limits.seven_day]
                        .into_iter()
                        .flatten()
                        .any(|w| !w.has_reset(now))
                });
                entries.truncate(MAX_ACCOUNTS);
                self.entries = entries;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::InvalidData
                    && crate::queue::put_aside(&file) =>
            {
                tracing::warn!(path = %file.display(), error = %e, "the usage file does not read; it was put aside as .unreadable");
            }
            Err(e) => {
                tracing::warn!(path = %file.display(), error = %e, "the usage file does not read; it stays as it is and the usage is not saved until the daemon starts again");
                self.file = None;
            }
        }
    }

    /// Writes [`Book::file`], made with the access list `sddl` as the saved
    /// state is.
    pub fn save(&self, sddl: &str) {
        let Some(file) = &self.file else { return };
        let written = serde_json::to_string_pretty(&self.entries)
            .map_err(std::io::Error::other)
            .and_then(|text| crate::daemon::replace_file(file, &text, sddl));
        if let Err(e) = written {
            tracing::warn!(path = %file.display(), error = %e, "could not save the usage");
        }
    }
}

/// How far apart two reports may put the reset of one window, in seconds.
const SAME: u64 = 60;

/// What a report says of a window `length` seconds long, else what was
/// known: a terminal that still shows the window before the one known keeps
/// the newer numbers. Within one window use only rises, but for a limit that
/// was raised, so a lower number is taken only from a terminal whose own
/// number changed: `before` is what it said last. One that says the same
/// again may be idle and changes nothing, be it lower or higher; so may one
/// whose first number is lower.
fn newer(
    reported: Option<Window>,
    known: Option<Window>,
    before: Option<Option<Window>>,
    length: u64,
) -> Option<Window> {
    match (reported, known) {
        (Some(r), Some(k)) if k.resets_at > r.resets_at.saturating_add(length / 2) => Some(k),
        (Some(r), Some(k)) if k.resets_at.abs_diff(r.resets_at) < SAME => {
            let same = |b: Window| b.used == r.used && b.resets_at.abs_diff(r.resets_at) < SAME;
            Some(match before.flatten() {
                Some(b) if same(b) => k,
                None if k.used > r.used => k,
                _ => r,
            })
        }
        (r, k) => r.or(k),
    }
}

fn window(w: Window, length: u64, now: u64) -> WindowUsage {
    WindowUsage {
        used: w.used,
        resets_at: w.resets_at,
        resets_in_seconds: (!w.has_reset(now)).then(|| w.resets_at - now),
        pace: w.pace(length, now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    /// `seconds` on in a start of Windows.
    fn stamp(seconds: u64) -> Stamp {
        Stamp {
            boot_id: 290,
            ticks: seconds * daifuku_core::saved::TICKS_PER_SECOND,
        }
    }

    fn report(folder: &str, five: Option<u8>, week: Option<u8>) -> UsageReport {
        UsageReport {
            usage: Limits {
                five_hour: five.map(|used| Window {
                    used,
                    resets_at: NOW + 3600,
                }),
                seven_day: week.map(|used| Window {
                    used,
                    resets_at: NOW + 86_400,
                }),
            },
            folder: folder.to_owned(),
            window: None,
        }
    }

    fn config() -> Config {
        Config::from_json(
            r#"{"accounts":{"work":{"claude":"C:\\Users\\me\\.claude-work","warn":77}}}"#,
        )
        .unwrap()
    }

    #[test]
    fn the_latest_report_of_an_account_wins_in_any_case_of_its_folder() {
        let mut b = Book::default();
        assert!(b.note(
            &report(r"C:\Users\me\.claude-work", Some(40), Some(20)),
            Some(7),
            stamp(NOW)
        ));
        assert!(!b.note(
            &report(r"c:\users\me\.claude-work\", Some(40), Some(20)),
            None,
            stamp(NOW + 5)
        ));
        assert!(b.note(
            &report(r"C:\Users\me\.claude-work", Some(80), None),
            None,
            stamp(NOW + 9)
        ));
        let s = b.status(&config(), NOW + 10, stamp(NOW + 10));
        assert_eq!(s.len(), 1);
        let work = &s[0];
        assert_eq!(work.account.as_deref(), Some("work"));
        assert_eq!(work.age_seconds, Some(1));
        assert_eq!(work.five_hour.unwrap().used, 80);
        // The weekly number the last report left out stays.
        assert_eq!(work.seven_day.unwrap().used, 20);
        assert!(work.warning);
        assert_eq!(b.folder_of(7), Some(r"C:\Users\me\.claude-work"));
    }

    #[test]
    fn an_old_number_shown_again_lifts_no_stop_and_repeats_no_event() {
        let config = Config::from_json(
            r#"{"accounts":{"work":{"claude":"C:\\Users\\me\\.claude-work",
                "stop_at":[{"share":75}]}}}"#,
        )
        .unwrap();
        let folder = r"C:\Users\me\.claude-work";
        let time = LocalTime {
            now: NOW + 20,
            weekday: 0,
            minute: 600,
        };
        let mut b = Book::default();
        let mut events = Vec::new();
        let mut used = Vec::new();
        // Terminal 7 works, 8 is idle and shows its old number.
        for (n, w) in [(60, 7), (80, 7), (30, 8), (81, 7), (30, 8), (82, 7)] {
            b.note(&report(folder, Some(n), None), Some(w), stamp(NOW));
            events.extend(b.watch(&config, time));
            used.push(b.limits(Path::new(folder)).unwrap().five_hour.unwrap().used);
        }
        assert_eq!(used, [60, 80, 80, 81, 81, 82]);
        assert_eq!(events.len(), 1, "the stop is told once: {events:?}");
        // A limit raised in the middle of the window: the terminal at work
        // says less than it did, and that counts.
        b.note(&report(folder, Some(41), None), Some(7), stamp(NOW));
        assert_eq!(
            b.limits(Path::new(folder)).unwrap().five_hour.unwrap().used,
            41
        );
        // Idle ones repeat what they showed before that.
        for (n, w) in [(30, 8), (42, 7), (30, 8), (42, 7)] {
            b.note(&report(folder, Some(n), None), Some(w), stamp(NOW));
        }
        b.note(&report(folder, Some(90), None), Some(9), stamp(NOW));
        b.note(&report(folder, Some(43), None), Some(7), stamp(NOW));
        b.note(&report(folder, Some(90), None), Some(9), stamp(NOW));
        assert_eq!(
            b.limits(Path::new(folder)).unwrap().five_hour.unwrap().used,
            43,
            "an old high number does not come back"
        );
        // Neither does a first number that is lower, from a terminal or from
        // none: who sent it may have been idle for long.
        for w in [Some(10), None, None] {
            b.note(&report(folder, Some(5), None), w, stamp(NOW));
            assert_eq!(
                b.limits(Path::new(folder)).unwrap().five_hour.unwrap().used,
                43,
                "{w:?}"
            );
        }
        // The next window starts low again.
        let mut next = report(folder, Some(3), None);
        next.usage.five_hour.as_mut().unwrap().resets_at += FIVE_HOURS;
        assert!(b.note(&next, None, stamp(NOW)));
        assert_eq!(
            b.limits(Path::new(folder)).unwrap().five_hour.unwrap().used,
            3
        );
    }

    #[test]
    fn a_report_from_before_the_reset_keeps_the_newer_window() {
        let mut b = Book::default();
        let folder = r"C:\Users\me\.claude-work";
        b.note(&report(folder, Some(5), Some(30)), None, stamp(NOW));
        let mut late = report(folder, Some(90), Some(29));
        late.usage.five_hour.as_mut().unwrap().resets_at -= FIVE_HOURS;
        late.usage.seven_day.as_mut().unwrap().resets_at -= 60;
        assert!(b.note(&late, None, stamp(NOW + 5)));
        let s = b.status(&config(), NOW + 5, stamp(NOW + 5));
        assert_eq!(s[0].five_hour.unwrap().used, 5);
        // The same week a little later is still the latest report.
        assert_eq!(s[0].seven_day.unwrap().used, 29);
    }

    #[test]
    fn an_account_without_warn_or_name_never_warns() {
        let mut b = Book::default();
        b.note(
            &report(r"C:\Users\me\.claude", Some(99), Some(99)),
            None,
            stamp(NOW),
        );
        let s = b.status(&config(), NOW, stamp(NOW));
        assert_eq!(
            (s[0].account.as_deref(), s[0].warn, s[0].warning),
            (None, None, false)
        );
    }

    #[test]
    fn a_warning_ends_when_its_window_resets() {
        let mut b = Book::default();
        b.note(
            &report(r"C:\Users\me\.claude-work", Some(90), Some(10)),
            None,
            stamp(NOW),
        );
        let folder = Path::new(r"C:\Users\me\.claude-work");
        assert!(b.warning(&config(), folder, NOW + 3599));
        assert!(!b.warning(&config(), folder, NOW + 3600));
        let five = b.status(&config(), NOW + 3600, stamp(NOW + 3600))[0]
            .five_hour
            .unwrap();
        assert_eq!((five.resets_in_seconds, five.pace), (None, None));
    }

    #[test]
    fn a_report_with_no_numbers_still_says_which_account_a_terminal_runs_on() {
        let mut b = Book::default();
        let mut r = report(r"C:\x", None, None);
        r.window = Some(3);
        assert!(!b.note(&r, Some(3), stamp(NOW)));
        assert_eq!(b.folder_of(3), Some(r"C:\x"));
        assert!(b.status(&config(), NOW, stamp(NOW)).is_empty());
    }

    #[test]
    fn made_up_folders_cannot_grow_the_book_without_end() {
        let mut b = Book::default();
        for i in 0..100 {
            b.note(
                &report(&format!(r"C:\f{i}"), Some(1), None),
                Some(i),
                stamp(NOW),
            );
        }
        assert_eq!(b.status(&config(), NOW, stamp(NOW)).len(), MAX_ACCOUNTS);
        assert!(b.folder_of(99).is_some());
        assert!(!b.note(&report("  ", Some(1), None), None, stamp(NOW)));
    }

    #[test]
    fn each_account_s_windows_are_watched_by_its_own_rules() {
        let config = Config::from_json(
            r#"{"accounts":{"work":{"claude":"C:\\Users\\me\\.claude-work",
                "stop_at":[{"share":75}]}}}"#,
        )
        .unwrap();
        let at = |now| LocalTime {
            now,
            weekday: 0,
            minute: 600,
        };
        let mut b = Book::default();
        b.note(
            &report(r"C:\Users\me\.claude-work", Some(70), Some(20)),
            None,
            stamp(NOW),
        );
        b.note(
            &report(r"C:\Users\me\.claude", Some(90), None),
            None,
            stamp(NOW),
        );
        assert!(
            b.watch(&config, at(NOW)).is_empty(),
            "nothing on first sight"
        );
        b.note(
            &report(r"c:\users\me\.claude-work", Some(80), Some(21)),
            None,
            stamp(NOW + 1),
        );
        assert_eq!(
            b.watch(&config, at(NOW + 1)),
            [FleetEvent::Limit {
                account: Some("work".into()),
                folder: r"c:\users\me\.claude-work".into(),
                limit: LimitWindow::FiveHour,
                used: 80,
                share: 75,
            }]
        );
        assert!(b.watch(&config, at(NOW + 2)).is_empty(), "told once");
        // An hour on both 5-hour windows have started over; the account
        // without rules has no stop to reach, but its reset is told.
        let mut events = b.watch(&config, at(NOW + 3600));
        events.sort_by_key(|e| format!("{e:?}"));
        assert_eq!(
            events,
            [
                FleetEvent::Reset {
                    account: None,
                    folder: r"C:\Users\me\.claude".into(),
                    limit: LimitWindow::FiveHour,
                    used: None,
                },
                FleetEvent::Reset {
                    account: Some("work".into()),
                    folder: r"c:\users\me\.claude-work".into(),
                    limit: LimitWindow::FiveHour,
                    used: None,
                },
            ]
        );
    }

    #[test]
    fn the_terminals_accounts_come_back_only_for_terminals_still_there() {
        let mut b = Book::default();
        b.note(&report(r"C:\a", None, None), Some(7), stamp(NOW));
        b.note(&report(r"C:\b", None, None), Some(8), stamp(NOW));
        let kept = b.terminals().to_vec();
        let mut again = Book::default();
        again.take_back_terminals(kept, |w| w == 7);
        assert_eq!(again.folder_of(7), Some(r"C:\a"));
        assert_eq!(again.folder_of(8), None, "its window is gone");
    }

    #[test]
    fn the_book_survives_a_restart_without_what_has_reset() {
        let dir = std::env::temp_dir().join(format!("daifuku-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("usage.json");
        let mut b = Book {
            file: Some(file.clone()),
            ..Book::default()
        };
        b.note(&report(r"C:\a", Some(50), None), None, stamp(NOW));
        b.note(&report(r"C:\b", Some(5), Some(5)), None, stamp(NOW));
        b.save(&daifuku_win::setup::private_file_sddl(None, false));
        let mut again = Book {
            file: Some(file),
            ..Book::default()
        };
        // An hour on, the first account's only window has reset.
        again.load(NOW + 3600);
        let s = again.status(&config(), NOW + 3600, stamp(NOW + 3600));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].folder, r"C:\b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_usage_file_that_does_not_read_is_kept_aside_and_the_next_numbers_are_saved() {
        let dir = std::env::temp_dir().join(format!("daifuku-usage-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("usage.json");
        // As a version this one cannot read might have written it; then empty, cut and not text.
        let newer = br#"{"accounts": [{"folder": "C:\\Users\\me\\.claude-work"}]}"#;
        let all = [&newer[..], b"", br#"[{"folder": "C:"#, b"\xff\xfe["];
        for kept in all {
            std::fs::write(&file, kept).unwrap();
            let start = || {
                let mut b = Book {
                    file: Some(file.clone()),
                    ..Book::default()
                };
                b.load(NOW);
                b
            };
            let mut b = start();
            b.note(&report(r"C:\a", Some(50), None), None, stamp(NOW));
            b.save(&daifuku_win::setup::private_file_sddl(None, false));
            // The daemon starts again: the new numbers are there.
            assert!(start().limits(Path::new(r"C:\a")).is_some());
        }
        for (kept, end) in all.iter().zip(["", ".2", ".3", ".4"]) {
            let aside = std::fs::read(dir.join(format!("usage.json.unreadable{end}"))).unwrap();
            assert_eq!(aside, *kept, "the numbers it holds are not lost");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_usage_file_another_program_holds_is_not_saved_over() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("daifuku-usage-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("usage.json");
        let sddl = daifuku_win::setup::private_file_sddl(None, false);
        let mut first = Book {
            file: Some(file.clone()),
            ..Book::default()
        };
        first.note(&report(r"C:\a", Some(50), None), None, stamp(NOW));
        first.save(&sddl);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let mut b = Book {
            file: Some(file.clone()),
            ..Book::default()
        };
        b.load(NOW);
        drop(held);
        b.note(&report(r"C:\b", Some(5), None), None, stamp(NOW));
        b.save(&sddl);
        let mut again = Book {
            file: Some(file),
            ..Book::default()
        };
        again.load(NOW);
        assert!(
            again.limits(Path::new(r"C:\a")).is_some(),
            "the numbers it held are not saved over"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
