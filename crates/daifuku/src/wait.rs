//! `daifuku wait`: blocks until an agent's terminal reaches a state, for a
//! script or an agent that hands out work and wants to know when it is done.
//!
//! It asks the daemon for its status twice a second, so it needs what every
//! command that talks to the daemon needs: an administrator terminal.

use std::time::Duration;

use daifuku_core::protocol::Status;
use daifuku_core::state::AgentState;
use serde::Serialize;

use crate::output::ErrorCode;

/// The state to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Until {
    /// The end of the agent's next turn: once it has been seen working,
    /// anything but working. A terminal that just opened shows done before
    /// its first task, which this does not take for the task's end.
    Turn,
    /// Anything but working, now: done, waiting for you or failed.
    Stopped,
    /// Finished its turn.
    Done,
    /// Waiting for you.
    Waiting,
    /// The turn ended on an error.
    Failed,
}

impl Until {
    /// Whether `state` is what is waited for, `worked` saying whether the
    /// agent has been seen working since the wait began.
    #[must_use]
    pub fn reached(self, state: AgentState, worked: bool) -> bool {
        match self {
            Self::Turn => worked && state != AgentState::Working,
            Self::Stopped => state != AgentState::Working,
            Self::Done => state == AgentState::Done,
            Self::Waiting => state == AgentState::Waiting,
            Self::Failed => state == AgentState::Failed,
        }
    }
}

/// What `daifuku wait --json` prints once the state is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waited {
    /// Always `waited`.
    pub result: &'static str,
    /// The terminal's window.
    pub window: u64,
    /// The state it reached; `exited` when its agent ended and the terminal
    /// stayed, `closed` when the terminal closed.
    pub state: &'static str,
    /// Its label, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The session whose state it shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// How long the wait took, in seconds.
    pub seconds: u64,
}

/// Where the terminal waited for is, as one status shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// It reached the state: its window, the state, its label and session.
    Reached(u64, AgentState, Option<String>, Option<String>),
    /// Not yet.
    Waiting,
    /// Its agent ended, and the terminal is still open.
    Exited(u64),
    /// The terminal it was is gone.
    Closed(u64),
    /// No terminal is called that.
    Unknown,
}

/// What a wait has seen of its terminal so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    /// Its window, once found.
    pub window: Option<u64>,
    /// Whether an agent has reported from it.
    pub agent: bool,
    /// Whether that agent has been seen working.
    pub worked: bool,
}

pub use daifuku_core::protocol::window_number;

/// Where `target`, a window handle or a label in any case, is in `status`,
/// with `seen` what earlier statuses showed of it, brought up to date.
#[must_use]
pub fn step(status: &Status, target: &str, until: Until, seen: &mut Seen) -> Step {
    let number = window_number(target);
    // Once found, it is followed by its window: a label can move on to
    // another terminal, a window cannot.
    let followed = seen.window;
    let is = |window: u64, label: Option<&String>| match followed {
        Some(w) => window == w,
        None => number == Some(window) || label.is_some_and(|l| l.eq_ignore_ascii_case(target)),
    };
    let agent = status
        .agents
        .iter()
        .find(|a| is(a.window, a.label.as_ref()));
    if let Some(a) = agent {
        seen.window = Some(a.window);
        seen.agent = true;
        seen.worked |= a.state == AgentState::Working;
        if until.reached(a.state, seen.worked) {
            return Step::Reached(a.window, a.state, a.label.clone(), a.session_id.clone());
        }
        return Step::Waiting;
    }
    // Opened, but its agent has not reported yet.
    let peer = status
        .peers
        .iter()
        .find(|p| is(p.window, p.label.as_ref()))
        .map(|p| p.window);
    let in_fleet = status
        .fleets
        .iter()
        .flat_map(|f| &f.windows)
        .find(|&&w| is(w, None))
        .copied();
    // A fleet's terminal by its name, as status shows it.
    let named = status
        .terminals
        .iter()
        .find(|t| is(t.window, t.label.as_ref()))
        .map(|t| t.window);
    match (peer.or(in_fleet).or(named), followed) {
        // Its agent reported and is gone: it ended, by `/exit` or because
        // its process did.
        (Some(w), _) if seen.agent => Step::Exited(w),
        (Some(w), _) => {
            seen.window = Some(w);
            Step::Waiting
        }
        (None, Some(w)) => Step::Closed(w),
        (None, None) => Step::Unknown,
    }
}

