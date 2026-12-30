//! What the daemon keeps across a restart: the open fleets, what each agent
//! is doing, and since when.
//!
//! Every install restarts the daemon, and Task Scheduler restarts one that
//! stopped on an error. Without this, the restarted daemon would know no
//! fleet, so a fleet's key would open a second one beside it, and every
//! agent would stay uncoloured until its next hook.
//!
//! Window handles mean something only on the desktop they came from, and the
//! hooks' stamps only since Windows started. A save is therefore taken back
//! only within the same start of Windows and only while it is fresh, as it is
//! after an install or a restart on error, and every window in it is checked
//! again before it is used.

use serde::{Deserialize, Serialize};

use crate::state::{AgentState, Agents};

/// How long a save stays fresh, in seconds. Longer than an install or a
/// restart on error takes; shorter than signing out and in again usually
/// does, which leaves no window of the save behind.
pub const FRESH_SECONDS: u64 = 300;

/// 100 ns ticks per second.
pub const TICKS_PER_SECOND: u64 = 10_000_000;

/// A moment as the daemon keeps it on disk without a clock time: the start
/// of Windows by its boot id, and the interrupt time in it. One from another
/// start of Windows, or from a version that kept none, has no age.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// The boot id of its start of Windows, 0 for none known.
    pub boot_id: u64,
    /// The interrupt time, in 100 ns ticks since Windows started.
    pub ticks: u64,
}

impl Stamp {
    /// Its age at `now`, in whole seconds, when both are of the same known
    /// start of Windows.
    #[must_use]
    pub const fn seconds_before(self, now: Self) -> Option<u64> {
        if self.boot_id == 0 || self.boot_id != now.boot_id || self.ticks > now.ticks {
            return None;
        }
        Some((now.ticks - self.ticks) / TICKS_PER_SECOND)
    }
}

/// How a sign-in kept on disk compares with the one now. Signing out closes
/// every window without a new start of Windows, so the boot id alone does not
/// tell a window closed by hand from one the sign-out took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// The same, or a file from before sign-ins were kept.
    Same,
    /// An earlier one: its windows are gone, whatever has their numbers now.
    Other,
    /// One of the two did not read.
    Unknown,
}

impl SignIn {
    /// Compares the sign-in `then` a file names with the one `now`, each the
    /// number of its Windows session, 0 for one that did not read: Windows
    /// keeps session 0 for services, so nobody signs in to it.
    #[must_use]
    pub const fn of(then: Option<u32>, now: u32) -> Self {
        match then {
            None => Self::Same,
            Some(0) => Self::Unknown,
            Some(_) if now == 0 => Self::Unknown,
            Some(n) if n == now => Self::Same,
            Some(_) => Self::Other,
        }
    }
}

/// The daemon's state as written to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    /// The boot id of the start of Windows it was saved in, 0 in a save
    /// from a version that kept the start as a clock time.
    #[serde(default)]
    pub boot_id: u64,
    /// The interrupt time of the save, in 100 ns ticks since Windows started.
    pub at: u64,
    /// The sign-in its windows belong to, as [`SignIn`] numbers it, missing
    /// in a save from a version that kept none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<u32>,
    /// Every agent session.
    pub agents: Agents<u64>,
    /// Every open fleet.
    pub fleets: Vec<SavedFleet>,
    /// Since when each session has shown its state in its window, as an
    /// interrupt time.
    pub shown: Vec<SavedShown>,
    /// The agents' own processes, missing in a save from a version that kept
    /// none.
    #[serde(default)]
    pub processes: Vec<SavedProcess>,
    /// The labels `daifuku label` gave terminals before a session reported
    /// from them, by window, missing in a save from a version that kept none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<(u64, String)>,
    /// The labels of sessions that no peer holds, oldest first, missing in a
    /// save from a version that kept none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_labels: Vec<(String, String)>,
    /// Each terminal's account, by its Claude Code folder as its status line
    /// last reported it, missing in a save from a version that kept none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_folders: Vec<(u64, String)>,
}

/// One agent's process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedProcess {
    /// Its id, which Windows may have given to another one since.
    pub pid: u32,
    /// Which process of that id it was, by [`process_mark`].
    pub mark: String,
    /// The sessions it reported.
    pub sessions: Vec<String>,
    /// The ones another took the place of without a word that they ended,
    /// each with the interrupt time it did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub displaced: Vec<(String, u64)>,
    /// Whether it is an agent for sure, not the shell of one.
    #[serde(default)]
    pub sure: bool,
}

