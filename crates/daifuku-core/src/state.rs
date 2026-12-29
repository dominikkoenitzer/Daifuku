//! What each agent is doing, and what a terminal window shows as a result.
//!
//! An agent reports through its hooks: every hook event it fires arrives as a
//! [`HookEvent`] naming the session and the event. [`Agents`] turns that
//! stream into one [`AgentState`] per session and, because one terminal window
//! can hold several sessions in tabs, one state per window: the most urgent of
//! its sessions. A window with a session waiting for approval shows waiting,
//! whatever its other tabs are doing, because that is the one that needs you.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What an agent is doing right now.
///
/// The order is urgency, least to most: a window takes the maximum over its
/// sessions, so [`AgentState::Waiting`] beats everything.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Finished its turn, or never started one: nothing to do until you type.
    Done,
    /// Thinking, calling tools, writing.
    Working,
    /// The turn ended on an error: rate limit, authentication, an API fault.
    Failed,
    /// Blocked on you: a permission prompt or a question it asked.
    Waiting,
}

impl AgentState {
    /// Every state, least urgent first.
    pub const ALL: [Self; 4] = [Self::Done, Self::Working, Self::Failed, Self::Waiting];

    /// The lower-case name used in the config file and on the command line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Working => "working",
            Self::Failed => "failed",
            Self::Waiting => "waiting",
        }
    }
}

/// One hook call as the agent reported it: the fields Daifuku reads from the
/// JSON a hook receives on standard input. Everything else in that JSON is
/// ignored, so a newer agent adding fields changes nothing here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEvent {
    /// The agent's own session id, stable for the life of the session.
    pub session_id: String,
    /// The event name, `PreToolUse`, `Stop` and so on.
    pub hook_event_name: String,
    /// Set on `Notification` events: `permission_prompt`, `idle_prompt`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_type: Option<String>,
    /// Set when the event comes from a subagent rather than the session's
    /// main thread. Subagents run alongside it and ask for permission on
    /// their own, under the same session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Set on tool events: the tool's name, `Bash`, `apply_patch` and so on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Set on `SessionStart` events: how the session started, `startup`,
    /// `resume`, `compact` and so on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Set on `PreCompact` and `PostCompact` events: `manual` for a
    /// `/compact` you ran, `auto` for one the agent started itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// The folder the session works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The file the agent writes the session's transcript to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// Set on `Notification` events: the text the agent shows, such as what
    /// it asks permission for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// When the hook started, in 100 ns ticks since Windows started, stamped
    /// by `daifuku hook` itself. Agents run their hooks in the background and
    /// they may finish out of order; this puts them back in order. Windows'
    /// interrupt time, not the wall clock, so setting the clock back does not
    /// make every event after it look late.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daifuku_at: Option<u64>,
}

/// What an event means for the session that sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// The session is now in this state.
    To(AgentState),
    /// The session is over; forget it.
    End,
    /// One subagent of the session finished; whatever it waited for is no
    /// longer asked.
    ThreadEnd,
    /// The session has sat at its prompt for a while: its main thread is
    /// neither working nor asking anything. Claude Code sends no `Stop` for
    /// a turn you interrupt, so this is how such a turn ends. A failure
    /// stays, and so does a subagent's question.
    Idle,
    /// The event says nothing about the state (a config change, a file
    /// watcher, an event this version does not know).
    Ignore,
}

impl HookEvent {
    /// Reads the JSON a hook receives on standard input. It is read as it
    /// comes and only the fields above are kept, so an event that carries a
    /// whole file, as a tool event for a large edit does, is never held in
    /// memory whole.
    ///
    /// # Errors
    ///
    /// When the input cannot be read, is not JSON or lacks the session id or
    /// event name.
    pub fn from_hook_input(input: impl std::io::Read) -> Result<Self, serde_json::Error> {
        serde_json::from_reader(input)
    }

    /// Drops a folder, transcript path or tool name longer than any real
    /// one, and cuts the message to [`MAX_MESSAGE`] bytes, so what the event
    /// adds to a tracked session stays small.
    pub fn trim(&mut self) {
        for path in [&mut self.cwd, &mut self.transcript_path] {
            if path.as_ref().is_some_and(|p| p.len() > MAX_PATH_LEN) {
                *path = None;
            }
        }
        if self
            .tool_name
            .as_ref()
            .is_some_and(|t| t.len() > MAX_SESSION_ID)
        {
            self.tool_name = None;
        }
        if let Some(m) = &mut self.message
            && m.len() > MAX_MESSAGE
        {
            let mut end = MAX_MESSAGE;
            while !m.is_char_boundary(end) {
                end -= 1;
            }
            m.truncate(end);
        }
    }

    /// What this event means.
    ///
    /// Claude Code's events, by what they tell us:
    ///
    /// - A prompt was sent, a tool is about to run or just ran, a subagent
    ///   started, the chat is being compacted: **working**. A tool that
    ///   failed is still working, because the agent carries on and tries
    ///   something else.
    /// - A permission prompt is up, an MCP server is asking a question, or
    ///   Codex asks one with its `request_user_input` tool: **waiting**. A
    ///   denied permission or an answer puts it back to work.
    /// - The turn ended, or a `/compact` you ran is finished: **done**. It
    ///   ended on an error: **failed**. A rate-limited session that resumed
    ///   by itself is working again. A session that starts again after a
    ///   compaction says nothing new: one the agent started itself may be in
    ///   the middle of a turn, and Codex starts it only with the next prompt.
    /// - Nothing has happened at the prompt for about a minute: see
    ///   [`Transition::Idle`].
    /// - The session closed: forget it.
    #[must_use]
    pub fn transition(&self) -> Transition {
        match self.hook_event_name.as_str() {
            // Codex has no event for its own questions: the tool that asks
            // one is the only sign, and it returns once you answer.
            "PreToolUse" if self.tool_name.as_deref() == Some("request_user_input") => {
                Transition::To(AgentState::Waiting)
            }
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
            | "PostToolBatch" | "PermissionDenied" | "SubagentStart" | "PreCompact"
            | "ElicitationResult" => Transition::To(AgentState::Working),
            "PostCompact" if self.trigger.as_deref() == Some("manual") => {
                Transition::To(AgentState::Done)
            }
            "PostCompact" => Transition::To(AgentState::Working),
            "PermissionRequest" | "Elicitation" => Transition::To(AgentState::Waiting),
            // Not `agent_needs_input`: that is a background session asking
            // while agent view is open. It runs apart from this window and
            // never reports from it, so nothing would clear the wait once
            // it is answered.
            "Notification" => match self.notification_type.as_deref() {
                Some("permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog") => {
                    Transition::To(AgentState::Waiting)
                }
                Some("quota_auto_resume_fired") => Transition::To(AgentState::Working),
                Some("idle_prompt") => Transition::Idle,
                _ => Transition::Ignore,
            },
            "SessionStart" if self.source.as_deref() == Some("compact") => Transition::Ignore,
            // Codex reports a turn the user interrupted as an event of its
            // own; the agent is idle either way.
            "SessionStart" | "Stop" | "Interrupt" => Transition::To(AgentState::Done),
            "StopFailure" => Transition::To(AgentState::Failed),
            "SessionEnd" => Transition::End,
            "SubagentStop" => Transition::ThreadEnd,
            _ => Transition::Ignore,
        }
    }
}