/// The windows of every terminal in `status` whose label is `target`, in any
/// case, each once. A peer counts by the label `terminals` shows for it, as
/// `close --terminal` counts it, not by the one it was spawned with.
fn called(status: &Status, target: &str) -> Vec<u64> {
    let labelled = (status.agents.iter().map(|a| (a.window, &a.label)))
        .chain(status.terminals.iter().map(|t| (t.window, &t.label)));
    let mut windows: Vec<u64> = labelled
        .filter(|(_, label)| {
            label
                .as_ref()
                .is_some_and(|l| l.eq_ignore_ascii_case(target))
        })
        .map(|(w, _)| w)
        .collect();
    windows.sort_unstable();
    windows.dedup();
    windows
}

/// Why the daemon gave no status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    pub code: ErrorCode,
    pub message: String,
    /// It is only busy with another command, such as opening a fleet, and
    /// says nothing about the agent waited for.
    pub busy: bool,
}

/// What an answer is given at least, so a wait with no time left still looks
/// once.
const LEAST_ANSWER: Duration = Duration::from_secs(1);

/// How long after an install a command that follows the daemon still asks
/// one that does not answer: the new daemon takes a moment to listen.
const AFTER_INSTALL: Duration = Duration::from_secs(5);

/// Whether a daemon that did not answer at `now` is asked again: while an
/// install runs, as `running` says, and for [`AFTER_INSTALL`] after one was
/// last seen running, which `seen` keeps.
pub fn outlasts_install(running: bool, seen: &mut Option<Duration>, now: Duration) -> bool {
    if running {
        *seen = Some(now);
        return true;
    }
    seen.is_some_and(|at| now.saturating_sub(at) < AFTER_INSTALL)
}

/// Asks for the status with `ask` until `target` reaches `until`, its
/// terminal closes or its agent ends, with `pause` between two asks, for as
/// long as `waited` says less than `timeout`. `ask` is told how long it may
/// take, and a daemon that is only busy is asked again, as is one that does
/// not answer while an install runs, which `installing` says. `open` says
/// whether a window still exists: a terminal Daifuku did not open leaves the
/// status with its agent, and may well stay.
///
/// # Errors
///
/// When the daemon does not answer for another reason, no terminal is called
/// `target`, or the time is up.
#[allow(clippy::too_many_arguments)]
pub fn follow(
    target: &str,
    until: Until,
    timeout: Duration,
    mut ask: impl FnMut(Duration) -> Result<Status, Unanswered>,
    open: impl Fn(u64) -> bool,
    installing: impl Fn() -> bool,
    mut pause: impl FnMut(),
    waited: impl Fn() -> Duration,
) -> Result<Step, Unanswered> {
    let failed = |code, message| Unanswered {
        code,
        message,
        busy: false,
    };
    let mut seen = Seen::default();
    let mut install = None;
    loop {
        match ask(timeout.saturating_sub(waited()).max(LEAST_ANSWER)) {
            Ok(status) if seen.window.is_none() && called(&status, target).len() > 1 => {
                let many = called(&status, target);
                return Err(failed(
                    ErrorCode::Daemon,
                    format!(
                        "{} terminals are called `{target}`: name one by its window, {}",
                        many.len(),
                        many.iter()
                            .map(|w| format!("{w:#010x}"))
                            .collect::<Vec<_>>()
                            .join(" or ")
                    ),
                ));
            }
            Ok(status) => {
                let there = step(&status, target, until, &mut seen);
                // The new daemon knows the agent, so its going is an end again.
                if status.agents.iter().any(|a| Some(a.window) == seen.window) {
                    install = None;
                }
                match there {
                    Step::Waiting => {}
                    Step::Unknown => {
                        return Err(failed(
                            ErrorCode::Daemon,
                            format!("no agent terminal is called `{target}`"),
                        ));
                    }
                    // A daemon started since may not know the terminal yet: not a sign its agent ended.
                    Step::Closed(w) if open(w) && install.is_some() => {}
                    Step::Closed(w) if open(w) => return Ok(Step::Exited(w)),
                    there => return Ok(there),
                }
            }
            Err(e) if e.busy => {}
            Err(_) if outlasts_install(installing(), &mut install, waited()) => {}
            Err(e) => return Err(e),
        }
        if waited() >= timeout {
            return Err(failed(
                ErrorCode::Timeout,
                format!(
                    "`{target}` did not get there in {} seconds",
                    timeout.as_secs()
                ),
            ));
        }
        pause();
    }
}