/// Tells process `pid`, which started at `started`, from every other one that
/// has its id in the start of Windows `boot_id`. When a process started is a
/// clock time, which no file keeps: some four billion moments share each mark,
/// so none can be read off it.
#[must_use]
pub fn process_mark(pid: u32, started: u64, boot_id: u64) -> String {
    // The mixing step of the SplitMix64 generator.
    const fn mix(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
    let mixed = mix(mix(mix(boot_id) ^ started) ^ pid as u64);
    format!("{:08x}", mixed >> 32)
}

/// One open fleet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFleet {
    /// The config's name for it.
    pub name: String,
    /// The monitor it opened on.
    pub monitor: String,
    /// The terminal in each cell, `None` for a closed one.
    pub slots: Vec<Option<u64>>,
}

/// Since when one session has shown its state in one window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedShown {
    /// The session.
    pub session: String,
    /// The window it runs in.
    pub window: u64,
    /// The state it shows.
    pub state: AgentState,
    /// Since when, as an interrupt time.
    pub since: u64,
}

impl Saved {
    /// Whether a daemon may take this save back, at the interrupt time
    /// `ticks` of the start of Windows `boot_id` names and in sign-in
    /// `sign_in`: the same start, a save younger than [`FRESH_SECONDS`], and
    /// no sign-out since, which took every window in it.
    #[must_use]
    pub const fn usable(&self, boot_id: u64, sign_in: u32, ticks: u64) -> bool {
        let same_start = self.boot_id != 0 && self.boot_id == boot_id && self.at <= ticks;
        let signed_out = matches!(SignIn::of(self.sign_in, sign_in), SignIn::Other);
        same_start && !signed_out && ticks - self.at <= FRESH_SECONDS * TICKS_PER_SECOND
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HookEvent;

    const HOUR: u64 = 3600 * TICKS_PER_SECOND;

    #[test]
    fn a_sign_in_is_compared_only_when_both_read() {
        assert_eq!(SignIn::of(None, 3), SignIn::Same, "an older file");
        assert_eq!(SignIn::of(Some(3), 3), SignIn::Same);
        assert_eq!(SignIn::of(Some(2), 3), SignIn::Other);
        assert_eq!(SignIn::of(Some(0), 3), SignIn::Unknown);
        assert_eq!(SignIn::of(Some(3), 0), SignIn::Unknown);
    }

    #[test]
    fn a_save_from_before_a_sign_out_is_not_taken_back() {
        let in_sign_in = |sign_in| Saved {
            sign_in,
            ..saved(1_000, HOUR)
        };
        assert!(in_sign_in(Some(3)).usable(1_000, 3, HOUR));
        assert!(!in_sign_in(Some(2)).usable(1_000, 3, HOUR));
        assert!(in_sign_in(None).usable(1_000, 3, HOUR), "an older save");
    }

    fn saved(boot_id: u64, at: u64) -> Saved {
        Saved {
            boot_id,
            at,
            sign_in: None,
            agents: Agents::new(),
            fleets: Vec::new(),
            shown: Vec::new(),
            processes: Vec::new(),
            labels: Vec::new(),
            session_labels: Vec::new(),
            account_folders: Vec::new(),
        }
    }

    #[test]
    fn the_terminals_accounts_come_back_with_the_save() {
        let s = Saved {
            account_folders: vec![(9, r"C:\Users\me\.claude".into())],
            ..saved(1_000, HOUR)
        };
        let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.account_folders, s.account_folders);
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("account_folders");
        let back: Saved = serde_json::from_value(old).unwrap();
        assert!(back.account_folders.is_empty());
    }