/// Every known session, grouped by the window it runs in.
///
/// The window key is opaque here: the daemon uses the window handle. Keeping
/// it generic is what lets every rule below be tested without a desktop.
/// It is saved whole, so a restarted daemon picks up where it left off.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agents<W: Ord + Copy> {
    sessions: BTreeMap<String, Session<W>>,
    /// The latest hook time of sessions that ended, so a late event of one
    /// does not bring it back. Oldest first, at most [`ENDED`] of them.
    ended: std::collections::VecDeque<(String, u64)>,
    /// Bumped on every change, so "the oldest waiting window" is well defined
    /// without a clock.
    tick: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session<W> {
    window: W,
    /// What the session's threads did last, apart from waiting.
    state: AgentState,
    /// The threads with a prompt up, by agent id; the main thread is "".
    /// A session waits while any of them does, whatever the others do in
    /// the meantime.
    waiting: BTreeSet<String>,
    /// The tick the session entered the state it shows.
    since: u64,
    /// The hook time of the latest event applied, when hooks stamp one.
    at: Option<u64>,
    /// The hook time of each thread's own latest event, of the last
    /// [`OVERTAKEN`] and at most [`MAX_THREADS`]; missing from a file saved
    /// by an older version, as is the next one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    threads: BTreeMap<String, u64>,
    /// The hook time of the latest prompt typed: what was asked before it is
    /// over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompted: Option<u64>,
    /// The hook time of the event `state` is from. Only one that sets it
    /// makes an older one too late for it: the end of a subagent does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state_at: Option<u64>,
    /// What the session last said about itself; missing from a file saved
    /// by an older version.
    #[serde(default)]
    detail: Detail,
    /// The agent process it last reported from, when its hook named one;
    /// missing from a file saved by an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process: Option<u32>,
    /// The trigger of a compaction under way on its main thread, from the
    /// `PreCompact` that started it until the main thread's next event; see
    /// [`compacting`]. Missing while none is, and from a file saved by an
    /// older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compacting: Option<String>,
}

/// What a session last reported about itself, for `daifuku status`. Each
/// field keeps the latest event that carried it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    /// The folder it works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Its transcript file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// The tool it ran last, or is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    /// The text of its last notification, such as a permission prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
}

impl Detail {
    /// Keeps what `event` carries, trimmed: the hook pipe takes events from
    /// any process of the user, not only from `daifuku hook`.
    fn note(&mut self, event: &HookEvent) {
        let mut event = event.clone();
        event.trim();
        let keep = |field: &mut Option<String>, value: &Option<String>| {
            if value.is_some() {
                field.clone_from(value);
            }
        };
        keep(&mut self.cwd, &event.cwd);
        keep(&mut self.transcript_path, &event.transcript_path);
        keep(&mut self.last_tool, &event.tool_name);
        if event.hook_event_name == "Notification" {
            keep(&mut self.last_message, &event.message);
        }
    }
}

impl<W> Session<W> {
    /// The state the session shows.
    fn shown(&self) -> AgentState {
        if self.waiting.is_empty() {
            self.state
        } else {
            AgentState::Waiting
        }
    }

    /// Whether another event overtook `event`: it was sent before the latest
    /// one applied.
    fn has_overtaken(&self, event: &HookEvent) -> bool {
        event
            .daifuku_at
            .is_some_and(|at| self.at.is_some_and(|last| at < last))
    }

    /// Whether `event` is old news. Hooks run beside each other, so another
    /// thread's report can overtake one: that one still says what its own
    /// thread asks or no longer asks. A notification names no thread, so one
    /// that was overtaken may be of a question answered by now.
    fn is_late(&self, event: &HookEvent) -> bool {
        let (Some(at), Some(last)) = (event.daifuku_at, self.at) else {
            return false;
        };
        let thread = event.agent_id.as_deref().unwrap_or_default();
        at < last
            && (event.hook_event_name == "Notification"
                || last - at > OVERTAKEN
                || self.prompted.is_some_and(|p| at < p)
                || self.threads.get(thread).is_some_and(|&own| at < own))
    }

    /// Notes when `event` was sent.
    fn stamp(&mut self, event: &HookEvent) {
        let Some(at) = event.daifuku_at else {
            return;
        };
        let last = self.at.map_or(at, |last| last.max(at));
        self.at = Some(last);
        if event.hook_event_name == "Notification" {
            return;
        }
        if event.hook_event_name == "UserPromptSubmit" && event.agent_id.is_none() {
            self.prompted = self.prompted.max(Some(at));
        }
        self.threads
            .retain(|_, own| last.saturating_sub(*own) <= OVERTAKEN);
        let thread = event.agent_id.clone().unwrap_or_default();
        if self.threads.len() < MAX_THREADS || self.threads.contains_key(&thread) {
            let own = self.threads.entry(thread).or_insert(at);
            *own = at.max(*own);
        }
    }
}

/// What a main-thread `event` leaves as the session's compaction mark: the
/// trigger of the compaction a `PreCompact` starts, empty when it names none
/// or one longer than any agent's, and `None` for every other event, since
/// the next one after a compaction says it is over. A compaction shows as
/// working, so the saved state keeps the mark for a tool that reads the file
/// and wants to tell the two apart.
fn compacting(event: &HookEvent) -> Option<String> {
    (event.hook_event_name == "PreCompact").then(|| {
        event
            .trigger
            .clone()
            .filter(|t| t.len() <= MAX_TRIGGER)
            .unwrap_or_default()
    })
}

/// The longest compaction trigger the saved state keeps, in bytes. The
/// agents send `auto` or `manual`.
const MAX_TRIGGER: usize = 128;

/// How far behind a session's latest event one of another thread can be and
/// still count, in hook time: a minute. A hook runs for ten seconds at most.
const OVERTAKEN: u64 = 600_000_000;

/// The most threads of a session whose latest event is remembered.
const MAX_THREADS: usize = 64;

/// How many ended sessions [`Agents`] remembers to turn away their late
/// events.
const ENDED: usize = 256;

/// The longest session or subagent id [`Agents`] takes, in bytes. Far
/// longer than any agent's (Claude Code and Codex use 36-character UUIDs,
/// the demo `demo-<n>`).
const MAX_SESSION_ID: usize = 128;

/// The most threads one session can have waiting at once. Far more than
/// subagents run at a time; with [`MAX_SESSION_ID`] it bounds what made-up
/// events can make one tracked session cost to a few kilobytes.
const MAX_WAITING: usize = 32;

/// The longest folder or transcript path [`HookEvent::trim`] keeps, in
/// bytes. Far longer than any folder an agent works in; with
/// [`MAX_MESSAGE`] it keeps what a session's details cost to about ten
/// kilobytes.
pub const MAX_PATH_LEN: usize = 4096;

/// How much of a notification's text [`HookEvent::trim`] keeps, in bytes.
/// A permission prompt names the tool and its command in a line or two.
pub const MAX_MESSAGE: usize = 1024;

impl<W: Ord + Copy> Default for Agents<W> {
    fn default() -> Self {
        Self {
            sessions: BTreeMap::new(),
            ended: std::collections::VecDeque::new(),
            tick: 0,
        }
    }
}

impl<W: Ord + Copy> Agents<W> {
    /// No sessions yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one hook event from a session running in `window`, and says
    /// whether any window's state changed as a result. An event with a
    /// session or subagent id longer than any agent's is dropped.
    pub fn apply(&mut self, window: W, event: &HookEvent) -> bool {
        self.apply_from(window, None, event)
    }