/// How long a hook waits between two looks at an install that runs.
pub const INSTALL_PAUSE: Duration = Duration::from_millis(200);

/// How often it looks: for five seconds, half of what an agent gives a hook.
const INSTALL_LOOKS: usize = 25;

/// Waits with `pause` while an install or uninstall is `running`, but not
/// for ever. Says whether one ran, so whether to report once more.
pub fn past_install(running: impl Fn() -> bool, mut pause: impl FnMut()) -> bool {
    let mut ran = false;
    for _ in 0..INSTALL_LOOKS {
        if !running() {
            break;
        }
        ran = true;
        pause();
    }
    ran
}

#[cfg(test)]
mod tests {
    use super::*;
    use daifuku_core::protocol::{AgentWindow, FleetStatus, PeerStatus, TerminalStatus};

    fn agent(window: u64, state: AgentState, label: Option<&str>) -> AgentWindow {
        AgentWindow {
            window,
            title: String::new(),
            state,
            for_seconds: 0,
            label: label.map(Into::into),
            fleet: None,
            session_id: Some(format!("s{window}")),
            cwd: None,
            last_tool: None,
            last_message: None,
            transcript_path: None,
            account: None,
            warning: false,
        }
    }

    /// [`follow`] on `answers`, one each half second, for four seconds.
    fn follow_all(answers: Vec<Result<Status, Unanswered>>) -> (Result<Step, Unanswered>, usize) {
        follow_installing(answers, |_| false)
    }

    /// [`follow_all`], with `installing` saying from the number of asks so
    /// far whether an install runs.
    fn follow_installing(
        answers: Vec<Result<Status, Unanswered>>,
        installing: impl Fn(usize) -> bool,
    ) -> (Result<Step, Unanswered>, usize) {
        let left = std::cell::RefCell::new(answers.into_iter());
        let asked = std::cell::Cell::new(0);
        let half = |n: usize| Duration::from_millis(500 * u64::try_from(n).unwrap());
        let end = follow(
            "site qa",
            Until::Turn,
            Duration::from_secs(4),
            |within| {
                let left_over = Duration::from_secs(4).saturating_sub(half(asked.get()));
                assert_eq!(within, left_over.max(LEAST_ANSWER));
                asked.set(asked.get() + 1);
                left.borrow_mut().next().unwrap()
            },
            |w| w == 10,
            || installing(asked.get()),
            || {},
            || half(asked.get()),
        );
        (end, asked.get())
    }

    #[test]
    fn a_wait_outlasts_an_install_but_not_a_stop() {
        let done = || {
            let mut s = status();
            s.agents[0].state = AgentState::Done;
            Ok(s)
        };
        // The install stops the daemon after the first answer and has started
        // the new one, not yet listening, when it ends after the fourth ask.
        let answers = || {
            vec![
                Ok(status()),
                unanswered(false),
                unanswered(false),
                unanswered(false),
                unanswered(false),
                done(),
            ]
        };
        let (end, asked) = follow_installing(answers(), |n| (2..=4).contains(&n));
        assert!(
            matches!(end, Ok(Step::Reached(10, AgentState::Done, ..))),
            "{end:?}"
        );
        assert_eq!(asked, 6);
        // `daifuku stop` holds no install: it ends the wait at once.
        let (end, asked) = follow_installing(answers(), |_| false);
        assert_eq!((end.unwrap_err().code, asked), (ErrorCode::Ipc, 2));
        // An install that does not end is still held to the time given.
        let (end, asked) = follow_installing((0..8).map(|_| unanswered(false)).collect(), |_| true);
        assert_eq!((end.unwrap_err().code, asked), (ErrorCode::Timeout, 8));
    }