    #[test]
    fn labels_come_back_with_the_save_and_a_save_without_them_reads() {
        let s = Saved {
            labels: vec![(9, "tester".into())],
            session_labels: vec![("s".into(), "site qa".into())],
            ..saved(1_000, HOUR)
        };
        let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.labels, s.labels);
        assert_eq!(back.session_labels, s.session_labels);
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("labels");
        old.as_object_mut().unwrap().remove("session_labels");
        let back: Saved = serde_json::from_value(old).unwrap();
        assert!(back.labels.is_empty() && back.session_labels.is_empty());
    }

    #[test]
    fn a_process_mark_tells_two_starts_of_one_id_apart() {
        let at = 134_109_000_000_000_000;
        let mark = process_mark(4_200, at, 290);
        assert_eq!(mark, process_mark(4_200, at, 290));
        assert_ne!(mark, process_mark(4_200, at + 1, 290));
        assert_ne!(mark, process_mark(4_204, at, 290));
        assert_ne!(mark, process_mark(4_200, at, 291));
        assert_eq!(mark.len(), 8, "{mark}: shorter than any moment");
    }

    #[test]
    fn a_save_without_processes_reads() {
        let mut old = serde_json::to_value(saved(1_000, HOUR)).unwrap();
        old.as_object_mut().unwrap().remove("processes");
        let back: Saved = serde_json::from_value(old).unwrap();
        assert!(back.processes.is_empty());
    }

    #[test]
    fn a_fresh_save_from_this_start_of_windows_is_taken_back() {
        let s = saved(290, HOUR);
        assert!(s.usable(290, 3, HOUR));
        assert!(s.usable(290, 3, HOUR + 5 * TICKS_PER_SECOND));
    }

    #[test]
    fn a_save_from_another_start_of_windows_is_not() {
        let s = saved(290, HOUR);
        // Windows started again; its interrupt time began anew.
        assert!(!s.usable(291, 3, 30 * TICKS_PER_SECOND));
        // Started again, and already up longer than at the save.
        assert!(!s.usable(291, 3, HOUR + TICKS_PER_SECOND));
        // An interrupt time behind the save's is another start, whatever
        // the boot id says.
        assert!(!s.usable(290, 3, HOUR - 1));
    }

    #[test]
    fn a_save_with_no_start_of_windows_is_not() {
        // From a version that kept the start as a clock time.
        let text = serde_json::to_string(&saved(290, 1))
            .unwrap()
            .replace(r#""boot_id":290"#, r#""boot":1762851000"#);
        assert!(text.contains(r#""boot":"#), "{text}");
        let old: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(old.boot_id, 0);
        assert!(!old.usable(0, 3, 1));
        assert!(!saved(0, HOUR).usable(0, 3, HOUR));
    }

    #[test]
    fn a_stale_save_is_not() {
        let s = saved(290, HOUR);
        assert!(s.usable(290, 3, HOUR + FRESH_SECONDS * TICKS_PER_SECOND));
        assert!(!s.usable(290, 3, HOUR + FRESH_SECONDS * TICKS_PER_SECOND + 1));
    }

    #[test]
    fn a_stamp_has_an_age_only_in_its_own_start_of_windows() {
        let at = Stamp {
            boot_id: 290,
            ticks: HOUR,
        };
        let later = |boot_id, ticks| Stamp { boot_id, ticks };
        assert_eq!(at.seconds_before(at), Some(0));
        assert_eq!(
            at.seconds_before(later(290, HOUR + 90 * TICKS_PER_SECOND)),
            Some(90)
        );
        assert_eq!(
            at.seconds_before(later(290, HOUR + 2 * TICKS_PER_SECOND - 1)),
            Some(1)
        );
        assert_eq!(at.seconds_before(later(291, HOUR + TICKS_PER_SECOND)), None);
        assert_eq!(at.seconds_before(later(290, HOUR - 1)), None);
        assert_eq!(Stamp::default().seconds_before(Stamp::default()), None);
        let none = Stamp {
            boot_id: 0,
            ticks: 1,
        };
        assert_eq!(none.seconds_before(later(0, HOUR)), None);
    }

    #[test]
    fn agents_round_trip_through_json() {
        let mut agents = Agents::new();
        agents.apply(
            7,
            &HookEvent {
                session_id: "s".into(),
                hook_event_name: "PermissionRequest".into(),
                daifuku_at: Some(42),
                ..HookEvent::default()
            },
        );
        let s = Saved {
            agents,
            fleets: vec![SavedFleet {
                name: "agents".into(),
                monitor: "portrait".into(),
                slots: vec![Some(7), None],
            }],
            shown: vec![SavedShown {
                session: "s".into(),
                window: 7,
                state: AgentState::Waiting,
                since: 40,
            }],
            ..saved(1_000, HOUR)
        };
        let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.agents.window_state(7), Some(AgentState::Waiting));
        assert_eq!(back.agents.needs_you(), vec![7]);
        assert_eq!(back.fleets, s.fleets);
        assert_eq!(back.shown, s.shown);
        // The stamp came along: an event sent before it is still late.
        let mut agents = back.agents;
        let late = HookEvent {
            session_id: "s".into(),
            hook_event_name: "PostToolUse".into(),
            daifuku_at: Some(41),
            ..HookEvent::default()
        };
        assert!(!agents.apply(7, &late));
    }

    #[test]
    fn the_sessions_that_ended_come_back_with_the_save() {
        let event = |session: &str, name: &str, at: u64| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            daifuku_at: Some(at),
            ..HookEvent::default()
        };
        let mut agents = Agents::new();
        agents.apply(7, &event("said", "PreToolUse", 10));
        agents.apply(7, &event("said", "SessionEnd", 30));
        agents.apply(7, &event("gone", "PreToolUse", 10));
        agents.end_session("gone", 30);
        let s = Saved {
            agents,
            ..saved(1_000, HOUR)
        };
        let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        let mut agents = back.agents;
        // A late hook after an install restarted the daemon is still late.
        assert!(!agents.apply(7, &event("said", "PostToolUse", 20)));
        assert!(!agents.apply(7, &event("gone", "PostToolUse", 20)));
        assert!(agents.is_empty());
    }
}