    /// [`Agents::apply`] for an event from agent process `process`, when the
    /// hook named it. An agent runs one session at a time: a session it
    /// starts or resumes, as `/resume` does, replaces every other session it
    /// reported, which may never send its own end.
    pub fn apply_from(&mut self, window: W, process: Option<u32>, event: &HookEvent) -> bool {
        let too_long = event.session_id.len() > MAX_SESSION_ID
            || event
                .agent_id
                .as_ref()
                .is_some_and(|a| a.len() > MAX_SESSION_ID);
        if too_long || self.is_late(event) {
            return false;
        }
        let before = self.window_state(window);
        let moved_from = self.sessions.get(&event.session_id).map(|s| s.window);
        let mut replaced = false;
        match event.transition() {
            Transition::Ignore => return false,
            Transition::End => {
                let last = self.sessions.remove(&event.session_id);
                if let Some(at) = event.daifuku_at.max(last.and_then(|s| s.at)) {
                    if self.ended.len() == ENDED {
                        self.ended.pop_front();
                    }
                    self.ended.push_back((event.session_id.clone(), at));
                }
            }
            Transition::ThreadEnd => {
                let (Some(id), Some(s)) =
                    (&event.agent_id, self.sessions.get_mut(&event.session_id))
                else {
                    return false;
                };
                let shown = s.shown();
                s.waiting.remove(id);
                s.stamp(event);
                s.detail.note(event);
                if s.shown() != shown {
                    self.tick += 1;
                    s.since = self.tick;
                }
            }
            Transition::Idle => {
                let Some(s) = self.sessions.get_mut(&event.session_id) else {
                    return false;
                };
                let shown = s.shown();
                s.waiting.remove("");
                if s.state == AgentState::Working {
                    s.state = AgentState::Done;
                }
                s.state_at = s.state_at.max(event.daifuku_at);
                s.stamp(event);
                s.detail.note(event);
                if s.shown() != shown {
                    self.tick += 1;
                    s.since = self.tick;
                }
            }
            Transition::To(state) => {
                self.tick += 1;
                let tick = self.tick;
                let entry = self
                    .sessions
                    .entry(event.session_id.clone())
                    .or_insert(Session {
                        window,
                        state: AgentState::Working,
                        waiting: BTreeSet::new(),
                        since: tick,
                        at: None,
                        threads: BTreeMap::new(),
                        prompted: None,
                        state_at: None,
                        detail: Detail::default(),
                        process: None,
                        compacting: None,
                    });
                let shown = entry.shown();
                let overtaken = entry.has_overtaken(event);
                let thread = event.agent_id.clone().unwrap_or_default();
                if state == AgentState::Waiting {
                    // A notification names no thread: it is the reminder of a
                    // prompt already counted, or the only sign of one.
                    let counted =
                        event.hook_event_name == "Notification" && !entry.waiting.is_empty();
                    if !counted && entry.waiting.len() < MAX_WAITING {
                        entry.waiting.insert(thread);
                    }
                } else {
                    entry.waiting.remove(&thread);
                    // A prompt typed on the main thread means none is up.
                    if thread.is_empty() && event.hook_event_name == "UserPromptSubmit" {
                        // Overtaken, it leaves what was asked after it.
                        let threads = &entry.threads;
                        entry
                            .waiting
                            .retain(|t| overtaken && threads.get(t).copied() > event.daifuku_at);
                    }
                    if event.daifuku_at.is_none() || event.daifuku_at >= entry.state_at {
                        entry.state = state;
                        entry.state_at = event.daifuku_at.or(entry.state_at);
                    }
                }
                if !overtaken {
                    entry.window = window;
                    entry.detail.note(event);
                    entry.process = process.or(entry.process);
                }
                if entry.shown() != shown || moved_from.is_some_and(|w| w != entry.window) {
                    entry.since = tick;
                }
                entry.stamp(event);
                if let Some(pid) = process.filter(|_| !overtaken)
                    && event.hook_event_name == "SessionStart"
                {
                    let count = self.sessions.len();
                    self.sessions
                        .retain(|id, s| *id == event.session_id || s.process != Some(pid));
                    replaced = self.sessions.len() != count;
                }
            }
        }
        // Only the main thread compacts; a subagent goes on beside it.
        if event.agent_id.is_none()
            && let Some(s) = self.sessions.get_mut(&event.session_id)
        {
            s.compacting = compacting(event);
        }
        let changed_here = self.window_state(window) != before;
        // A session that reports from a new window (a tab dragged out into a
        // window of its own) also changes the window it left.
        let changed_there = moved_from.is_some_and(|w| w != window);
        changed_here || changed_there || replaced
    }

    /// Whether an event was sent before one already applied for its session,
    /// or before its session ended: it arrived late and is old news. One that
    /// only another thread's overtook is not.
    #[must_use]
    pub fn is_late(&self, event: &HookEvent) -> bool {
        let Some(at) = event.daifuku_at else {
            return false;
        };
        match self.sessions.get(&event.session_id) {
            Some(s) => s.is_late(event),
            // Everywhere else the later to arrive wins at the same time; here it would bring an ended session back.
            None => self
                .ended
                .iter()
                .any(|(id, end)| *id == event.session_id && at <= *end),
        }
    }