    #[test]
    fn a_daemon_that_did_not_take_back_the_terminal_after_an_install_is_no_end() {
        let done = || {
            let mut s = status();
            s.agents[0].state = AgentState::Done;
            Ok(s)
        };
        // As after a switch to an elevated daemon, whose saved state is another.
        let knows_nothing = || Ok(Status::default());
        let answers = vec![
            Ok(status()),
            unanswered(false),
            knows_nothing(),
            knows_nothing(),
            done(),
        ];
        let (end, asked) = follow_installing(answers, |n| n == 2);
        assert!(
            matches!(end, Ok(Step::Reached(10, AgentState::Done, ..))),
            "{end:?}"
        );
        assert_eq!(asked, 5);
        // One that never shows again runs to the time given, not to `exited`.
        let mut answers = vec![Ok(status()), unanswered(false)];
        answers.extend((0..6).map(|_| knows_nothing()));
        let (end, asked) = follow_installing(answers, |n| n == 2);
        assert_eq!((end.unwrap_err().code, asked), (ErrorCode::Timeout, 8));
    }

    #[test]
    fn an_agent_that_ends_after_an_install_took_it_back_has_exited() {
        let answers = vec![
            Ok(status()),
            unanswered(false),
            Ok(Status::default()),
            Ok(status()),
            Ok(Status::default()),
        ];
        let (end, asked) = follow_installing(answers, |n| n == 2);
        assert_eq!((end, asked), (Ok(Step::Exited(10)), 5));
    }

    #[test]
    fn a_daemon_that_does_not_answer_long_after_an_install_is_not_asked_again() {
        let mut seen = None;
        let at = |s| Duration::from_secs(s);
        assert!(!outlasts_install(false, &mut seen, at(1)), "no install");
        assert!(outlasts_install(true, &mut seen, at(2)));
        assert!(outlasts_install(true, &mut seen, at(9)));
        assert!(outlasts_install(
            false,
            &mut seen,
            at(9) + AFTER_INSTALL / 2
        ));
        assert!(!outlasts_install(false, &mut seen, at(9) + AFTER_INSTALL));
    }

    fn unanswered(busy: bool) -> Result<Status, Unanswered> {
        Err(Unanswered {
            code: ErrorCode::Ipc,
            message: "why".into(),
            busy,
        })
    }

    #[test]
    fn a_wait_outlasts_a_daemon_that_is_busy_and_no_other_failure() {
        let done = || {
            let mut s = status();
            s.agents[0].state = AgentState::Done;
            Ok(s)
        };
        let (end, _) = follow_all(vec![
            unanswered(true),
            Ok(status()),
            unanswered(true),
            unanswered(true),
            done(),
        ]);
        assert!(
            matches!(end, Ok(Step::Reached(10, AgentState::Done, ..))),
            "{end:?}"
        );
        // One that is not running ends it at once.
        let (end, asked) = follow_all(vec![Ok(status()), unanswered(false)]);
        assert_eq!((end.unwrap_err().code, asked), (ErrorCode::Ipc, 2));
        // Busy to the end is still held to the time given.
        let (end, asked) = follow_all((0..8).map(|_| unanswered(true)).collect());
        assert_eq!((end.unwrap_err().code, asked), (ErrorCode::Timeout, 8));
    }

    #[test]
    fn a_label_two_terminals_share_names_neither_of_them() {
        let both = || {
            let mut s = status();
            s.agents.push(agent(13, AgentState::Done, Some("site qa")));
            Ok(s)
        };
        let (end, asked) = follow_all((0..8).map(|_| both()).collect());
        let end = end.unwrap_err();
        assert_eq!((end.code, asked), (ErrorCode::Daemon, 1));
        assert_eq!(
            end.message,
            "2 terminals are called `site qa`: name one by its window, 0x0000000a or 0x0000000d"
        );
        // One terminal listed both with its agent and by its name is one.
        let mut once = status();
        once.terminals = vec![TerminalStatus {
            window: 10,
            label: Some("site qa".into()),
            agent: true,
            problem: None,
        }];
        assert_eq!(first(&once, "site qa", Until::Done).1.window, Some(10));
        let (end, _) = follow_all((0..8).map(|_| Ok(once.clone())).collect());
        assert_eq!(end.unwrap_err().code, ErrorCode::Timeout);
        // A peer whose label shows on the window its session moved to is one.
        let mut moved = status();
        moved.peers[0].label = Some("site qa".into());
        moved.terminals = vec![TerminalStatus {
            window: 20,
            label: None,
            agent: false,
            problem: None,
        }];
        let (end, _) = follow_all((0..8).map(|_| Ok(moved.clone())).collect());
        assert_eq!(end.unwrap_err().code, ErrorCode::Timeout);
        // Once found, another terminal taking the label leaves the wait on its own.
        let mut done = both().unwrap();
        done.agents[0].state = AgentState::Done;
        let (end, _) = follow_all(vec![Ok(status()), both(), Ok(done)]);
        assert!(
            matches!(end, Ok(Step::Reached(10, AgentState::Done, ..))),
            "{end:?}"
        );
    }

    #[test]
    fn an_agent_that_ended_in_a_window_still_there_has_exited_not_closed() {
        // Neither is one Daifuku opened, so nothing but the agent was listed.
        let of = |window| {
            let mut s = status();
            s.agents = vec![agent(window, AgentState::Working, Some("site qa"))];
            Ok(s)
        };
        let gone = || Ok(Status::default());
        assert_eq!(follow_all(vec![of(10), gone()]).0, Ok(Step::Exited(10)));
        assert_eq!(follow_all(vec![of(99), gone()]).0, Ok(Step::Closed(99)));
    }

    fn status() -> Status {
        Status {
            agents: vec![
                agent(10, AgentState::Working, Some("Site QA")),
                agent(11, AgentState::Done, Some("agents 2")),
                agent(12, AgentState::Waiting, None),
            ],
            peers: vec![PeerStatus {
                window: 20,
                label: Some("docs".into()),
                directory: r"C:\src\docs".into(),
                session_id: None,
            }],
            fleets: vec![FleetStatus {
                name: "agents".into(),
                monitor: String::new(),
                windows: vec![11, 30],
            }],
            ..Status::default()
        }
    }

    #[test]
    fn a_window_is_typed_in_decimal_or_hex() {
        assert_eq!(window_number("1050190"), Some(1_050_190));
        assert_eq!(window_number("0x0010064e"), Some(0x0010_064e));
        assert_eq!(window_number("0X1F"), Some(31));
        assert_eq!(window_number("site"), None);
        assert_eq!(window_number("0xzz"), None);
    }

    #[test]
    fn a_window_takes_digits_only() {
        for bad in ["+1050190", "0x+10064e", "0X+1F", "abc"] {
            assert_eq!(window_number(bad), None, "{bad}");
        }
        assert_eq!(first(&status(), "+12", Until::Done).0, Step::Unknown);
    }

    #[test]
    fn stopped_is_anything_but_working_and_a_turn_needs_work_first() {
        assert!(!Until::Stopped.reached(AgentState::Working, false));
        for st in [AgentState::Done, AgentState::Waiting, AgentState::Failed] {
            assert!(Until::Stopped.reached(st, false));
            assert!(Until::Turn.reached(st, true));
            // Done right after a start is not the end of a turn.
            assert!(!Until::Turn.reached(st, false));
        }
        assert!(!Until::Turn.reached(AgentState::Working, true));
        assert!(Until::Done.reached(AgentState::Done, false));
        assert!(!Until::Done.reached(AgentState::Waiting, false));
        assert!(Until::Failed.reached(AgentState::Failed, false));
        assert!(Until::Waiting.reached(AgentState::Waiting, false));
    }