    /// Forgets every session in a window that no longer exists. Windows reuse
    /// handles, so a closed window's sessions must go the moment it dies or a
    /// new, unrelated window inherits its colour.
    pub fn forget_window(&mut self, window: W) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|_, s| s.window != window);
        self.sessions.len() != before
    }

    /// A session that just stopped was handed a task, so it works on. Says
    /// whether that changed what it shows.
    pub fn goes_on(&mut self, session_id: &str) -> bool {
        let Some(s) = self.sessions.get_mut(session_id) else {
            return false;
        };
        if s.shown() != AgentState::Done {
            return false;
        }
        self.tick += 1;
        s.state = AgentState::Working;
        s.since = self.tick;
        true
    }

    /// Forgets one session that may still report again, as one whose place
    /// another took. Says whether it was known.
    pub fn forget_session(&mut self, session_id: &str) -> bool {
        self.sessions.remove(session_id).is_some()
    }

    /// Forgets one session whose agent's process had ended by hook time
    /// `at`, as an end it sent would, so a late event of it does not bring
    /// it back. Says whether it was known.
    pub fn end_session(&mut self, session_id: &str, at: u64) -> bool {
        if self.sessions.remove(session_id).is_none() {
            return false;
        }
        if self.ended.len() == ENDED {
            self.ended.pop_front();
        }
        self.ended.push_back((session_id.to_owned(), at));
        true
    }

    /// The state a window shows: the most urgent of its sessions, or `None`
    /// when no agent has ever reported from it.
    #[must_use]
    pub fn window_state(&self, window: W) -> Option<AgentState> {
        self.sessions
            .values()
            .filter(|s| s.window == window)
            .map(Session::shown)
            .max()
    }

    /// The state a session shows, or `None` when it is not known.
    #[must_use]
    pub fn session_state(&self, session_id: &str) -> Option<AgentState> {
        self.sessions.get(session_id).map(Session::shown)
    }

    /// The window a session runs in, or `None` when it is not known.
    #[must_use]
    pub fn session_window(&self, session_id: &str) -> Option<W> {
        self.sessions.get(session_id).map(|s| s.window)
    }

    /// What a session last said about itself, or `None` when it is not
    /// known.
    #[must_use]
    pub fn session_detail(&self, session_id: &str) -> Option<&Detail> {
        self.sessions.get(session_id).map(|s| &s.detail)
    }

    /// Every session, the window it runs in and the state it shows, so a
    /// window with several tabs can be told apart by tab.
    pub fn sessions(&self) -> impl Iterator<Item = (&str, W, AgentState)> {
        self.sessions
            .iter()
            .map(|(id, s)| (id.as_str(), s.window, s.shown()))
    }

    /// Of the sessions in `window` that show `state`, the one that entered
    /// it last, so a session left behind in a terminal never stands in for
    /// the one running there now.
    #[must_use]
    pub fn latest_in(&self, window: W, state: AgentState) -> Option<&str> {
        self.sessions
            .iter()
            .filter(|(_, s)| s.window == window && s.shown() == state)
            .max_by_key(|(_, s)| s.since)
            .map(|(id, _)| id.as_str())
    }

    /// Every window with at least one session, and the state it shows.
    #[must_use]
    pub fn windows(&self) -> BTreeMap<W, AgentState> {
        let mut out: BTreeMap<W, AgentState> = BTreeMap::new();
        for s in self.sessions.values() {
            out.entry(s.window)
                .and_modify(|e| *e = (*e).max(s.shown()))
                .or_insert(s.shown());
        }
        out
    }

    /// The windows that need you, the one that has waited longest first:
    /// waiting before failed, and within each, oldest first.
    #[must_use]
    pub fn needs_you(&self) -> Vec<W> {
        let mut hits: Vec<(AgentState, u64, W)> = Vec::new();
        for (window, state) in self.windows() {
            if matches!(state, AgentState::Waiting | AgentState::Failed) {
                let since = self
                    .sessions
                    .values()
                    .filter(|s| s.window == window && s.shown() == state)
                    .map(|s| s.since)
                    .min()
                    .unwrap_or(0);
                hits.push((state, since, window));
            }
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        hits.into_iter().map(|(_, _, w)| w).collect()
    }

    /// How many sessions are known.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Whether no session is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Whether a session with this id is known.
    #[must_use]
    pub fn knows(&self, session_id: &str) -> bool {
        self.sessions.contains_key(session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_makes_it_not_empty() {
        let mut a = Agents::new();
        assert!(a.is_empty());
        a.apply(1, &ev("a", "PreToolUse"));
        assert!(!a.is_empty());
    }

    #[test]
    fn waiting_again_goes_to_the_back_of_the_queue() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "PermissionRequest"));
        a.apply(2, &ev("b", "PermissionRequest"));
        a.apply(1, &ev("a", "PostToolUse"));
        a.apply(1, &ev("a", "PermissionRequest"));
        assert_eq!(a.needs_you(), vec![2, 1]);
    }

    #[test]
    fn a_session_that_moves_window_starts_waiting_anew() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "PermissionRequest"));
        a.apply(2, &ev("b", "PermissionRequest"));
        a.apply(3, &ev("a", "PermissionRequest"));
        assert_eq!(a.needs_you(), vec![2, 3]);
    }

    #[test]
    fn leaving_a_window_is_a_change_even_where_it_lands_looks_the_same() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PermissionRequest"));
        a.apply(2, &ev("t", "PermissionRequest"));
        assert!(
            a.apply(2, &ev("s", "PermissionRequest")),
            "window 1 lost its session"
        );
        assert_eq!(a.window_state(1), None);
    }

    #[test]
    fn a_windows_wait_is_timed_from_its_waiting_sessions_only() {
        let mut a = Agents::new();
        a.apply(1, &ev("old-failure", "StopFailure"));
        a.apply(2, &ev("c", "PermissionRequest"));
        a.apply(1, &ev("b", "PermissionRequest"));
        // Window 1 has waited since after window 2 did; its older failure
        // does not count towards how long it has been waiting.
        assert_eq!(a.needs_you(), vec![2, 1]);
    }

    #[test]
    fn len_counts_sessions() {
        let mut a = Agents::new();
        assert_eq!(a.len(), 0);
        a.apply(1, &ev("a", "PreToolUse"));
        a.apply(1, &ev("b", "PreToolUse"));
        a.apply(2, &ev("c", "PreToolUse"));
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn knows_only_sessions_that_are_live() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "PreToolUse"));
        assert!(a.knows("a"));
        assert!(!a.knows("b"));
        a.apply(1, &ev("a", "SessionEnd"));
        assert!(!a.knows("a"));
    }

    fn start(session: &str, source: &str) -> HookEvent {
        HookEvent {
            source: Some(source.into()),
            ..ev(session, "SessionStart")
        }
    }

    #[test]
    fn a_session_its_agent_starts_or_resumes_replaces_the_one_it_ran() {
        let mut a = Agents::new();
        a.apply_from(1, Some(40), &start("before", "startup"));
        a.apply_from(1, Some(41), &start("tab", "startup"));
        a.apply_from(1, Some(40), &ev("before", "Stop"));
        assert!(
            a.apply_from(1, Some(40), &start("resumed", "resume")),
            "a session left the window"
        );
        assert!(!a.knows("before"), "its agent runs another session now");
        assert!(a.knows("tab"), "another tab's agent runs on");
        assert!(a.knows("resumed"));
        assert_eq!(a.session_window("resumed"), Some(1));
    }

    #[test]
    fn only_a_start_from_the_same_agent_replaces_a_session() {
        let mut a = Agents::new();
        a.apply_from(1, Some(40), &start("before", "startup"));
        a.apply_from(1, Some(40), &ev("other", "PreToolUse"));
        a.apply_from(1, None, &start("unnamed", "startup"));
        a.apply(1, &start("old-hook", "startup"));
        a.apply_from(1, Some(40), &start("before", "compact"));
        for session in ["before", "other", "unnamed", "old-hook"] {
            assert!(a.knows(session), "{session}");
        }
    }

    fn ev(session: &str, name: &str) -> HookEvent {
        HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        }
    }

    fn at(event: HookEvent, at: u64) -> HookEvent {
        HookEvent {
            daifuku_at: Some(at),
            ..event
        }
    }

    fn sub(session: &str, name: &str, agent: &str) -> HookEvent {
        HookEvent {
            agent_id: Some(agent.into()),
            ..ev(session, name)
        }
    }

    #[test]
    fn a_subagent_waiting_stays_waiting_while_another_thread_works() {
        let mut a = Agents::new();
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        assert!(!a.apply(1, &sub("s", "PreToolUse", "B")));
        assert!(!a.apply(1, &ev("s", "PostToolUse")));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
        assert_eq!(a.needs_you(), vec![1]);
        // The thread that asked carries on: it was approved.
        a.apply(1, &sub("s", "PostToolUse", "A"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn a_subagent_that_ends_takes_its_question_with_it() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "UserPromptSubmit"));
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        assert!(a.apply(1, &sub("s", "SubagentStop", "A")));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        // A stop without a subagent says nothing.
        assert!(!a.apply(1, &ev("s", "SubagentStop")));
    }

    #[test]
    fn a_new_prompt_means_no_question_is_still_up() {
        let mut a = Agents::new();
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        a.apply(1, &ev("s", "PermissionRequest"));
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn a_reminder_counts_only_when_nothing_is_waiting_yet() {
        let mut a = Agents::new();
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        a.apply(1, &note("s", "permission_prompt"));
        a.apply(1, &sub("s", "PostToolUse", "A"));
        assert_eq!(
            a.window_state(1),
            Some(AgentState::Working),
            "the reminder was A's"
        );
        a.apply(1, &note("s", "permission_prompt"));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn a_late_event_does_not_undo_a_newer_one() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(ev("s", "Stop"), 30));
        // The tool hook, started before the stop, finishes after it.
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 20)));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
        // Unstamped events, from an older hook, are applied as they come.
        a.apply(1, &ev("s", "PostToolUse"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn a_late_event_does_not_bring_an_ended_session_back() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(ev("s", "SessionEnd"), 30));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 20)));
        assert_eq!(a.window_state(1), None);
        // A session that starts again later is a new one.
        a.apply(1, &at(ev("s", "SessionStart"), 40));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn every_ended_session_turns_its_late_events_away() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "SessionEnd"), 30));
        a.apply(1, &at(ev("t", "SessionEnd"), 40));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 20)));
        assert!(!a.apply(1, &at(ev("t", "PostToolUse"), 20)));
        assert!(a.is_empty());
    }

    #[test]
    fn an_event_stamped_with_the_same_time_as_the_last_is_not_late() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        assert!(a.apply(1, &at(ev("s", "PermissionRequest"), 10)));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn a_reminder_stamped_with_the_same_time_as_the_last_event_counts() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        assert!(a.apply(1, &at(note("s", "permission_prompt"), 10)));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn a_stop_stamped_with_the_same_time_as_the_last_tool_counts() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PostToolUse"), 10));
        assert!(a.apply(1, &at(ev("s", "Stop"), 10)));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn an_event_stamped_with_the_same_time_as_the_end_does_not_bring_the_session_back() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(ev("s", "SessionEnd"), 30));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 30)));
        assert!(a.is_empty());
    }

    #[test]
    fn an_event_stamped_with_the_same_time_as_the_last_moves_its_session() {
        let tool = |name: &str| HookEvent {
            tool_name: Some(name.into()),
            ..at(ev("s", "PreToolUse"), 10)
        };
        let mut a = Agents::new();
        a.apply(1, &tool("Edit"));
        a.apply(2, &tool("Bash"));
        assert_eq!(a.session_window("s"), Some(2));
        let detail = a.session_detail("s").unwrap();
        assert_eq!(detail.last_tool.as_deref(), Some("Bash"));
    }

    #[test]
    fn a_question_overtaken_by_another_thread_is_still_asked() {
        // By another subagent, with a main thread that waits for both, and by
        // one in the background while the main thread asks.
        for (asks, other) in [("A", "B"), ("", "B")] {
            let from = |agent: &str, name: &str| match agent {
                "" => ev("s", name),
                agent => sub("s", name, agent),
            };
            let mut a = Agents::new();
            a.apply(1, &at(ev("s", "PreToolUse"), 10));
            a.apply(1, &at(from(other, "PreToolUse"), 30));
            assert!(a.apply(1, &at(from(asks, "PermissionRequest"), 20)));
            assert_eq!(a.window_state(1), Some(AgentState::Waiting));
            // Claude Code's own reminder of it is no second question.
            a.apply(1, &at(note("s", "permission_prompt"), 40));
            // The answer is overtaken as well.
            a.apply(1, &at(from(other, "PostToolUse"), 60));
            assert!(a.apply(1, &at(from(asks, "PostToolUse"), 50)));
            assert_eq!(a.window_state(1), Some(AgentState::Working));
        }
    }

    #[test]
    fn an_overtaken_question_as_old_as_its_threads_last_event_is_still_asked() {
        let mut a = Agents::new();
        a.apply(1, &at(sub("s", "PreToolUse", "A"), 20));
        a.apply(1, &at(sub("s", "PreToolUse", "B"), 30));
        assert!(a.apply(1, &at(sub("s", "PermissionRequest", "A"), 20)));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn an_overtaken_question_can_be_a_minute_old_and_no_older() {
        for (behind, shown) in [
            (OVERTAKEN, AgentState::Waiting),
            (OVERTAKEN + 1, AgentState::Working),
        ] {
            let mut a = Agents::new();
            a.apply(1, &at(ev("s", "PreToolUse"), 50 + behind));
            a.apply(1, &at(sub("s", "PermissionRequest", "A"), 50));
            assert_eq!(a.window_state(1), Some(shown), "{behind} behind");
        }
    }

    #[test]
    fn an_overtaken_event_changes_no_more_than_its_own_question() {
        let mut a = Agents::new();
        a.apply(1, &at(sub("s", "PostToolUse", "A"), 20));
        a.apply(1, &at(ev("s", "Stop"), 30));
        // Old news of a thread that went on since, or ended.
        assert!(!a.apply(1, &at(sub("s", "PermissionRequest", "A"), 15)));
        a.apply(1, &at(sub("s", "SubagentStop", "B"), 31));
        assert!(!a.apply(1, &at(sub("s", "PermissionRequest", "B"), 25)));
        // A tool of a subagent does not undo the stop.
        assert!(!a.apply(1, &at(sub("s", "PreToolUse", "C"), 28)));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
        // A reminder may be of a question that is answered by now.
        assert!(!a.apply(1, &at(note("s", "permission_prompt"), 29)));
        // Whatever was asked before a prompt is over with it.
        a.apply(1, &at(ev("s", "UserPromptSubmit"), 50));
        assert!(!a.apply(1, &at(sub("s", "PermissionRequest", "D"), 45)));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        // A minute behind is no overtaking.
        let long = 50 + OVERTAKEN + 1;
        a.apply(1, &at(ev("s", "PreToolUse"), long));
        assert!(!a.apply(1, &at(sub("s", "PermissionRequest", "D"), 50)));
    }

    #[test]
    fn a_reminder_that_was_overtaken_asks_nothing_and_holds_nobody_back() {
        // The answer to A's question came in before the reminder of it.
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(sub("s", "PermissionRequest", "A"), 20));
        a.apply(1, &at(sub("s", "PostToolUse", "A"), 40));
        assert!(!a.apply(1, &at(note("s", "permission_prompt"), 30)));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        // The main thread's own answer came in after the reminder.
        a.apply(1, &at(ev("s", "PermissionRequest"), 50));
        a.apply(1, &at(note("s", "permission_prompt"), 70));
        assert!(a.apply(1, &at(ev("s", "PostToolUse"), 60)));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn an_overtaken_event_moves_no_session_and_names_no_older_tool() {
        let tool = |event: HookEvent, name: &str| HookEvent {
            tool_name: Some(name.into()),
            ..event
        };
        let mut a = Agents::new();
        a.apply(2, &at(tool(ev("s", "PreToolUse"), "Edit"), 30));
        a.apply(1, &at(tool(sub("s", "PermissionRequest", "A"), "Bash"), 20));
        assert_eq!(a.session_window("s"), Some(2));
        let detail = a.session_detail("s").unwrap();
        assert_eq!(detail.last_tool.as_deref(), Some("Edit"));
        assert_eq!(a.window_state(2), Some(AgentState::Waiting));
    }

    #[test]
    fn a_session_remembers_no_more_threads_than_run_at_once() {
        let mut a = Agents::new();
        for i in 0..(MAX_THREADS as u64 * 2) {
            a.apply(1, &at(sub("s", "PreToolUse", &i.to_string()), 10 + i));
        }
        assert_eq!(a.sessions["s"].threads.len(), MAX_THREADS);
        a.apply(1, &at(ev("s", "PreToolUse"), 1000 + OVERTAKEN));
        assert_eq!(a.sessions["s"].threads.len(), 1, "the others are long done");
    }

    #[test]
    fn a_subagents_end_overtakes_no_stop_and_no_prompt() {
        for (name, then, shown) in [
            ("UserPromptSubmit", "Stop", AgentState::Done),
            ("Stop", "UserPromptSubmit", AgentState::Working),
        ] {
            let mut a = Agents::new();
            a.apply(1, &at(ev("s", name), 10));
            a.apply(1, &at(sub("s", "SubagentStop", "A"), 30));
            a.apply(1, &at(ev("s", then), 20));
            assert_eq!(a.window_state(1), Some(shown), "{then}");
        }
    }

    #[test]
    fn a_prompt_that_was_overtaken_leaves_what_was_asked_after_it() {
        let mut a = Agents::new();
        a.apply(1, &at(sub("s", "PermissionRequest", "A"), 10));
        a.apply(1, &at(sub("s", "PermissionRequest", "B"), 30));
        a.apply(1, &at(ev("s", "UserPromptSubmit"), 20));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
        a.apply(1, &at(sub("s", "PostToolUse", "B"), 40));
        assert_eq!(a.window_state(1), Some(AgentState::Working), "A's is over");
    }

    #[test]
    fn of_a_prompt_and_a_question_of_the_same_time_the_later_to_arrive_counts() {
        for (first, then, shown) in [
            (
                ev("s", "UserPromptSubmit"),
                sub("s", "PermissionRequest", "A"),
                AgentState::Waiting,
            ),
            (
                sub("s", "PermissionRequest", "A"),
                ev("s", "UserPromptSubmit"),
                AgentState::Working,
            ),
        ] {
            let mut a = Agents::new();
            a.apply(1, &at(first, 20));
            a.apply(1, &at(sub("s", "PreToolUse", "B"), 30));
            a.apply(1, &at(then, 20));
            assert_eq!(a.window_state(1), Some(shown));
        }
    }

    #[test]
    fn a_tool_from_before_the_idle_reminder_does_not_undo_it() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(note("s", "idle_prompt"), 30));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 20)));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn a_session_whose_end_a_subagent_overtakes_is_over() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        a.apply(1, &at(sub("s", "PostToolUse", "A"), 30));
        assert!(a.apply(1, &at(ev("s", "SessionEnd"), 20)));
        assert!(!a.apply(1, &at(sub("s", "PostToolUse", "A"), 25)));
        assert!(a.is_empty());
    }

    #[test]
    fn a_session_that_was_handed_a_task_works_on() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "Stop"));
        assert!(a.goes_on("s"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        assert!(!a.goes_on("s"));
        assert!(!a.goes_on("t"));
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        assert!(!a.goes_on("s"), "a question stays");
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn a_session_that_was_handed_a_task_is_the_latest_to_work() {
        // The names stay in this order: at the same number the last by name would win.
        let mut a = Agents::new();
        a.apply(1, &ev("a", "Stop"));
        a.apply(1, &ev("b", "PreToolUse"));
        assert_eq!(a.latest_in(1, AgentState::Working), Some("b"));
        assert!(a.goes_on("a"));
        assert_eq!(a.latest_in(1, AgentState::Working), Some("a"));
    }

    #[test]
    fn forgetting_a_session_says_whether_it_was_known() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PreToolUse"));
        assert!(!a.forget_session("t"));
        assert!(a.forget_session("s"));
        assert!(!a.knows("s"));
        assert!(!a.forget_session("s"));
    }

    #[test]
    fn a_session_whose_process_ended_turns_its_late_events_away() {
        let mut a = Agents::new();
        a.apply(1, &at(ev("s", "PreToolUse"), 10));
        // Its process was gone by 30; the hook it started at 20 comes after.
        assert!(a.end_session("s", 30));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 20)));
        assert!(!a.apply(1, &at(ev("s", "PostToolUse"), 30)));
        assert!(a.is_empty());
        assert!(!a.end_session("s", 40));
        // Resumed in a new process, it is back.
        a.apply(1, &at(ev("s", "SessionStart"), 50));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn a_failure_left_when_a_subagent_ends_its_question_counts_from_then() {
        let mut a = Agents::new();
        a.apply(1, &sub("s", "PermissionRequest", "A"));
        a.apply(1, &ev("s", "StopFailure"));
        a.apply(2, &ev("t", "StopFailure"));
        a.apply(1, &sub("s", "SubagentStop", "A"));
        assert_eq!(a.window_state(1), Some(AgentState::Failed));
        assert_eq!(a.needs_you(), vec![2, 1]);
    }

    #[test]
    fn a_failure_left_when_the_prompt_goes_idle_counts_from_then() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "StopFailure"));
        a.apply(1, &ev("s", "PermissionRequest"));
        a.apply(2, &ev("t", "StopFailure"));
        a.apply(1, &note("s", "idle_prompt"));
        assert_eq!(a.window_state(1), Some(AgentState::Failed));
        assert_eq!(a.needs_you(), vec![2, 1]);
    }

    #[test]
    fn made_up_subagents_cannot_grow_a_session_without_end() {
        let mut a = Agents::new();
        let long = "x".repeat(MAX_SESSION_ID + 1);
        assert!(!a.apply(1, &sub("s", "PermissionRequest", &long)));
        let longest = "x".repeat(MAX_SESSION_ID);
        assert!(a.apply(1, &sub("s", "PermissionRequest", &longest)));
        a.apply(1, &sub("s", "SubagentStop", &longest));
        for i in 0..(MAX_WAITING * 4) {
            a.apply(1, &sub("s", "PermissionRequest", &i.to_string()));
        }
        assert_eq!(a.sessions["s"].waiting.len(), MAX_WAITING);
    }

    #[test]
    fn a_session_id_no_agent_would_send_is_turned_away() {
        let long = "x".repeat(MAX_SESSION_ID + 1);
        let mut a = Agents::new();
        assert!(!a.apply(1, &ev(&long, "PermissionRequest")));
        assert!(a.is_empty());
        a.apply(1, &at(ev(&long, "SessionEnd"), 10));
        assert!(a.ended.is_empty());
        let longest = "x".repeat(MAX_SESSION_ID);
        assert!(a.apply(1, &ev(&longest, "PermissionRequest")));
    }

    #[test]
    fn the_latest_session_in_a_state_stands_for_its_window() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "Stop"));
        a.apply(1, &ev("z", "UserPromptSubmit"));
        assert_eq!(a.latest_in(1, AgentState::Working), Some("z"));
        a.apply(1, &ev("z", "Stop"));
        a.apply(2, &ev("m", "Stop"));
        assert_eq!(a.latest_in(1, AgentState::Done), Some("z"));
        a.apply(1, &ev("a", "UserPromptSubmit"));
        a.apply(1, &ev("a", "Stop"));
        assert_eq!(a.latest_in(1, AgentState::Done), Some("a"));
        assert_eq!(a.latest_in(1, AgentState::Waiting), None);
        assert_eq!(a.latest_in(3, AgentState::Done), None);
    }

    #[test]
    fn a_rate_limit_that_resumes_by_itself_is_working_again() {
        assert_eq!(
            note("s", "quota_auto_resume_fired").transition(),
            Transition::To(AgentState::Working)
        );
    }

    fn note(session: &str, kind: &str) -> HookEvent {
        HookEvent {
            notification_type: Some(kind.into()),
            ..ev(session, "Notification")
        }
    }

    #[test]
    fn parses_real_hook_input_and_ignores_unknown_fields() {
        let input = r#"{"session_id":"abc","prompt_id":"p","hook_event_name":"Notification",
            "cwd":"C:\\x","transcript_path":"t","permission_mode":"default",
            "notification_type":"permission_prompt","message":"Claude needs your permission"}"#;
        let e = HookEvent::from_hook_input(input.as_bytes()).unwrap();
        assert_eq!(e.session_id, "abc");
        assert_eq!(e.transition(), Transition::To(AgentState::Waiting));
        assert_eq!(e.cwd.as_deref(), Some("C:\\x"));
        assert_eq!(e.transcript_path.as_deref(), Some("t"));
        assert_eq!(e.message.as_deref(), Some("Claude needs your permission"));
    }

    #[test]
    fn a_session_keeps_the_latest_of_each_detail() {
        let mut a = Agents::new();
        a.apply(
            1,
            &HookEvent {
                cwd: Some("C:\\a".into()),
                transcript_path: Some("t".into()),
                tool_name: Some("Bash".into()),
                ..ev("s", "PreToolUse")
            },
        );
        a.apply(
            1,
            &HookEvent {
                message: Some("Claude needs your permission to use Edit".into()),
                ..note("s", "permission_prompt")
            },
        );
        // A message on any other event is not a notification's text.
        a.apply(
            1,
            &HookEvent {
                cwd: Some("C:\\b".into()),
                message: Some("not shown".into()),
                ..sub("s", "PostToolUse", "A")
            },
        );
        let d = a.session_detail("s").unwrap();
        assert_eq!(d.cwd.as_deref(), Some("C:\\b"));
        assert_eq!(d.transcript_path.as_deref(), Some("t"));
        assert_eq!(d.last_tool.as_deref(), Some("Bash"));
        assert_eq!(
            d.last_message.as_deref(),
            Some("Claude needs your permission to use Edit")
        );
        assert_eq!(a.session_detail("other"), None);
    }

    #[test]
    fn details_no_agent_would_send_are_cut_or_dropped() {
        let mut a = Agents::new();
        let message = "x".repeat(MAX_MESSAGE + 1);
        a.apply(
            1,
            &HookEvent {
                cwd: Some("x".repeat(MAX_PATH_LEN + 1)),
                transcript_path: Some("x".repeat(MAX_PATH_LEN)),
                tool_name: Some("x".repeat(MAX_SESSION_ID + 1)),
                message: Some(message),
                ..note("s", "permission_prompt")
            },
        );
        let d = a.session_detail("s").unwrap();
        assert_eq!(d.cwd, None);
        assert_eq!(
            d.transcript_path.as_ref().map(String::len),
            Some(MAX_PATH_LEN)
        );
        assert_eq!(d.last_tool, None);
        assert_eq!(d.last_message, Some("x".repeat(MAX_MESSAGE)));
    }

    #[test]
    fn a_message_cut_inside_a_character_ends_before_it() {
        // On its own thread, so a cut that never ends fails instead of hanging the run.
        let (sent, cut) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut e = HookEvent {
                message: Some(format!("{}€", "x".repeat(MAX_MESSAGE - 2))),
                ..note("s", "permission_prompt")
            };
            e.trim();
            let _ = sent.send(e.message);
        });
        let message = cut
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the cut ends");
        assert_eq!(message, Some("x".repeat(MAX_MESSAGE - 2)));
    }

    #[test]
    fn details_at_their_limits_are_kept_whole() {
        let mut e = HookEvent {
            cwd: Some("x".repeat(MAX_PATH_LEN)),
            tool_name: Some("x".repeat(MAX_SESSION_ID)),
            message: Some("x".repeat(MAX_MESSAGE)),
            ..note("s", "permission_prompt")
        };
        let whole = e.clone();
        e.trim();
        assert_eq!(e, whole);
    }

    #[test]
    fn sessions_saved_without_details_still_load() {
        let mut a = Agents::new();
        a.apply(1_u64, &ev("s", "PermissionRequest"));
        let mut saved = serde_json::to_value(&a).unwrap();
        saved["sessions"]["s"]
            .as_object_mut()
            .unwrap()
            .remove("detail");
        let back: Agents<u64> = serde_json::from_value(saved).unwrap();
        assert_eq!(back.window_state(1), Some(AgentState::Waiting));
        assert_eq!(back.session_detail("s"), Some(&Detail::default()));
    }

    #[test]
    fn reads_a_tool_event_that_carries_a_whole_file() {
        // An edit of a large file, its content more than a few megabytes.
        let content = "x".repeat(4 * 1024 * 1024);
        let input = format!(
            r#"{{"session_id":"abc","hook_event_name":"PermissionRequest",
            "tool_name":"Write","tool_input":{{"file_path":"C:\\x.json","content":"{content}"}}}}"#
        );
        let e = HookEvent::from_hook_input(input.as_bytes()).unwrap();
        assert_eq!(e.transition(), Transition::To(AgentState::Waiting));
    }

    #[test]
    fn input_without_a_session_is_rejected() {
        let missing = r#"{"hook_event_name":"Stop"}"#;
        assert!(HookEvent::from_hook_input(missing.as_bytes()).is_err());
        assert!(HookEvent::from_hook_input("not json".as_bytes()).is_err());
        // An event cut off part way is no event.
        let cut = r#"{"session_id":"abc","hook_event_name":"Stop","#;
        assert!(HookEvent::from_hook_input(cut.as_bytes()).is_err());
    }

    #[test]
    fn a_turn_goes_working_waiting_working_done() {
        let mut a = Agents::new();
        for (name, want) in [
            ("SessionStart", AgentState::Done),
            ("UserPromptSubmit", AgentState::Working),
            ("PermissionRequest", AgentState::Waiting),
            ("PostToolUse", AgentState::Working),
            ("Stop", AgentState::Done),
        ] {
            a.apply(1, &ev("s", name));
            assert_eq!(a.window_state(1), Some(want), "after {name}");
        }
    }

    fn compacted(name: &str, trigger: &str) -> HookEvent {
        HookEvent {
            trigger: Some(trigger.into()),
            ..ev("s", name)
        }
    }

    fn started(source: &str) -> HookEvent {
        HookEvent {
            source: Some(source.into()),
            ..ev("s", "SessionStart")
        }
    }

    #[test]
    fn a_compaction_in_the_middle_of_a_turn_keeps_it_working() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "UserPromptSubmit"));
        for e in [
            compacted("PreCompact", "auto"),
            compacted("PostCompact", "auto"),
            started("compact"),
        ] {
            a.apply(1, &e);
            let name = &e.hook_event_name;
            assert_eq!(a.window_state(1), Some(AgentState::Working), "{name}");
        }
    }

    #[test]
    fn a_compact_you_ran_ends_done() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "Stop"));
        a.apply(1, &compacted("PreCompact", "manual"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        a.apply(1, &compacted("PostCompact", "manual"));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
        // Codex starts the compacted session just before the next model
        // request, so after the next prompt.
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert!(!a.apply(1, &started("compact")));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        // Any other start is a session at its prompt.
        a.apply(1, &started("resume"));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn the_saved_state_marks_a_compaction_until_the_main_thread_moves_on() {
        let mark = |a: &Agents<u64>| {
            serde_json::to_value(a).unwrap()["sessions"]["s"]
                .get("compacting")
                .cloned()
        };
        let auto = Some(serde_json::json!("auto"));
        let mut a = Agents::new();
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert_eq!(mark(&a), None);
        a.apply(1, &compacted("PreCompact", "auto"));
        assert_eq!(mark(&a), auto);
        // A subagent goes on beside it, and the start after it says nothing.
        a.apply(1, &sub("s", "PreToolUse", "A"));
        a.apply(1, &sub("s", "SubagentStop", "A"));
        a.apply(1, &started("compact"));
        assert_eq!(mark(&a), auto);
        // A restarted daemon takes it back with the rest.
        let back: Agents<u64> = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
        assert_eq!(mark(&back), auto);
        a.apply(1, &compacted("PostCompact", "auto"));
        assert_eq!(mark(&a), None);
        // A PostCompact that never came: the main thread's next event of any
        // kind ends it.
        for next in [
            ev("s", "PreToolUse"),
            ev("s", "Stop"),
            ev("s", "PermissionRequest"),
            note("s", "idle_prompt"),
        ] {
            a.apply(1, &compacted("PreCompact", "manual"));
            assert_eq!(mark(&a), Some(serde_json::json!("manual")));
            a.apply(1, &next);
            let name = &next.hook_event_name;
            assert_eq!(mark(&a), None, "{name}");
        }
        // Only a trigger an agent could send is kept.
        let longest = "m".repeat(MAX_TRIGGER);
        a.apply(1, &compacted("PreCompact", &longest));
        assert_eq!(mark(&a), Some(serde_json::json!(longest)));
        a.apply(1, &compacted("PreCompact", &format!("{longest}m")));
        assert_eq!(mark(&a), Some(serde_json::json!("")));
        a.apply(1, &ev("s", "PreCompact"));
        assert_eq!(mark(&a), Some(serde_json::json!("")));
        // A file without the mark, as an older version saved it, reads.
        a.apply(1, &ev("s", "Stop"));
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("compacting"), "{json}");
        let old: Agents<u64> = serde_json::from_str(&json).unwrap();
        assert_eq!(mark(&old), None);
    }

    #[test]
    fn a_failed_turn_is_failed_until_the_next_prompt() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "UserPromptSubmit"));
        a.apply(1, &ev("s", "StopFailure"));
        assert_eq!(a.window_state(1), Some(AgentState::Failed));
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn a_failing_tool_does_not_fail_the_agent() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PostToolUseFailure"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn only_permission_notifications_mean_waiting() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "Stop"));
        assert!(!a.apply(1, &note("s", "idle_prompt")));
        assert!(!a.apply(1, &note("s", "auth_success")));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
        a.apply(1, &note("s", "permission_prompt"));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
    }

    #[test]
    fn a_turn_you_interrupt_is_done_once_the_prompt_sits_idle() {
        let mut a = Agents::new();
        // Esc in the middle of a turn: Claude Code sends no Stop.
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert!(a.apply(1, &note("s", "idle_prompt")));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
        // Esc, or no, at a permission prompt: nothing says so either.
        a.apply(1, &ev("s", "PreToolUse"));
        a.apply(1, &ev("s", "PermissionRequest"));
        assert!(a.apply(1, &note("s", "idle_prompt")));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn an_idle_prompt_keeps_failures_and_subagent_questions() {
        let mut a = Agents::new();
        a.apply(1, &ev("f", "StopFailure"));
        assert!(!a.apply(1, &note("f", "idle_prompt")));
        assert_eq!(a.window_state(1), Some(AgentState::Failed));
        // A subagent in the background may ask after the main turn is over.
        a.apply(2, &ev("s", "Stop"));
        a.apply(2, &sub("s", "PreToolUse", "A"));
        a.apply(2, &sub("s", "PermissionRequest", "A"));
        assert!(!a.apply(2, &note("s", "idle_prompt")));
        assert_eq!(a.window_state(2), Some(AgentState::Waiting));
        a.apply(2, &sub("s", "SubagentStop", "A"));
        assert_eq!(a.window_state(2), Some(AgentState::Done));
        // A session never seen is not one to start tracking now.
        assert!(!a.apply(3, &note("t", "idle_prompt")));
        assert!(!a.knows("t"));
    }

    #[test]
    fn every_kind_of_question_asked_in_the_window_means_waiting() {
        for kind in ["elicitation_dialog", "elicitation_url_dialog"] {
            let mut a = Agents::new();
            a.apply(1, &ev("s", "PreToolUse"));
            a.apply(1, &note("s", kind));
            assert_eq!(a.window_state(1), Some(AgentState::Waiting), "{kind}");
        }
    }

    #[test]
    fn a_background_session_asking_in_agent_view_is_not_this_windows_question() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "Stop"));
        assert!(!a.apply(1, &note("s", "agent_needs_input")));
        assert_eq!(a.window_state(1), Some(AgentState::Done));
    }

    #[test]
    fn a_codex_question_waits_until_it_is_answered() {
        let asking = |name: &str| HookEvent {
            tool_name: Some("request_user_input".into()),
            ..ev("s", name)
        };
        let mut a = Agents::new();
        a.apply(1, &ev("s", "UserPromptSubmit"));
        assert!(a.apply(1, &asking("PreToolUse")));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
        a.apply(1, &asking("PostToolUse"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        // Any other tool is work.
        let shell = HookEvent {
            tool_name: Some("Bash".into()),
            ..ev("s", "PreToolUse")
        };
        assert_eq!(shell.transition(), Transition::To(AgentState::Working));
    }

    #[test]
    fn an_answered_question_puts_the_agent_back_to_work() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "Elicitation"));
        a.apply(1, &ev("s", "ElicitationResult"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn unknown_events_change_nothing() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PreToolUse"));
        assert!(!a.apply(1, &ev("s", "SomethingFromTheFuture")));
        assert!(!a.apply(1, &ev("s", "FileChanged")));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
    }

    #[test]
    fn a_window_shows_its_most_urgent_tab() {
        let mut a = Agents::new();
        a.apply(1, &ev("tab-a", "PreToolUse"));
        a.apply(1, &ev("tab-b", "Stop"));
        assert_eq!(a.window_state(1), Some(AgentState::Working));
        a.apply(1, &ev("tab-b", "PermissionRequest"));
        assert_eq!(a.window_state(1), Some(AgentState::Waiting));
        // The status and the search for idle agents ask for them all.
        assert_eq!(a.windows().get(&1), Some(&AgentState::Waiting));
    }

    #[test]
    fn a_second_tab_that_starts_waiting_is_seen_by_session() {
        let mut a = Agents::new();
        a.apply(1, &ev("tab-a", "PermissionRequest"));
        a.apply(1, &ev("tab-b", "PreToolUse"));
        assert_eq!(a.session_state("tab-b"), Some(AgentState::Working));
        // The window waited already, so it does not change; the tab does.
        assert!(!a.apply(1, &ev("tab-b", "PermissionRequest")));
        assert_eq!(a.session_state("tab-b"), Some(AgentState::Waiting));
        assert_eq!(a.session_state("tab-c"), None);
        let tabs: Vec<_> = a.sessions().collect();
        assert_eq!(
            tabs,
            [
                ("tab-a", 1, AgentState::Waiting),
                ("tab-b", 1, AgentState::Waiting)
            ]
        );
    }

    #[test]
    fn session_end_forgets_the_session() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PreToolUse"));
        assert!(a.apply(1, &ev("s", "SessionEnd")));
        assert_eq!(a.window_state(1), None);
        assert!(a.is_empty());
    }

    #[test]
    fn a_dead_window_takes_its_sessions_with_it() {
        let mut a = Agents::new();
        a.apply(1, &ev("x", "PermissionRequest"));
        a.apply(2, &ev("y", "PreToolUse"));
        assert!(a.forget_window(1));
        assert_eq!(a.window_state(1), None);
        assert_eq!(a.len(), 1);
        assert!(!a.forget_window(1));
    }

    #[test]
    fn a_tab_dragged_to_another_window_moves_its_state() {
        let mut a = Agents::new();
        a.apply(1, &ev("s", "PermissionRequest"));
        assert!(a.apply(2, &ev("s", "PermissionRequest")));
        assert_eq!(a.window_state(1), None);
        assert_eq!(a.window_state(2), Some(AgentState::Waiting));
    }

    #[test]
    fn needs_you_is_waiting_first_then_oldest_first() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "StopFailure"));
        a.apply(2, &ev("b", "PermissionRequest"));
        a.apply(3, &ev("c", "PreToolUse"));
        a.apply(4, &ev("d", "PermissionRequest"));
        a.apply(5, &ev("e", "Stop"));
        assert_eq!(a.needs_you(), vec![2, 4, 1]);
        // One that starts waiting later beside the one that waited longest
        // changes nothing.
        a.apply(2, &ev("f", "PermissionRequest"));
        assert_eq!(a.needs_you(), vec![2, 4, 1]);
    }

    #[test]
    fn repeating_a_state_keeps_its_place_in_the_queue() {
        let mut a = Agents::new();
        a.apply(1, &ev("a", "PermissionRequest"));
        a.apply(2, &ev("b", "PermissionRequest"));
        a.apply(1, &note("a", "permission_prompt"));
        assert_eq!(a.needs_you(), vec![1, 2]);
    }

    #[test]
    fn state_names_round_trip_through_json() {
        for s in AgentState::ALL {
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, format!("\"{}\"", s.name()));
            assert_eq!(serde_json::from_str::<AgentState>(&json).unwrap(), s);
        }
    }
}