    fn first(s: &Status, target: &str, until: Until) -> (Step, Seen) {
        let mut seen = Seen::default();
        (step(s, target, until, &mut seen), seen)
    }

    #[test]
    fn a_terminal_is_found_by_its_window_or_its_label_in_any_case() {
        let s = status();
        let (found, seen) = first(&s, "site qa", Until::Done);
        assert_eq!(found, Step::Waiting);
        assert_eq!(seen.window, Some(10));
        assert_eq!(
            first(&s, "AGENTS 2", Until::Done).0,
            Step::Reached(
                11,
                AgentState::Done,
                Some("agents 2".into()),
                Some("s11".into())
            )
        );
        assert_eq!(
            first(&s, "12", Until::Stopped).0,
            Step::Reached(12, AgentState::Waiting, None, Some("s12".into()))
        );
        assert_eq!(first(&s, "0xc", Until::Done).1.window, Some(12));
    }

    #[test]
    fn a_turn_ends_only_after_the_agent_was_seen_working() {
        let mut s = status();
        let mut seen = Seen::default();
        // Done from its start: not yet.
        assert_eq!(step(&s, "agents 2", Until::Turn, &mut seen), Step::Waiting);
        s.agents[1].state = AgentState::Working;
        assert_eq!(step(&s, "agents 2", Until::Turn, &mut seen), Step::Waiting);
        assert!(seen.worked);
        s.agents[1].state = AgentState::Done;
        assert!(matches!(
            step(&s, "agents 2", Until::Turn, &mut seen),
            Step::Reached(11, AgentState::Done, ..)
        ));
    }

    #[test]
    fn a_terminal_whose_agent_has_not_reported_yet_is_waited_for() {
        let s = status();
        let (found, seen) = first(&s, "docs", Until::Done);
        assert_eq!((found, seen.window), (Step::Waiting, Some(20)));
        assert_eq!(first(&s, "30", Until::Done).1.window, Some(30));
    }

    #[test]
    fn a_fleet_terminal_is_waited_for_by_its_name_before_its_agent_reports() {
        let mut s = status();
        s.terminals = vec![TerminalStatus {
            window: 30,
            label: Some("agents 3".into()),
            agent: false,
            problem: None,
        }];
        let (found, seen) = first(&s, "AGENTS 3", Until::Turn);
        assert_eq!((found, seen.window), (Step::Waiting, Some(30)));
    }

    #[test]
    fn an_agent_that_ended_in_a_terminal_that_stays_open_has_exited() {
        let mut s = status();
        let mut seen = Seen::default();
        assert_eq!(step(&s, "11", Until::Turn, &mut seen), Step::Waiting);
        // Its session forgotten, its terminal still in its fleet.
        s.agents.retain(|a| a.window != 11);
        assert_eq!(step(&s, "11", Until::Turn, &mut seen), Step::Exited(11));
    }

    #[test]
    fn a_terminal_that_was_there_and_went_is_closed_and_a_new_name_unknown() {
        let s = status();
        let mut seen = Seen {
            window: Some(99),
            ..Seen::default()
        };
        assert_eq!(
            step(&s, "Site QA", Until::Done, &mut seen),
            Step::Closed(99)
        );
        assert_eq!(first(&s, "nobody", Until::Done).0, Step::Unknown);
        assert_eq!(first(&s, "77", Until::Done).0, Step::Unknown);
    }

    #[test]
    fn a_hook_waits_out_an_install_but_not_for_ever() {
        let look = |lasts: usize| {
            let pauses = std::cell::Cell::new(0);
            let ran = past_install(|| pauses.get() < lasts, || pauses.set(pauses.get() + 1));
            (ran, pauses.get())
        };
        assert_eq!(look(0), (false, 0), "no install, no wait");
        assert_eq!(look(3), (true, 3));
        assert_eq!(look(usize::MAX), (true, INSTALL_LOOKS));
        // With the start of a daemon after it, within an agent's ten seconds.
        let longest = INSTALL_PAUSE * u32::try_from(INSTALL_LOOKS).unwrap();
        assert!(longest <= Duration::from_secs(5));
    }
}
