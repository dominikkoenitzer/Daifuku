//! The daemon's state and its message loop.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use anyhow::Context;
use daifuku_core::config::{Border, Config, Fleet, LocalTime};
use daifuku_core::peer::{self, FleetCell, Kept, KeptFile, Spawn, Started};
use daifuku_core::protocol::{
    AgentWindow, FleetEvent, FleetQueue, FleetStatus, HandedTo, HookAnswer, HookMessage, Leftover,
    LoggedEvent, PeerStatus, QueuedTask, Request, Response, RestoredPeer, Status, StoppedTerminal,
    TerminalStatus, UsageReport,
};
use daifuku_core::saved::{
    Saved, SavedFleet, SavedProcess, SavedShown, SignIn, Stamp, process_mark,
};
use daifuku_core::state::{AgentState, Agents};
use daifuku_render::{BorderConfig, BorderManager, BorderSpec, WindowHandle};
use daifuku_win::terminal::WINDOW_CLASS;
use daifuku_win::{access, clock, dpi, job, paths, process, saver, setup, window};
use windows::Win32::UI::Shell::{QUNS_NOT_PRESENT, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, KillTimer, MSG, PostQuitMessage, SetTimer, TranslateMessage,
    WM_HOTKEY, WM_TIMER,
};

use crate::events::{self, Event};
use crate::fleet::{self, OpenFleet};
use crate::hotkeys::{Action, Hotkeys};
use crate::ipc::{self, Inbound, Inbox, WM_INBOX};
use crate::{queue, usage};

/// The most sessions tracked at once. A hook can report any session id it
/// likes; past this, new ones are ignored instead of growing the map forever.
const MAX_SESSIONS: usize = 512;

/// The most sessions of one agent process kept as displaced. More than a
/// person leaves behind in one terminal without a word.
const MAX_DISPLACED: usize = 8;

/// The built-in demo fleet's name.
const DEMO: &str = "demo";

/// The most events kept, the newest: as many as the terminals whose account
/// is kept, so a caller that looks every few seconds misses none.
const MAX_EVENTS: usize = 256;

/// How often dead windows are swept, in milliseconds. Destroy events do most
/// of the work; this catches the ones Windows did not deliver.
const SWEEP_MS: u32 = 2000;

/// How long `close` waits for its terminals to go. Windows Terminal closes a
/// window at once, unless it asks first whether to close all its tabs.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long `stop-agents` gives what the agents started to end by itself
/// once their terminals went: Windows gives the processes of a console that
/// closes five seconds before it ends them.
const LEFTOVER_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How often a waiting border's pulse repaints: twenty times a second, which
/// is smooth for a slow breath and nothing for the compositor.
const PULSE_MS: u32 = 50;

/// One breath of the pulse, in seconds.
const PULSE_PERIOD: f64 = 1.6;

/// How often the state is saved again when nothing changed, in 100 ns ticks:
/// often enough that a daemon restarted on an error finds it fresh.
const RESAVE_TICKS: u64 = 60 * 10_000_000;

/// How long a terminal Daifuku opened stays once its agent ended, for what
/// the agent started to end with it before the terminal is looked at.
const LEFT_GRACE: std::time::Duration = std::time::Duration::from_secs(6);

/// How long a terminal Daifuku opened for an agent may go without one
/// reporting from it before `status` says so: an agent takes a while to
/// start and runs its first hook only then.
const STARTING: std::time::Duration = std::time::Duration::from_secs(59);

/// An agent that runs in a terminal Daifuku opened for one, watched so that
/// the terminal closes once the agent ends.
struct Resident {
    /// Its terminal.
    window: u64,
    watch: process::Watch,
    /// The agent and the processes it runs under up to Windows Terminal,
    /// the agent first, each with when it started.
    chain: Vec<(u32, u64)>,
}

/// A terminal Daifuku opened whose agent ended, and what it waits for to
/// close.
struct Left {
    /// The agent and the processes it ran under, as [`Resident::chain`].
    chain: Vec<(u32, u64)>,
    wait: Leaving,
}

/// An agent's own process, as its hooks name it.
struct AgentProcess {
    watch: process::Watch,
    /// Which process of its id it is, for the next daemon: see
    /// [`process_mark`]. `None` when its start does not read.
    mark: Option<String>,
    /// The sessions it reported.
    sessions: std::collections::BTreeSet<String>,
    /// When it was first named.
    first: std::time::Instant,
    /// Whether it is the agent and not the shell it runs in, which a hook can
    /// name in an agent's first second: a session named it again later.
    sure: bool,
}

impl AgentProcess {
    /// Process `pid` as it runs now, with no session yet.
    fn open(pid: u32) -> Option<Self> {
        // Held first, so its id stays its own while its start is read.
        let watch = process::Watch::open(pid)?;
        Some(Self {
            watch,
            mark: process::started(pid).map(|at| process_mark(pid, at, clock::boot_id())),
            sessions: std::collections::BTreeSet::new(),
            first: std::time::Instant::now(),
            sure: false,
        })
    }
}

/// A terminal of ours whose window just went, and not because we closed it.
struct Went {
    /// Its Windows Terminal process.
    host: u32,
    /// What `daifuku restore` opens should it have gone with that process,
    /// `None` for one with no session to keep, which counts all the same.
    spawn: Option<Spawn>,
    /// Whether a sweep looked already.
    looked: bool,
}

/// A session whose terminal was started and did not show in time. It may
/// still come up with the session in it, so the session is not started again
/// before that is settled.
struct Opening {
    /// What it was opened with, still waiting to be restored.
    spawn: Spawn,
    started: Started,
    /// The shells that came since and can be its own, by their process mark.
    own: std::collections::BTreeSet<String>,
}

impl Opening {
    /// How long ago it was started.
    fn waited(&self) -> std::time::Duration {
        let ticks = opening_ticks().saturating_sub(self.started.ticks);
        std::time::Duration::from_micros(ticks / 10)
    }
}

/// What [`Daemon::resume_cells`] leaves for the rest of an open.
#[derive(Default)]
struct Resumed {
    /// A line for each terminal that did not open.
    notes: Vec<String>,
    /// The cells to start nothing in, counted from 0.
    kept: Vec<usize>,
}

/// What a terminal whose agent ended waits for.
enum Leaving {
    /// [`LEFT_GRACE`] from when the agent was seen to end.
    Grace(std::time::Instant),
    /// These processes the agent or its shell started, which end with the
    /// terminal, to end first. Looked at again once none runs.
    Held(Vec<(process::Proc, u64)>),
    /// Asked to close at this time.
    Asked(std::time::Instant),
    /// Still open after it was asked, as when someone opened a second tab
    /// in it and Windows Terminal asks first: left to them.
    Kept,
}

/// A peer `daifuku spawn` opened.
struct Peer {
    /// Its terminal.
    window: u64,
    /// What it was opened with.
    spawn: Spawn,
}

struct Daemon {
    config: Config,
    config_path: PathBuf,
    /// Reads the config: [`setup::read_config`] for the installed one, which
    /// is one for the whole PC, so another person's is not run as this user.
    read_config: fn(&std::path::Path) -> std::io::Result<Vec<u8>>,
    config_error: Option<String>,
    agents: Agents<u64>,
    fleets: Vec<OpenFleet>,
    /// Every peer `daifuku spawn` opened that is still open.
    peers: Vec<Peer>,
    /// The agents' own processes, as their hooks name them, and the sessions
    /// each one reported. An agent whose process ended is gone even when its
    /// terminal stays open, as a Windows Terminal tab does when its shell is
    /// killed: nothing else would tell the daemon.
    agent_processes: std::collections::HashMap<u32, AgentProcess>,
    /// The sessions taken for ones an agent runs inside its own, as `claude
    /// -p` in a tool, whose hooks named the outer agent's process: that
    /// process, and whether it reported a prompt. See [`Daemon::is_inner`].
    inner: std::collections::BTreeMap<String, (u32, bool)>,
    /// By agent process, the sessions that another one took the place of
    /// without a word that they ended, at most [`MAX_DISPLACED`], with the
    /// interrupt time it did, or the highest once they did end: each has the
    /// place back once it reports.
    displaced: std::collections::HashMap<u32, Vec<(String, u64)>>,
    /// The agents of the terminals Daifuku opened to run one, by process.
    residents: std::collections::HashMap<u32, Resident>,
    /// The terminals Daifuku opened whose agent ended, by window, until
    /// they close.
    left: std::collections::HashMap<u64, Left>,
    /// When each terminal Daifuku opened was first seen by a sweep.
    seen: std::collections::HashMap<u64, std::time::Instant>,
    /// Labels `daifuku label` gave terminals that are not peers, whose
    /// labels live in their [`Spawn`], before a session reported from them.
    /// The first session to report takes its terminal's label.
    labels: std::collections::HashMap<u64, String>,
    /// The labels of sessions that no peer holds, oldest first, at most
    /// [`MAX_SESSIONS`]. A label names a session's job, so it goes with
    /// the session to whatever terminal resumes it.
    session_labels: VecDeque<(String, String)>,
    /// Peers that were open when Windows last stopped, for `daifuku restore`
    /// to open again.
    dormant: Vec<Spawn>,
    /// The start of Windows the dormant peers were open in.
    dormant_boot_id: u64,
    /// Peers closed with their fleet or by a sign-out in this start of
    /// Windows, which `daifuku restore` opens again with the dormant ones.
    closed: Vec<Spawn>,
    /// The terminals asked to close with their fleet or by `stop-agents`
    /// that are still open, and what `daifuku restore` opens for each once it
    /// went, as after an answer to Windows Terminal's question.
    asked: std::collections::BTreeMap<u64, Spawn>,
    /// The cells of peers whose fleet is not known, or has fewer cells, while
    /// the config file has a mistake: taken up again once it loads.
    seats: std::collections::BTreeMap<u64, FleetCell>,
    /// The Windows Terminal process of each terminal of ours, a peer's or a
    /// fleet's own, and a watch on each such process.
    host_of: std::collections::BTreeMap<u64, u32>,
    hosts: HashMap<u32, process::Watch>,
    /// The terminals of ours whose window just went, until it is known whether
    /// it was closed or went with its Windows Terminal.
    went: Vec<Went>,
    /// The sessions of those two whose terminal has yet to show.
    openings: Vec<Opening>,
    /// Where the peers are kept across a restart of Windows, `None` when
    /// they are not: only the installed daemon keeps them, as with
    /// [`Daemon::state_file`].
    peers_file: Option<PathBuf>,
    /// The last save of the peers failed, so the next sweep tries it again.
    peers_unsaved: std::cell::Cell<bool>,
    borders: Option<BorderManager>,
    hotkeys: Hotkeys,
    elevated: bool,
    /// Windows' own settings, read at start and on every sweep.
    high_contrast: bool,
    animations: bool,
    /// Whether nobody is at the desktop, read on every sweep: see [`away()`].
    away: bool,
    /// The pulse timer, running only while an agent waits.
    pulse_timer: Option<usize>,
    /// The last input when this daemon last opened a window, which starts
    /// the screen saver's countdown over: see [`saver`].
    saver_since: Option<u32>,
    /// The window event hooks. The ones borders follow their windows by are
    /// in only while an agent has a window and borders are drawn.
    hooks: events::Hooks,
    /// Every agent window with a frame on screen, its state and its frame,
    /// as the last full pass measured them.
    framed: Vec<(u64, AgentState, daifuku_core::Rect)>,
    started: std::time::Instant,
    /// When the config file last changed, to reload it without being asked.
    config_stamp: Option<std::time::SystemTime>,
    /// The stamp of the config file when reading it last failed, so each
    /// version of the file is read at most twice.
    config_failed: Option<std::time::SystemTime>,
    /// The monitors as last seen, to put fleets back when they change.
    monitors: Vec<daifuku_core::monitor::MonitorInfo>,
    /// Since when each session has shown its state in the window it runs
    /// in, for `daifuku status` and `next`: see [`window_since`].
    shown_since: Shown,
    /// The terminal `next` last brought to the front, and since when its
    /// agent had shown the state it was brought up for, so that pressing it
    /// again from there moves on instead of starting over.
    last_next: Option<(u64, std::time::Instant)>,
    /// Where the state is kept across a restart, `None` when it is not: see
    /// [`daifuku_core::saved`].
    state_file: Option<PathBuf>,
    /// The state file versions up to 0.1.3 shared between users, read when
    /// this user's own does not exist yet.
    legacy_state_file: Option<PathBuf>,
    /// Who may open the state and peers files: see
    /// [`daifuku_win::setup::private_file_sddl`].
    saved_access: String,
    /// What the last save held, apart from when it was made, and the
    /// interrupt time it was made at.
    last_saved: (String, u64),
    /// Each account's latest limits, from its agents' status lines.
    usage: usage::Book,
    /// The agent windows whose account has reached its `warn`, as the
    /// borders show them.
    warned: Vec<u64>,
    /// The tasks handed out from the fleets' backlogs.
    queue: queue::Queue,
    /// What `daifuku events` prints, oldest first: each event with its
    /// number and when it happened, in seconds since 1970.
    events: VecDeque<(u64, u64, FleetEvent)>,
    /// The number of the latest event, 0 while there is none.
    last_event: u64,
    /// When the daemon started, in seconds since 1970.
    started_at: u64,
    /// The sessions that finished their turn in a fleet terminal holding no
    /// task, by window and session, and whether each was told idle.
    idle: Vec<((u64, String), bool)>,
    /// Something changed that may give such a session a task: a stop, a
    /// release, the config. Each is then looked at again.
    idle_stale: bool,
    /// When each backlog last changed, as last seen.
    backlog_stamps: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// The same of each file a task handed out is in.
    claim_stamps: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// The stamp of each such file when reading it last failed, so each
    /// version of it is read at most twice.
    claim_failed: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// Where fleets and peers open and terminals come to the front.
    desk: Box<dyn fleet::Desk>,
    /// Above 0 while a caller that snaps once at its end runs, so no step
    /// of it snaps the fleets sharing a grid on its own.
    snaps_held: u32,
    /// The fleet and peer terminals marked to keep window managers off them.
    marked: std::collections::BTreeSet<u64>,
}

/// Runs the daemon until it is told to stop.
///
/// Logging is set up by the caller, so an error this returns still reaches
/// the log before the writer stops.
///
/// `state_dir` keeps the saved state and the peers in that folder, for a
/// daemon on a config of its own, as the end-to-end tests run theirs.
pub fn run(config_override: Option<PathBuf>, state_dir: Option<PathBuf>) -> anyhow::Result<()> {
    dpi::per_monitor_v2();
    let elevated = process::current_is_elevated();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        elevated,
        "daifukud starting"
    );

    // SAFETY: no arguments.
    let main_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let inbox = ipc::start(main_thread).context("could not open Daifuku's pipes")?;

    // Only the daemon on the installed config keeps its state: one run on
    // another config, as the end-to-end tests run theirs, starts clean every
    // time and leaves the installed one's state alone. Elevated, it keeps it
    // next to the config; with the user's own rights, which cannot write
    // there, under the user's local app data.
    let keeps_state = config_override.is_none();
    let config_path = config_override
        .or_else(paths::config_file)
        .context("no ProgramData folder")?;
    let mut d = Daemon::new(config_path, elevated, events::Hooks::install());
    let own_dir = || {
        let dir = paths::state_dir(elevated)?;
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %e, "no folder for the state");
        }
        Some(dir)
    };
    if let Some(dir) = state_dir.or_else(|| keeps_state.then(own_dir).flatten()) {
        let files = SavedFiles::in_dir(&dir, daifuku_win::setup::user_sid().as_deref());
        d.state_file = Some(files.state);
        d.peers_file = Some(files.peers);
        d.legacy_state_file = files.legacy_state;
        d.usage.file = Some(files.usage);
        d.queue.file = Some(files.tasks);
    }
    if keeps_state {
        d.read_config = setup::read_config;
    }
    d.load_config();
    d.usage.load(wall_seconds());
    d.queue
        .load(|w| window::exists(w) && window::class(w) == WINDOW_CLASS);
    d.borders = BorderManager::new(BorderConfig::from(&d.config.border))
        .inspect_err(|e| tracing::error!(error = %e, "no borders"))
        .ok();
    d.hotkeys.register(&d.config);
    d.restore();
    d.load_peers();
    d.update_marks();
    d.refresh_borders();
    // SAFETY: a thread timer, killed before returning.
    let timer = unsafe { SetTimer(None, 0, SWEEP_MS, None) };

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out pointer; this thread owns its queue.
        let got = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if got.0 <= 0 {
            break;
        }
        match msg.message {
            WM_HOTKEY => {
                let id = i32::try_from(msg.wParam.0).unwrap_or(-1);
                if let Some(action) = d.hotkeys.action(id, msg.lParam.0) {
                    d.hotkey(&action);
                }
            }
            WM_INBOX => d.inbox(&inbox),
            // Nothing to do here: window_events() below drains the queue.
            events::WM_EVENTS => {}
            WM_TIMER if msg.hwnd.is_invalid() => {
                if Some(msg.wParam.0) == d.pulse_timer {
                    d.paint_borders();
                } else {
                    d.sweep();
                }
            }
            _ => {
                // SAFETY: standard dispatch of a message this thread received.
                unsafe {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
        }
        d.window_events();
        d.update_marks();
    }

    // SAFETY: the timer this thread set.
    unsafe {
        let _ = KillTimer(None, timer);
    }
    d.hotkeys.unregister();
    // An install stops the daemon to replace it: the next one takes up its
    // fleets and agents from here.
    d.save(true);
    d.save_again();
    d.unmark_all();
    if let Some(borders) = d.borders.take() {
        borders.stop();
    }
    // `daifuku stop` waits for its "stopping"; exiting first would cut it off.
    inbox.wait_for_stop_reply(std::time::Duration::from_secs(1));
    tracing::info!("daifukud stopped");
    Ok(())
}

impl Daemon {
    /// A daemon on the default config, with no agents, fleets, borders or
    /// hotkeys yet, that reads its config from `config_path`.
    fn new(config_path: PathBuf, elevated: bool, hooks: events::Hooks) -> Self {
        Self {
            config: Config::default(),
            config_path,
            read_config: |file| std::fs::read(file),
            config_error: None,
            agents: Agents::new(),
            fleets: Vec::new(),
            peers: Vec::new(),
            agent_processes: std::collections::HashMap::new(),
            inner: std::collections::BTreeMap::new(),
            displaced: std::collections::HashMap::new(),
            residents: std::collections::HashMap::new(),
            left: std::collections::HashMap::new(),
            seen: std::collections::HashMap::new(),
            labels: std::collections::HashMap::new(),
            session_labels: VecDeque::new(),
            dormant: Vec::new(),
            dormant_boot_id: 0,
            closed: Vec::new(),
            asked: std::collections::BTreeMap::new(),
            seats: std::collections::BTreeMap::new(),
            host_of: std::collections::BTreeMap::new(),
            hosts: HashMap::new(),
            went: Vec::new(),
            openings: Vec::new(),
            peers_file: None,
            peers_unsaved: std::cell::Cell::new(false),
            borders: None,
            hotkeys: Hotkeys::default(),
            elevated,
            high_contrast: access::high_contrast(),
            animations: access::animations(),
            away: away(),
            pulse_timer: None,
            saver_since: None,
            hooks,
            framed: Vec::new(),
            started: std::time::Instant::now(),
            config_stamp: None,
            config_failed: None,
            monitors: daifuku_win::monitor::monitors(),
            shown_since: std::collections::HashMap::new(),
            last_next: None,
            state_file: None,
            legacy_state_file: None,
            saved_access: setup::private_file_sddl(setup::user_sid().as_deref(), elevated),
            last_saved: (String::new(), 0),
            usage: usage::Book::default(),
            warned: Vec::new(),
            queue: queue::Queue::default(),
            events: VecDeque::new(),
            last_event: 0,
            started_at: wall_seconds(),
            idle: Vec::new(),
            idle_stale: false,
            backlog_stamps: HashMap::new(),
            claim_stamps: HashMap::new(),
            claim_failed: HashMap::new(),
            desk: Box::new(fleet::Live),
            snaps_held: 0,
            marked: std::collections::BTreeSet::new(),
        }
    }

    /// Marks every fleet and peer terminal so window managers leave it
    /// alone, and takes the marker off every one let go since.
    fn update_marks(&mut self) {
        let held: std::collections::BTreeSet<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .collect();
        for &w in held.difference(&self.marked) {
            self.desk.mark(w, true);
        }
        for &w in self.marked.difference(&held) {
            self.desk.mark(w, false);
        }
        self.marked = held;
    }

    /// Takes the marker off every terminal, as the daemon lets them go.
    fn unmark_all(&mut self) {
        for w in std::mem::take(&mut self.marked) {
            self.desk.mark(w, false);
        }
    }

    fn load_config(&mut self) {
        self.config_stamp = stamp(&self.config_path);
        let text = match (self.read_config)(&self.config_path)
            .and_then(|b| daifuku_core::config::decode(&b))
        {
            Ok(t) => {
                self.config_failed = None;
                t
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                self.config_error = Some(format!(
                    "{}: {}",
                    self.config_path.display(),
                    daifuku_core::config::io_reason(&e)
                ));
                tracing::error!(path = %self.config_path.display(), error = %e, "config unreadable, keeping the last good one");
                retry_once(&mut self.config_failed, &mut self.config_stamp);
                return;
            }
        };
        match Config::from_json(&text) {
            Ok(c) => {
                self.config = c;
                self.config_error = None;
                ipc::allow_for(&self.config);
                // Missing or empty, as while an editor writes it, the file says
                // nothing of the fleets.
                let mut seats = if text.trim().is_empty() {
                    std::collections::BTreeMap::new()
                } else {
                    std::mem::take(&mut self.seats)
                };
                if !seats.is_empty() {
                    // A window can go without an event.
                    seats.retain(|w, _| self.peers.iter().any(|p| p.window == *w));
                    self.rejoin_fleets(seats.into_iter().collect());
                    self.save_peers();
                }
                self.drop_unresumed();
                tracing::info!(path = %self.config_path.display(), fleets = self.config.fleets.len(), "config loaded");
            }
            Err(e) => {
                self.config_error = Some(e.to_string());
                tracing::error!(error = %e, "config invalid, keeping the last good one");
            }
        }
    }

    /// That the config in use is not the one in the file, and why; `None` when
    /// it is.
    fn not_the_file(&self) -> Option<String> {
        let e = self.config_error.as_ref()?;
        let used = if self.on_defaults() {
            "the defaults are"
        } else {
            "the last good config is"
        };
        Some(format!(
            "the config file cannot be used, so {used} in use: {e} (`daifuku config validate` checks the file)"
        ))
    }

    /// The error for a fleet the config in use does not have.
    fn no_fleet(&self, name: &str) -> String {
        match self.not_the_file() {
            Some(why) => format!("no fleet called `{name}`: {why}"),
            None => format!("no fleet called `{name}` in {}", self.config_path.display()),
        }
    }

    /// Whether the config in use is the built-in one, as it is when the
    /// daemon started with a config file it could not use.
    fn on_defaults(&self) -> bool {
        self.config == Config::default()
    }

    fn hotkey(&mut self, action: &Action) {
        tracing::info!(?action, "hotkey");
        // Close leaves no fleet open, so whether it had one to act on is
        // known only beforehand.
        let had_nothing = self.idle(action);
        let result = match action {
            Action::Open(name) => self.open(Some(name), true),
            Action::Next => self.next(),
            Action::Snap => self.snap(),
            Action::Close => self.close_all(),
        };
        let idle = if *action == Action::Close {
            had_nothing
        } else {
            self.idle(action)
        };
        match &result {
            Response::Error { message } => tracing::warn!(%message, "hotkey failed"),
            Response::Ok {
                message: Some(message),
            } if idle => tracing::info!(%message, "hotkey had nothing to do"),
            _ => {}
        }
        if idle || matches!(result, Response::Error { .. }) {
            // A key that did nothing says so; the reason is in the log.
            access::refused();
        }
    }

    /// Whether a key had nothing to act on: no agent waits for `next`, no
    /// fleet is open for `snap` or `close`.
    fn idle(&self, action: &Action) -> bool {
        match action {
            Action::Open(_) => false,
            Action::Next => self.waiting().is_empty(),
            Action::Snap | Action::Close => self.fleets.is_empty(),
        }
    }

    fn inbox(&mut self, inbox: &Inbox) {
        while let Ok(item) = inbox.receiver.try_recv() {
            match item {
                Inbound::Hook(message, sender, asked) => {
                    // A hook that gave up waiting is told nothing, so it is
                    // handed nothing.
                    let answering = asked.as_ref().map(|(_, a)| a.as_ref()).filter(|a| a.take());
                    let task = self.hook(&message, &sender, answering);
                    if let Some((reply, _)) = asked {
                        let _ = reply.send(HookAnswer { task });
                    }
                }
                Inbound::Usage(report) => self.usage_report(&report),
                Inbound::Control(request, reply, claimed) => {
                    // Withdrawn while it waited behind something long: its
                    // client was told nothing was done, so nothing is.
                    if !ipc::claim(&claimed) {
                        tracing::info!(?request, "dropped a command its client gave up on");
                        continue;
                    }
                    let response = self.control(&request);
                    let _ = reply.send(response);
                    if matches!(request, Request::Stop) {
                        // SAFETY: ends this thread's message loop.
                        unsafe { PostQuitMessage(0) };
                    }
                }
            }
        }
    }

    fn control(&mut self, request: &Request) -> Response {
        match request {
            Request::Open { fleet } => self.open(fleet.as_deref(), false),
            Request::Snap => self.snap(),
            Request::Close { fleet } => self.close(fleet.as_deref()),
            Request::CloseAll => self.close_all(),
            Request::StopAgents { dry_run } => self.stop_agents(*dry_run),
            Request::CloseTerminal { terminal } => self.close_terminal(terminal),
            Request::Next => self.next(),
            Request::Demo => self.demo(),
            Request::Spawn(spawn) => self.spawn(spawn, false),
            Request::Label { window, label } => self.label(*window, label.as_deref()),
            Request::Restore { dry_run, forget } => self.restore_peers(*dry_run, *forget),
            Request::Status => Response::Status(self.status()),
            Request::Tasks => Response::Tasks {
                fleets: self.queues(),
            },
            Request::TaskRelease { id } => self.release_task(id),
            Request::Events { after } => self.logged_since(*after),
            Request::Reload => {
                self.idle_stale = true;
                self.load_config();
                self.hotkeys.register(&self.config);
                if let Some(b) = &self.borders {
                    let _ = b.set_config(BorderConfig::from(&self.config.border));
                }
                self.refresh_borders();
                match &self.config_error {
                    Some(e) if self.on_defaults() => {
                        Response::error(format!("kept the defaults: {e}"))
                    }
                    Some(e) => Response::error(format!("kept the previous config: {e}")),
                    None => Response::said("config reloaded"),
                }
            }
            Request::Stop => Response::said("stopping"),
        }
    }

    /// One hook report. `sender` is the pipe client's process and its
    /// ancestors, as the pipe told them, which the agent's own process is
    /// trusted from: a process the message names is the agent's only when it
    /// is one of them.
    ///
    /// With `answering`, the hook waits for an answer: the task the agent is
    /// handed, if any.
    fn hook(
        &mut self,
        message: &HookMessage,
        sender: &ipc::Chain,
        answering: Option<&ipc::Asking>,
    ) -> Option<String> {
        // Only a live, visible top-level window gets a frame. A pseudo console
        // window, which a hook names when its terminal was not ready yet, is
        // followed to the terminal window now; anything else is a stale handle
        // or a made-up one.
        let Some(w) = daifuku_win::console::visible_window(message.window) else {
            tracing::debug!(
                window = format!("{:#x}", message.window),
                "hook named no window to draw around"
            );
            return None;
        };
        self.report_from(w, message, &sender.processes, sender.young, answering)
    }

    /// [`Daemon::report_from`] for a hook of which nothing says which of the
    /// processes above it are young.
    #[cfg(test)]
    fn report(
        &mut self,
        w: u64,
        message: &HookMessage,
        sender: &[u32],
        answering: Option<&ipc::Asking>,
    ) -> Option<String> {
        self.report_from(w, message, sender, sender.len(), answering)
    }

    /// [`Daemon::hook`] for the terminal window `w` the hook led to, `young`
    /// of the processes in `sender` started only to run it: see
    /// [`ipc::Chain`].
    fn report_from(
        &mut self,
        w: u64,
        message: &HookMessage,
        sender: &[u32],
        young: usize,
        answering: Option<&ipc::Asking>,
    ) -> Option<String> {
        if self.agents.window_state(w).is_none() {
            // The first report from a window says which window the hook
            // resolved to, which is the one thing a hook can get wrong.
            tracing::debug!(
                window = format!("{w:#x}"),
                class = %window::class(w),
                title = %window::title(w),
                shown = window::is_shown(w),
                frame = ?window::frame(w),
                "first report from a window"
            );
        }
        if self.agents.len() >= MAX_SESSIONS && !self.agents.knows(&message.event.session_id) {
            return None;
        }
        // By session, not by window: a second tab that starts waiting in a
        // window that waits already changes nothing on screen, yet it is one
        // more agent that needs you.
        let session = &message.event.session_id;
        let agent = trusted_agent(message.pid, sender);
        if self.is_inner(w, &message.event, agent, sender, young) {
            // Its outer agent may end first: the terminal then stays for it.
            if let Some(pid) = agent {
                self.note_resident(w, pid, sender, window::pid(w));
            }
            return None;
        }
        self.note_peer_session(w, session, agent);
        // Starting over in it leaves the session it was asked with behind.
        if matches!(message.event.source.as_deref(), Some("clear" | "resume"))
            && let Some(peer) = self.peers.iter().find(|p| p.window == w)
            && peer.spawn.resume.as_deref() == Some(session)
            && let Some(kept) = self.asked.get_mut(&w)
        {
            kept.clone_from(&peer.spawn);
        }
        if message.event.hook_event_name == "UserPromptSubmit"
            && message.event.agent_id.is_none()
            && self
                .asked
                .get(&w)
                .is_some_and(|s| s.resume.as_deref() == Some(session))
        {
            // Kept open on purpose: closed later, it is closed by hand.
            self.asked.remove(&w);
            self.save_peers();
        }
        let before = self.agents.session_state(session);
        let changed = self.agents.apply_from(w, agent, &message.event);
        let now = self.agents.session_state(session);
        if changed || now != before {
            self.note_states();
        }
        if now.is_some()
            && let Some(label) = self.labels.remove(&w)
        {
            self.set_session_label(session, Some(label));
        }
        if let Some(pid) = agent
            && now.is_some()
        {
            self.watch_agent(pid, session);
            self.note_resident(w, pid, sender, window::pid(w));
        }
        if self.config.sound && now == Some(AgentState::Waiting) && before != now {
            access::chime();
        }
        if changed {
            tracing::debug!(window = format!("{w:#x}"), event = %message.event.hook_event_name, state = ?self.agents.window_state(w), "agent state");
            self.refresh_borders();
        }
        let task = self.hand_out(w, message, agent, answering?)?;
        // Else it would show done, to `daifuku wait` as well, until its first
        // tool.
        if self.agents.goes_on(session) {
            self.note_states();
            self.refresh_borders();
        }
        Some(task)
    }

    /// Whether `event`, from `agent` in terminal `w`, is of a session an agent
    /// there runs inside its own, such as `claude -p` or `codex exec` in a
    /// tool. Such a session is the outer agent's business: it gets no task,
    /// and neither the terminal's state nor its kept session is its own.
    ///
    /// Told by the processes above `agent`: one that is an agent of this
    /// terminal, still running, at work or not. An inner agent without a
    /// console of its own to show has hooks that name the outer one's process
    /// instead. Then it stands between the hook and that process, where a
    /// hook of the outer one has only what was started to run it: anything
    /// that is not among the `young` ones is an inner agent.
    ///
    /// In its first second an inner agent is as young. An agent that starts
    /// over in its process says so (`clear`, `resume`), and has the place at
    /// once; any other new session there takes it only with a prompt while
    /// the other rests, or with its second one, as `claude -p` reports a
    /// prompt too, but only one. Whoever left without a word has the place
    /// back with its next report, or once the other shows as an inner one.
    fn is_inner(
        &mut self,
        w: u64,
        event: &daifuku_core::state::HookEvent,
        agent: Option<u32>,
        sender: &[u32],
        young: usize,
    ) -> bool {
        let session = event.session_id.as_str();
        let Some(pid) = agent else {
            return self.inner.contains_key(session);
        };
        // Another session of process `p` that runs in this terminal.
        let other = |p: u32| {
            self.agent_processes
                .get(&p)
                .filter(|a| !a.watch.ended())?
                .sessions
                .iter()
                .find(|s| *s != session && self.agents.session_window(s) == Some(w))
                .cloned()
        };
        // The shell an agent ran in is none, though its first hooks can name
        // it when it is killed right after.
        let sure = |p: &u32| self.agent_processes.get(p).is_some_and(|a| a.sure);
        let named = sender.iter().position(|&p| p == pid).unwrap_or(0);
        // One that has yet to report again since it got its place back is one.
        let waiting = |p: &u32| {
            let runs = self.agent_processes.get(p);
            runs.is_some_and(|a| !a.watch.ended())
                && self
                    .displaced
                    .get(p)
                    .is_some_and(|left| waits(left, session))
        };
        let mut above = sender.iter().skip(named + 1).filter(|&&p| p != pid);
        if above.any(|p| sure(p) && (other(*p).is_some() || waiting(p))) {
            if event.hook_event_name == "SessionEnd" {
                self.inner.remove(session);
            }
            // Taken for the terminal's own before the outer one was known.
            if self.agents.forget_session(session) {
                self.note_states();
                self.refresh_borders();
            }
            return true;
        }
        let between = named > young;
        if self.agents.knows(session) {
            // It took the place as it started.
            let back = self.displaced.get(&pid).and_then(|left| {
                let still = left.iter().rev().find(|(_, at)| *at != u64::MAX)?;
                Some(still.0.clone())
            });
            let Some(back) = back.filter(|_| between) else {
                return false;
            };
            self.inner.insert(session.to_owned(), (pid, true));
            self.agents.forget_session(session);
            self.note_peer_session(w, &back, agent);
            self.note_states();
            self.refresh_borders();
            return true;
        }
        // Old news of a session that ended.
        if self.agents.is_late(event) {
            return true;
        }
        let Some(outer) = other(pid) else {
            // The place it gave back waits for the next report of the other.
            if between && self.inner.contains_key(session) {
                return true;
            }
            self.inner.remove(session);
            return false;
        };
        if let Some(left) = self.displaced.get_mut(&pid)
            && let Some(i) = left.iter().position(|(s, _)| s == session)
        {
            if event.hook_event_name == "SessionEnd" {
                left[i].1 = u64::MAX;
            }
            // Sent before it lost the place, or after its end.
            if left[i].1 == u64::MAX || event.daifuku_at.is_some_and(|at| at <= left[i].1) {
                return true;
            }
            // An inner agent whose place a typed `/clear` took.
            if between {
                return true;
            }
            left.remove(i);
            self.agents.forget_session(&outer);
            self.inner.insert(outer, (pid, true));
            return false;
        }
        let starts_over =
            event.hook_event_name == "SessionStart" && event.source.as_deref() != Some("startup");
        let rests = matches!(
            self.agents.session_state(&outer),
            Some(AgentState::Done | AgentState::Failed)
        );
        let prompt = event.hook_event_name == "UserPromptSubmit" && event.agent_id.is_none();
        let prompted = self.inner.get(session).is_some_and(|&(_, p)| p);
        if !between && (starts_over || prompt && (rests || prompted)) {
            self.inner.remove(session);
            self.agents.forget_session(&outer);
            let left = self.displaced.entry(pid).or_default();
            if left.len() == MAX_DISPLACED {
                left.remove(0);
            }
            left.push((outer, event.daifuku_at.unwrap_or_default()));
            return false;
        }
        if event.hook_event_name == "SessionEnd" {
            self.inner.remove(session);
        } else if self.inner.len() < MAX_SESSIONS {
            self.inner
                .insert(session.to_owned(), (pid, prompt || prompted));
        }
        true
    }

    /// The next task of its fleet's backlog for the agent in terminal `w`,
    /// whose main thread just stopped, and what to tell it. Only to an agent
    /// the daemon itself finds in the terminal, which holds no task yet, and
    /// only while its account's `stop_at` lets it work on, and only while the
    /// hook still waits to be told.
    fn hand_out(
        &mut self,
        w: u64,
        message: &HookMessage,
        agent: Option<u32>,
        asking: &ipc::Asking,
    ) -> Option<String> {
        let event = &message.event;
        if event.hook_event_name != "Stop" || event.agent_id.is_some() {
            return None;
        }
        let fleet = self.config.fleet(&self.fleet_of(w)?)?.clone();
        let path = fleet.backlog.clone()?;
        self.follow_backlogs();
        let backlog = match queue::read(&path, self.elevated) {
            Ok(b) => b,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "could not read a backlog");
                return None;
            }
        };
        if self.queue.settle(&path, &backlog) {
            self.queue.save(&self.saved_access);
        }
        if self
            .queue
            .held(w, &event.session_id, |s| self.agents.knows(s))
            .is_some()
        {
            return None;
        }
        if let Some(reason) = self.stop_reason(&fleet, Some(w)) {
            tracing::info!(fleet = %fleet.name, %reason, "handed out no task");
            return None;
        }
        let task = self.queue.first_open(&path, &backlog)?.clone();
        if self.queue.full() {
            tracing::warn!("handed out no task: too many are out");
            return None;
        }
        // Last, as it takes a moment: the terminal's agent, not a process
        // that only names it.
        if !agent.is_some_and(|pid| self.desk.holds(pid, w)) {
            return None;
        }
        if !asking.answer() {
            tracing::info!(fleet = %fleet.name, "handed out no task: its hook stopped waiting");
            return None;
        }
        let claimed = self.queue.claim(queue::Claim {
            backlog: path.clone(),
            id: task.id.clone(),
            window: w,
            session: event.session_id.clone(),
            since: now_stamp(),
            fleet: Some(fleet.name.clone()),
            was: None,
            over: false,
        });
        if !claimed {
            tracing::warn!("handed out no task: too many are out");
            return None;
        }
        self.queue.save(&self.saved_access);
        tracing::info!(fleet = %fleet.name, task = %task.id, window = format!("{w:#x}"), "handed out a task");
        Some(hand_out_text(&path, &task))
    }

    /// Why agents of `fleet`, or the one in terminal `w`, get no task now,
    /// as their account's `stop_at` says. With rules but no numbers yet,
    /// none goes out.
    fn stop_reason(&self, fleet: &Fleet, w: Option<u64>) -> Option<String> {
        let folder = w
            .and_then(|w| self.usage.folder_of(w))
            .map(PathBuf::from)
            .or_else(|| self.config.account_of(fleet)?.claude.clone());
        let account = folder
            .as_deref()
            .and_then(|f| self.config.account_in(f))
            .map(|(_, a)| a)
            .or_else(|| self.config.account_of(fleet))?;
        if account.stop_at.is_empty() {
            return None;
        }
        let Some(limits) = folder.as_deref().and_then(|f| self.usage.limits(f)) else {
            return Some("its account has reported no usage yet".to_owned());
        };
        limits.stopped_by(&account.stop_at, local_time())
    }

    /// Every fleet's backlog, for `daifuku task`.
    fn queues(&mut self) -> Vec<FleetQueue> {
        self.follow_backlogs();
        let fleets: Vec<Fleet> = self
            .config
            .fleets
            .iter()
            .filter(|f| f.backlog.is_some())
            .cloned()
            .collect();
        let now = now_stamp();
        let mut settled = false;
        // A backlog two fleets share is settled once a listing: its two
        // reads come microseconds apart and may catch the same rewrite.
        let mut read: Vec<Vec<String>> = Vec::new();
        // Every backlog settles before any is judged: a later one may let go
        // of claims, which frees the cap for all.
        let mut backlogs = Vec::new();
        for fleet in fleets {
            let Some(path) = fleet.backlog.clone() else {
                continue;
            };
            let backlog = queue::read(&path, self.elevated);
            if let Ok(backlog) = &backlog {
                let key = daifuku_core::config::folder_key(&path);
                if !read.contains(&key) {
                    settled |= self.queue.settle(&path, backlog);
                    read.push(key);
                }
            }
            backlogs.push((fleet, path, backlog));
        }
        let mut queues = Vec::new();
        for (fleet, path, backlog) in backlogs {
            let mut q = FleetQueue {
                fleet: fleet.name.clone(),
                backlog: path.display().to_string(),
                error: None,
                tasks: Vec::new(),
                next: None,
                stopped: self.stop_reason(&fleet, None),
                repeated: Vec::new(),
            };
            match backlog {
                Ok(backlog) => {
                    q.repeated = daifuku_core::backlog::repeated_ids(&backlog.tasks);
                    q.next = self.queue.next(&path, &backlog).map(|t| t.id.clone());
                    for task in &backlog.tasks {
                        let claim = self.queue.claim_on(&path, &task.id);
                        if claim.is_none() && !task.is_open() {
                            continue;
                        }
                        q.tasks.push(QueuedTask {
                            id: task.id.clone(),
                            title: task.title.clone(),
                            status: task.status.clone(),
                            handed_to: claim.map(|c| HandedTo {
                                window: (c.window != 0).then_some(c.window),
                                label: (c.window != 0).then(|| self.label_of(c.window)).flatten(),
                                session_id: c.session.clone(),
                                age_seconds: c.since.seconds_before(now),
                            }),
                            taken: backlog.taken.contains(&task.id),
                        });
                    }
                }
                Err(error) => q.error = Some(error),
            }
            if q.stopped.is_none() && self.queue.full() {
                q.stopped = Some(format!(
                    "{} tasks are out already, the most at once",
                    queue::MAX_CLAIMS
                ));
            }
            queues.push(q);
        }
        if settled {
            self.queue.save(&self.saved_access);
        }
        queues
    }

    /// Lets the claims follow their fleets' backlogs: see [`Queue::follow`].
    ///
    /// [`Queue::follow`]: queue::Queue::follow
    fn follow_backlogs(&mut self) {
        let fleets: Vec<(String, PathBuf)> = self
            .config
            .fleets
            .iter()
            .filter_map(|f| Some((f.name.clone(), f.backlog.clone()?)))
            .collect();
        let elevated = self.elevated;
        let changed = self.queue.follow(&fleets, |path| {
            (!queue::gone(path, elevated)).then(|| queue::read(path, elevated))
        });
        if changed {
            self.queue.save(&self.saved_access);
            self.idle_stale = true;
        }
    }

    /// Reads each backlog with a task handed out when it changed, once more
    /// at the next sweep when that read failed, and again two sweeps after it
    /// lacked one: a task its agent took out of the file, or marked in a file
    /// no fleet names any more, is let go of then, and the agent, which got
    /// nothing at its stop, told as idle.
    fn settle_backlogs(&mut self) {
        self.queue.next_look();
        // Another file is named only by a config read anew, which says so; to
        // look on every sweep would read both files each time.
        if self.idle_stale {
            self.follow_backlogs();
        }
        let files = self.queue.files();
        self.claim_stamps.retain(|f, _| files.contains(f));
        self.claim_failed.retain(|f, _| files.contains(f));
        let mut read = self.queue.in_doubt();
        for path in files {
            let now = stamp(&path);
            let before = self.claim_stamps.insert(path.clone(), now);
            if now.is_some() && before != Some(now) && !read.contains(&path) {
                read.push(path);
            }
        }
        let mut changed = false;
        for path in read {
            match queue::read(&path, self.elevated) {
                Ok(backlog) => {
                    self.claim_failed.remove(&path);
                    changed |= self.queue.settle(&path, &backlog);
                    changed |= self.queue.finish(&path, &backlog);
                }
                // Held for a moment, as by a scanner: the next sweep reads it once more.
                Err(_) => {
                    let failed = self.claim_failed.entry(path.clone()).or_default();
                    let stamp = self.claim_stamps.entry(path.clone()).or_default();
                    retry_once(failed, stamp);
                }
            }
        }
        if changed {
            self.queue.save(&self.saved_access);
        }
    }

    fn release_task(&mut self, id: &str) -> Response {
        let backlogs: Vec<PathBuf> = self
            .queue
            .backlogs_with(id)
            .into_iter()
            .map(PathBuf::from)
            .collect();
        match backlogs.as_slice() {
            [] => Response::error(format!("no task `{id}` is handed out")),
            [path] => {
                self.queue.release(path, id);
                self.queue.save(&self.saved_access);
                self.idle_stale = true;
                Response::said(format!(
                    "took {id} back; while its backlog lists it open, the next agent to stop gets it"
                ))
            }
            _ => Response::error(format!(
                "task `{id}` is handed out in {}, so none was taken back",
                self.fleets_with(&backlogs)
            )),
        }
    }

    /// The fleets whose backlog is one of `backlogs`, as "a, in b and in c",
    /// with a backlog no fleet has any more by its path.
    fn fleets_with(&self, backlogs: &[PathBuf]) -> String {
        let mut names = Vec::new();
        for path in backlogs {
            let key = daifuku_core::config::folder_key(path);
            let before = names.len();
            names.extend(
                self.config
                    .fleets
                    .iter()
                    .filter(|f| {
                        f.backlog
                            .as_ref()
                            .is_some_and(|b| daifuku_core::config::folder_key(b) == key)
                    })
                    .map(|f| f.name.clone()),
            );
            if names.len() == before {
                names.push(path.display().to_string());
            }
        }
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and in {last}", rest.join(", in ")),
            None => String::new(),
        }
    }

    /// Logs one event for `daifuku events`.
    fn log_event(&mut self, event: FleetEvent) {
        tracing::info!(event = %event.line(), "logged an event");
        self.last_event += 1;
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events
            .push_back((self.last_event, wall_seconds(), event));
    }

    /// The events logged after the one numbered `after`.
    fn logged_since(&self, after: u64) -> Response {
        let now = wall_seconds();
        Response::Events {
            events: self
                .events
                .iter()
                .filter(|(seq, ..)| *seq > after)
                .map(|(seq, at, event)| LoggedEvent {
                    seq: *seq,
                    age_seconds: now.saturating_sub(*at),
                    event: event.clone(),
                })
                .collect(),
            last: self.last_event,
            started_at: self.started_at,
        }
    }

    /// Logs what changed in the accounts' windows. A stop that went may let
    /// an agent that finished its turn take a task.
    fn watch_limits(&mut self) {
        let events = self.usage.watch(&self.config, local_time());
        for event in events {
            if !matches!(event, FleetEvent::Limit { .. }) {
                self.idle_stale = true;
            }
            self.log_event(event);
        }
    }

    /// Logs each fleet terminal's agent that finished its turn holding no
    /// task while its backlog has one it may take: as tasks go out only as
    /// agents stop, it gets that one only when it stops again. Told once per
    /// turn. A backlog is read only for a session not looked at yet, or once
    /// something changed that may give it a task.
    fn watch_idle(&mut self) {
        // By the state the terminal shows: a session done long ago in a
        // terminal that runs another is not idle.
        let done: Vec<(u64, String, String)> = self
            .agents
            .windows()
            .into_iter()
            .filter(|&(_, state)| state == AgentState::Done)
            .filter_map(|(w, state)| {
                let fleet = self.fleet_of(w)?;
                self.config.fleet(&fleet)?.backlog.as_ref()?;
                let id = shown_session(&self.agents, w, state)?;
                self.queue
                    .held(w, &id, |s| self.agents.knows(s))
                    .is_none()
                    .then_some((w, id, fleet))
            })
            .collect();
        self.idle
            .retain(|((w, id), _)| done.iter().any(|(x, y, _)| x == w && y == id));
        for path in self.config.fleets.iter().filter_map(|f| f.backlog.clone()) {
            let changed = stamp(&path);
            if self.backlog_stamps.insert(path, changed) != Some(changed) {
                self.idle_stale = true;
            }
        }
        if std::mem::take(&mut self.idle_stale) {
            self.idle.retain(|(_, told)| *told);
        }
        // By backlog: two fleets that share one settle it once a sweep, as a listing does.
        let mut next: HashMap<Vec<String>, Option<String>> = HashMap::new();
        for (w, id, fleet) in done {
            if self.idle.iter().any(|((x, y), _)| *x == w && *y == id) {
                continue;
            }
            let Some(config) = self.config.fleet(&fleet).cloned() else {
                continue;
            };
            let key = config
                .backlog
                .as_deref()
                .map(daifuku_core::config::folder_key)
                .unwrap_or_default();
            let task = match next.get(&key) {
                Some(task) => task.clone(),
                None => {
                    let task = self.next_task(&config);
                    next.insert(key, task.clone());
                    task
                }
            };
            let task = task.filter(|_| self.stop_reason(&config, Some(w)).is_none());
            let told = task.is_some();
            if let Some(task) = task {
                let label = self.label_of(w);
                self.log_event(FleetEvent::Idle {
                    window: w,
                    label,
                    fleet,
                    task,
                });
            }
            self.idle.push(((w, id), told));
        }
    }

    /// The id of the task `fleet`'s next agent to stop would get.
    fn next_task(&mut self, fleet: &Fleet) -> Option<String> {
        let path = fleet.backlog.as_ref()?;
        let backlog = queue::read(path, self.elevated)
            .inspect_err(|error| {
                tracing::warn!(path = %path.display(), %error, "could not read a backlog");
            })
            .ok()?;
        if self.queue.settle(path, &backlog) {
            self.queue.save(&self.saved_access);
        }
        self.queue.next(path, &backlog).map(|t| t.id.clone())
    }

    /// One status line's report of its account's limits. Kept on disk only
    /// when the numbers changed: a status line runs after every answer.
    fn usage_report(&mut self, report: &UsageReport) {
        let window = report.window.and_then(daifuku_win::console::visible_window);
        if self.usage.note(report, window, now_stamp()) {
            self.usage.save(&self.saved_access);
            // The first numbers of an account with rules may lift its stop.
            self.idle_stale = true;
            self.watch_limits();
        }
        if self.update_warnings() {
            self.paint_borders();
        }
    }

    /// The Claude Code folder of the account terminal `w` runs on: the one
    /// its status line last reported, else its fleet's account's.
    fn account_folder(&self, w: u64) -> Option<PathBuf> {
        if let Some(folder) = self.usage.folder_of(w) {
            return Some(PathBuf::from(folder));
        }
        let record = self.fleets.iter().find(|f| f.slots.contains(&Some(w)))?;
        let fleet = self.config.fleet(&record.name)?;
        self.config.account_of(fleet)?.claude.clone()
    }

    /// Works out again which agent windows show their account's warning.
    /// True when that changed, so the borders need painting.
    fn update_warnings(&mut self) -> bool {
        let now = wall_seconds();
        let warned: Vec<u64> = self
            .agents
            .windows()
            .into_keys()
            .filter(|&w| {
                self.account_folder(w)
                    .is_some_and(|f| self.usage.warning(&self.config, &f, now))
            })
            .collect();
        if warned == self.warned {
            return false;
        }
        tracing::info!(windows = warned.len(), "account warnings changed");
        self.warned = warned;
        true
    }

    /// Keeps `shown_since` in step with every session's state. A session
    /// that moves to another window starts its time there anew.
    fn note_states(&mut self) {
        note_shown(
            &mut self.shown_since,
            self.agents
                .sessions()
                .map(|(id, w, state)| ((id.to_owned(), w), state))
                .collect(),
            std::time::Instant::now(),
        );
    }

    /// Opens fleet `name`, or the first one, with the fleets it names. Only
    /// when its key opened it, `by_key`, does a terminal come to the front:
    /// a script that opens a fleet leaves the front as it was.
    fn open(&mut self, name: Option<&str>, by_key: bool) -> Response {
        self.look_now();
        let fleet = match name {
            Some(n) => self.config.fleet(n).cloned(),
            None => self.config.fleets.first().cloned(),
        };
        let Some(fleet) = fleet else {
            return Response::error(match name {
                Some(n) => self.no_fleet(n),
                None => "the config has no fleets".to_owned(),
            });
        };
        let mut said = Vec::new();
        let mut failed = Vec::new();
        let name = fleet.name.clone();
        // Taken with every record listed, so a fleet already open moves no other.
        let before = self.open_fleets();
        let order = opening_order(&self.config, fleet);
        let mut placed = Vec::new();
        let mut i = 0;
        let late = self.held(|d| {
            daifuku_core::config::open_until_late(&order, |other, held| {
                i += 1;
                // Held, one that is not open stays closed: it would start terminals.
                if held && !listed(&d.open_fleets(), &other.name) {
                    return false;
                }
                let (response, late) = d.open_fleet(other, by_key, held);
                match response {
                    Response::Error { message } => failed.push(message),
                    Response::Ok { message } => {
                        // The last is planned with the rest open.
                        if i == order.len() {
                            placed.push(name.clone());
                        }
                        if let Some(message) = message {
                            said.push(message);
                        }
                    }
                    _ => {}
                }
                late
            })
        });
        if let Some(late) = late {
            let open = self.open_fleets();
            let left: Vec<&str> = order[late + 1..]
                .iter()
                .map(|f| f.name.as_str())
                .filter(|n| !listed(&open, n))
                .collect();
            if !left.is_empty() {
                failed.push(daifuku_core::config::left_unopened(
                    &order[late].name,
                    &left,
                ));
            }
        }
        // Once for them all, leaving out the last only when it opened.
        self.snap_sharing(&before, &placed);
        if failed.is_empty() {
            // What opened may not be what the file asks for.
            said.extend(self.not_the_file());
            Response::said(said.join("; "))
        } else {
            Response::error(failed.join("; "))
        }
    }

    /// Opens a fleet, or brings back the one that is open. Its record goes
    /// back into the list whatever happens, so a failure part way loses
    /// neither the terminals that were open nor the ones just started. With
    /// `front`, its first terminal then comes to the front. The fleets it
    /// shares a grid with are left for the caller to snap. `held`, it starts
    /// no terminal. Also says whether a terminal it started did not show in
    /// time.
    fn open_fleet(
        &mut self,
        fleet: &daifuku_core::config::Fleet,
        front: bool,
        held: bool,
    ) -> (Response, bool) {
        let Resumed { notes, kept } = if held {
            Resumed {
                notes: Vec::new(),
                kept: every_cell(fleet),
            }
        } else if fleet.resume {
            self.resume_cells(fleet)
        } else {
            self.drop_unresumed();
            self.hold_cells(fleet).unwrap_or_default()
        };
        let mut record = match self
            .fleets
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(&fleet.name))
        {
            Some(i) => self.fleets.remove(i),
            None => OpenFleet::new(&fleet.name),
        };
        self.opening_windows();
        let open = self.open_fleets();
        let result = self.desk.open(
            fleet,
            &self.config,
            &open,
            &mut record,
            self.elevated,
            &kept,
        );
        if front
            && result.is_ok()
            && let Some(first) = record.windows().next()
        {
            self.desk.focus(first);
        }
        let opened = record.windows().next().is_some();
        // Fewer than asked for is no success, whatever did open.
        let short = record.slots.iter().any(Option::is_none);
        // A cell left empty that was not kept waited for a terminal in vain.
        let late = match &result {
            Ok(_) => {
                (0..record.slots.len()).any(|i| record.slots[i].is_none() && !kept.contains(&i))
            }
            Err(e) => e.is::<fleet::NoneShown>(),
        };
        if opened {
            self.fleets.push(record);
        }
        self.refresh_borders();
        let response = match result {
            // Nothing came of it but the cells that stay empty.
            Ok(_) if !opened && !notes.is_empty() => Response::error(notes.join("; ")),
            Ok(message) => {
                tracing::info!(%message);
                let said: Vec<String> = std::iter::once(message).chain(notes).collect();
                if short {
                    Response::error(said.join("; "))
                } else {
                    Response::said(said.join("; "))
                }
            }
            Err(e) => {
                let said: Vec<String> = std::iter::once(format!("{e:#}")).chain(notes).collect();
                Response::error(said.join("; "))
            }
        };
        (response, late)
    }

    /// The names of the fleets that are open.
    fn open_fleets(&self) -> Vec<String> {
        self.fleets.iter().map(|r| r.name.clone()).collect()
    }

    /// Snaps the open fleets that share a grid with a fleet that opened or
    /// closed since the open fleets were `before` into the cells the grid
    /// now leaves them, all but the ones in `placed`, already in theirs.
    fn snap_sharing(&mut self, before: &[String], placed: &[String]) {
        if self.snaps_held > 0 {
            return;
        }
        let open = self.open_fleets();
        let changed: Vec<Fleet> = before
            .iter()
            .filter(|n| !listed(&open, n))
            .chain(open.iter().filter(|n| !listed(before, n)))
            .filter_map(|n| self.definition(n))
            .collect();
        if changed.is_empty() {
            return;
        }
        let definitions: Vec<_> = self
            .fleets
            .iter()
            .map(|r| self.definition(&r.name))
            .collect();
        for (record, definition) in self.fleets.iter_mut().zip(definitions) {
            if let Some(fleet) = definition
                && !listed(placed, &fleet.name)
                && changed
                    .iter()
                    .any(|c| fleet::shares_grid(&fleet, c, &self.config))
            {
                let _ = self.desk.snap(&fleet, &self.config, &open, record);
            }
        }
    }

    /// Puts the terminals of open fleet `name` in their cells, none restored.
    fn snap_one(&mut self, name: &str) {
        let open = self.open_fleets();
        if let Some(fleet) = self.definition(name)
            && let Some(record) = self
                .fleets
                .iter_mut()
                .find(|f| f.name.eq_ignore_ascii_case(name))
        {
            let _ = self.desk.snap(&fleet, &self.config, &open, record);
        }
    }

    /// Runs `f` with the snaps of the fleets sharing a grid held, for a
    /// caller that snaps them once when it is done.
    fn held<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.snaps_held += 1;
        let out = f(self);
        self.snaps_held -= 1;
        out
    }

    /// Six scripted agents in a clean fleet on the first fleet's monitor.
    /// The script is `daifuku demo-agent`, from the folder this daemon runs
    /// from, so an installed daemon only ever starts an installed binary.
    fn demo(&mut self) -> Response {
        // Fleet names match in any case, so a configured fleet called `Demo`
        // would share its record with the demo's terminals.
        if self.config.fleet(DEMO).is_some() {
            return Response::error(format!(
                "the config has a fleet called `{DEMO}`: rename it to run the demo"
            ));
        }
        // Checked here, not in `demo_fleet`, which snap uses too: an open
        // demo still snaps when the file has gone since.
        let Some(fleet) = self
            .demo_fleet()
            .filter(|_| demo_exe().is_some_and(|exe| exe.is_file()))
        else {
            return Response::error("cannot find daifuku.exe next to the daemon");
        };
        self.open_fleet(&fleet, false, false).0
    }

    fn demo_fleet(&self) -> Option<daifuku_core::config::Fleet> {
        let exe = demo_exe()?;
        // The demo goes where the first fleet goes: its monitor, and the part
        // of it that fleet fills.
        let first = self.config.fleets.first();
        Some(daifuku_core::config::Fleet {
            name: DEMO.to_owned(),
            count: 6,
            monitor: first.map(|f| f.monitor.clone()).unwrap_or_default(),
            area: first.map(|f| f.area).unwrap_or_default(),
            // The drive root: nothing personal in the path if a prompt shows.
            directory: Some(std::path::PathBuf::from(r"C:\")),
            command: Some(demo_command(&exe)),
            // Administrator terminals when the daemon can open them, like the
            // fleets people run for real: a tiling window manager leaves those
            // alone, so the grid stays the grid.
            admin: self.elevated,
            no_profile: true,
            hotkey: None,
            ..daifuku_core::config::Fleet::default()
        })
    }

    /// A fleet's definition: from the config, or the built-in demo.
    fn definition(&self, name: &str) -> Option<daifuku_core::config::Fleet> {
        self.config.fleet(name).cloned().or_else(|| {
            if name.eq_ignore_ascii_case(DEMO) {
                self.demo_fleet()
            } else {
                None
            }
        })
    }

    fn snap(&mut self) -> Response {
        let mut snapped = 0;
        let open = self.open_fleets();
        let definitions: Vec<_> = self
            .fleets
            .iter()
            .map(|r| self.definition(&r.name))
            .collect();
        for (record, definition) in self.fleets.iter_mut().zip(definitions) {
            if let Some(fleet) = definition
                && fleet::snap(&fleet, &self.config, &open, record, true).is_ok()
            {
                snapped += record.windows().count();
            }
        }
        self.drop_closed_fleets();
        self.refresh_borders();
        Response::said(format!("snapped {}", fleet::terminals_count(snapped)))
    }

    fn close(&mut self, name: Option<&str>) -> Response {
        let index = match name {
            Some(n) => self
                .fleets
                .iter()
                .position(|f| f.name.eq_ignore_ascii_case(n)),
            None => self.config.fleets.first().and_then(|first| {
                self.fleets
                    .iter()
                    .position(|f| f.name.eq_ignore_ascii_case(&first.name))
            }),
        };
        // A name the config does not know is a mistake, as it is for `open`;
        // a fleet it knows that is not open is already closed.
        let Some(index) = index else {
            return match name {
                Some(n) if self.definition(n).is_none() => Response::error(self.no_fleet(n)),
                None if self.config.fleets.is_empty() => {
                    Response::error("the config has no fleets")
                }
                _ => Response::said("that fleet is not open"),
            };
        };
        let name = self.fleets[index].name.clone();
        let (closed, open) = self.close_fleets(&[index]);
        closed_answer(Some(&name), closed, open)
    }

    fn close_all(&mut self) -> Response {
        if self.fleets.is_empty() {
            return Response::said("no fleet is open");
        }
        let every: Vec<usize> = (0..self.fleets.len()).collect();
        let (closed, open) = self.close_fleets(&every);
        closed_answer(None, closed, open)
    }

    /// Closes the one terminal `target` names, by its window or its label,
    /// of the terminals Daifuku knows, and waits for it to go. Then ends
    /// what its agent started that outlives it, by process, as
    /// `stop-agents` does: a terminal still open keeps its agent.
    fn close_terminal(&mut self, target: &str) -> Response {
        let known: Vec<(u64, Option<String>)> = self
            .known_terminals()
            .into_iter()
            .filter(|&w| window::exists(w) && window::class(w) == WINDOW_CLASS)
            .map(|w| (w, self.label_of(w)))
            .collect();
        let w = match pick_terminal(target, &known) {
            Ok(w) => w,
            Err(message) => return Response::error(message),
        };
        let name = self.label_of(w).unwrap_or_else(|| format!("{w:#010x}"));
        // Found before it goes: once it went, nothing says which processes
        // were its agent's.
        let mut windowed = shown_window_owners();
        let mut found = self.started_by_agents(&[w], &windowed);
        if let Some(left) = self.left.get(&w) {
            let shown = |p: u32| windowed.contains(&p);
            for (p, at) in
                process::started_by(&process::snapshot(), process::started, &left.chain, shown)
            {
                if !found.iter().any(|(_, f, _)| f.pid == p.pid) {
                    found.push((w, p, at));
                }
            }
        }
        if !window::close(w) {
            return Response::error(format!("Windows refused to close {name}"));
        }
        // Closed on its own, whatever was asked of it before.
        if self.asked.remove(&w).is_some() {
            self.save_peers();
        }
        let start = std::time::Instant::now();
        while window::exists(w) && start.elapsed() < CLOSE_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let closed = !window::exists(w);
        if !closed {
            return close_outcome(&name, false, &[]);
        }
        // Closed on purpose, however its Windows Terminal ends.
        self.host_of.remove(&w);
        if self.window_destroyed(w) {
            self.refresh_borders();
        }
        let leftovers = end_leftovers(found, &mut windowed);
        close_outcome(&name, true, &leftovers)
    }

    /// Every terminal Daifuku knows: the fleets', the peers, the ones agents
    /// report from and the ones given a label.
    fn known_terminals(&self) -> std::collections::BTreeSet<u64> {
        self.fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .chain(self.agents.windows().into_keys())
            .chain(self.labels.keys().copied())
            .collect()
    }

    /// Asks every terminal of the fleets at `indices` to close, waits for
    /// them together, and returns how many went and how many are still open.
    fn close_fleets(&mut self, indices: &[usize]) -> (usize, usize) {
        let mut asked: Vec<u64> = Vec::new();
        for &index in indices {
            let record = &mut self.fleets[index];
            // Only a window that is still one of our terminals: a handle can
            // have been reused by anything since.
            record.prune();
            asked.extend(record.windows().filter(|&w| window::close(w)));
        }
        self.note_asked(&asked);
        // Windows Terminal asks before it closes a window with several
        // tabs. A terminal still open after that stays in its fleet, in its
        // own cell, and is counted as open rather than closed.
        let start = std::time::Instant::now();
        while asked.iter().any(|&w| window::exists(w)) && start.elapsed() < CLOSE_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let mut open = 0;
        for &index in indices {
            let record = &mut self.fleets[index];
            record.prune();
            open += record.windows().count();
        }
        let closed = asked.iter().filter(|&&w| !window::exists(w)).count();
        self.keep_closed_peers(&asked);
        self.drop_closed_fleets();
        (closed, open)
    }

    /// Stops every agent at once: asks every fleet's terminal and every peer
    /// to close, keeps the session each was on for `daifuku restore`, and
    /// ends what their agents started that outlives the terminal. Terminals
    /// Daifuku did not open are left alone, as they may hold other tabs. A
    /// dry run only says what it would close, keep and end.
    fn stop_agents(&mut self, dry_run: bool) -> Response {
        for f in &mut self.fleets {
            f.prune();
        }
        let targets: Vec<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .filter(|&w| window::exists(w) && window::class(w) == WINDOW_CLASS)
            .collect::<std::collections::BTreeSet<u64>>()
            .into_iter()
            .collect();
        let (mut terminals, keeps): (Vec<StoppedTerminal>, Vec<Option<Spawn>>) =
            targets.iter().map(|&w| self.stop_plan(w)).unzip();
        // A program with a window of its own, as a browser an agent was the
        // first to open, is for its owner to close, with all it started.
        let mut windowed = shown_window_owners();
        let found = self.started_by_agents(&targets, &windowed);
        if dry_run {
            let leftovers = found
                .into_iter()
                .map(|(w, p, _)| Leftover {
                    reason: spared(p.pid, &windowed),
                    pid: p.pid,
                    name: p.name,
                    window: w,
                    ended: false,
                })
                .collect();
            return Response::Stopped {
                dry_run,
                terminals,
                leftovers,
            };
        }
        let asked: Vec<u64> = targets
            .iter()
            .copied()
            .filter(|&w| window::close(w))
            .collect();
        self.note_asked(&asked);
        for (&w, keep) in targets.iter().zip(&keeps) {
            if let Some(spawn) = keep.as_ref().filter(|_| asked.contains(&w)) {
                self.asked.insert(w, spawn.clone());
            }
        }
        let start = std::time::Instant::now();
        while asked.iter().any(|&w| window::exists(w)) && start.elapsed() < CLOSE_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        for f in &mut self.fleets {
            f.prune();
        }
        let gone = |w: u64| asked.contains(&w) && !window::exists(w);
        let mut kept = false;
        for (t, keep) in terminals.iter_mut().zip(keeps) {
            t.closed = gone(t.window);
            t.kept &= t.closed;
            if t.closed
                && let Some(spawn) = keep
            {
                self.asked.remove(&t.window);
                self.keep_closed(spawn);
                kept = true;
            }
        }
        if kept {
            self.save_peers();
        }
        self.keep_closed_peers(&asked);
        // Only what a terminal that went left behind: one still open, as
        // when Windows Terminal asks first about its tabs, keeps its agent.
        let found: Vec<(u64, process::Proc, u64)> =
            found.into_iter().filter(|&(w, _, _)| gone(w)).collect();
        let leftovers = end_leftovers(found, &mut windowed);
        self.drop_closed_fleets();
        self.refresh_borders();
        Response::Stopped {
            dry_run,
            terminals,
            leftovers,
        }
    }

    /// What `stop-agents` says of terminal `w`, and what `daifuku restore`
    /// opens again for it once it went. A peer keeps the session it was
    /// opened on or last reported, as a fleet close keeps it. A fleet's own
    /// terminal keeps the session it shows, in that session's folder and in
    /// its cell, only when an agent reporting it runs in it and the folder
    /// is the one the fleet starts in or one inside it: restore runs in a
    /// terminal of its fleet, which may run as administrator, and any hook
    /// can name a folder.
    fn stop_plan(&self, w: u64) -> (StoppedTerminal, Option<Spawn>) {
        let cell = self.cell_of(w);
        let mut t = StoppedTerminal {
            window: w,
            label: self.label_of(w),
            fleet: cell.as_ref().map(|c| c.fleet.clone()),
            cell: cell.as_ref().map(|c| c.cell),
            session_id: None,
            directory: None,
            kept: false,
            closed: false,
        };
        if let Some(p) = self.peers.iter().find(|p| p.window == w) {
            t.session_id.clone_from(&p.spawn.resume);
            t.directory = Some(p.spawn.directory.display().to_string());
            t.kept = self.restorable(&p.spawn);
            return (t, None);
        }
        let Some(session) = self
            .agents
            .window_state(w)
            .and_then(|state| shown_session(&self.agents, w, state))
        else {
            return (t, None);
        };
        t.directory = self
            .agents
            .session_detail(&session)
            .and_then(|d| d.cwd.clone());
        t.session_id = Some(session.clone());
        let fleet_folder = cell.as_ref().and_then(|c| {
            let f = self.config.fleet(&c.fleet)?;
            let n = usize::try_from(c.cell).ok()?;
            Some(fleet::directory(f, n, fleet::as_user(f, self.elevated)))
        });
        let keep = match (&cell, &t.directory, &fleet_folder) {
            (Some(cell), Some(directory), Some(folder))
                if peer::session_id_ok(&session)
                    && inside(folder, std::path::Path::new(directory))
                    && self
                        .agent_processes
                        .iter()
                        .filter(|(_, a)| a.sessions.contains(&session))
                        .any(|(&pid, _)| self.desk.holds(pid, w)) =>
            {
                Some(Spawn {
                    directory: PathBuf::from(directory),
                    label: self
                        .session_label(&session)
                        .map(str::to_owned)
                        .or_else(|| self.labels.get(&w).cloned()),
                    resume: Some(session),
                    fleet: Some(cell.fleet.clone()),
                    cell: Some(peer::Cell::At(cell.cell)),
                    ..Spawn::default()
                })
            }
            _ => None,
        };
        t.kept = keep.is_some();
        (t, keep)
    }

    /// Every process the agents in terminals `targets` started, and theirs,
    /// the agents too, each with its terminal and when it started, which
    /// tells it from a later process given the same id. Found from the
    /// agents' own processes, as their hooks named them, and only those that
    /// run in that terminal and show no window of their own, never from the
    /// terminal's: one Windows Terminal process may hold every window. What
    /// a process in `windowed` started is not followed.
    fn started_by_agents(
        &self,
        targets: &[u64],
        windowed: &std::collections::HashSet<u32>,
    ) -> Vec<(u64, process::Proc, u64)> {
        let all = process::snapshot();
        let me = process::current();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for &w in targets {
            let sessions: std::collections::BTreeSet<&str> = self
                .agents
                .sessions()
                .filter(|&(_, window, _)| window == w)
                .map(|(id, _, _)| id)
                .collect();
            let mut roots: Vec<u32> = self
                .agent_processes
                .iter()
                .filter(|(_, a)| a.sessions.iter().any(|id| sessions.contains(id.as_str())))
                .map(|(&pid, _)| pid)
                .filter(|&pid| pid != window::pid(w) && !windowed.contains(&pid))
                .filter(|&pid| self.desk.holds(pid, w))
                .collect();
            roots.sort_unstable();
            let spare = |pid: u32| windowed.contains(&pid);
            for (p, at) in process::descendants(&all, process::started, spare, &roots) {
                if p.pid != me && seen.insert(p.pid) {
                    out.push((w, p, at));
                }
            }
        }
        out
    }

    /// The terminals whose agents need you, the one that has waited longest
    /// first.
    fn waiting(&self) -> Vec<u64> {
        self.agents
            .needs_you()
            .into_iter()
            .filter(|&w| window::exists(w))
            .collect()
    }

    fn next(&mut self) -> Response {
        let queue = self.waiting();
        let since = |w: u64| window_since(&self.agents, &self.shown_since, w);
        let Some(target) = next_target(&queue, window::foreground(), self.last_next, since) else {
            return Response::said("no agent is waiting");
        };
        if window::focus(target) {
            self.last_next = since(target).map(|t| (target, t));
            Response::said(format!("focused {}", window::title(target)))
        } else {
            Response::error("Windows refused to switch to that terminal")
        }
    }

    fn status(&self) -> Status {
        let agents = self
            .agents
            .windows()
            .into_iter()
            .map(|(w, state)| {
                let session_id = shown_session(&self.agents, w, state);
                let detail = session_id
                    .as_deref()
                    .and_then(|s| self.agents.session_detail(s))
                    .cloned()
                    .unwrap_or_default();
                AgentWindow {
                    window: w,
                    title: window::title(w),
                    state,
                    for_seconds: window_since(&self.agents, &self.shown_since, w)
                        .map_or(0, |t| t.elapsed().as_secs()),
                    label: self.label_of(w),
                    fleet: self
                        .fleets
                        .iter()
                        .find(|f| f.slots.contains(&Some(w)))
                        .map(|f| f.name.clone()),
                    session_id,
                    cwd: detail.cwd,
                    last_tool: detail.last_tool,
                    last_message: detail.last_message,
                    transcript_path: detail.transcript_path,
                    account: self
                        .account_folder(w)
                        .and_then(|f| self.config.account_in(&f).map(|(name, _)| name.to_owned())),
                    warning: self.warned.contains(&w),
                }
            })
            .collect();
        let fleets = self
            .fleets
            .iter()
            .map(|f| FleetStatus {
                name: f.name.clone(),
                monitor: f.monitor.clone(),
                windows: f.windows().collect(),
            })
            .collect();
        let mut config = self.config_path.display().to_string();
        if let Some(e) = &self.config_error {
            let using = if self.on_defaults() {
                "the defaults"
            } else {
                "the last good one"
            };
            config.push_str(&format!(" (invalid, using {using}: {e})"));
        }
        let mut hotkeys = self.hotkeys.describe();
        hotkeys.extend(
            self.hotkeys
                .refused
                .iter()
                .map(|k| format!("{k}: refused, another program holds it")),
        );
        let peers = self
            .peers
            .iter()
            .map(|p| PeerStatus {
                window: p.window,
                label: p.spawn.label.clone(),
                directory: p.spawn.directory.display().to_string(),
                session_id: p.spawn.resume.clone(),
            })
            .collect();
        Status {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            config,
            elevated: self.elevated,
            hotkeys,
            fleets,
            agents,
            peers,
            terminals: self.terminals(),
            usage: self.usage.status(&self.config, wall_seconds(), now_stamp()),
        }
    }

    /// Every terminal Daifuku opened, in window order, and whether an agent
    /// runs in it, as `status` and `doctor` show them.
    fn terminals(&self) -> Vec<TerminalStatus> {
        let ours: std::collections::BTreeSet<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .collect();
        ours.into_iter()
            .map(|w| {
                let agent = self.agents.sessions().any(|(_, window, _)| window == w)
                    || self.residents.values().any(|r| r.window == w);
                let problem = if agent || !self.runs_agents(w) {
                    None
                } else if let Some(left) = self.left.get(&w) {
                    match &left.wait {
                        Leaving::Grace(_) | Leaving::Asked(_) => None,
                        Leaving::Held(still) => Some(format!(
                            "its agent ended, and what it started still runs in it: {}",
                            still
                                .iter()
                                .map(|(p, _)| format!("{} ({})", p.name, p.pid))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )),
                        Leaving::Kept => Some(
                            "its agent ended, and Windows Terminal kept it open when asked to close"
                                .to_owned(),
                        ),
                    }
                } else if self.seen.get(&w).is_some_and(|t| t.elapsed() >= STARTING) {
                    Some(daifuku_core::protocol::NEVER_REPORTED.to_owned())
                } else {
                    None
                };
                TerminalStatus {
                    window: w,
                    label: self.label_of(w),
                    agent,
                    problem,
                }
            })
            .collect()
    }

    fn window_events(&mut self) {
        let events = events::drain();
        if events.is_empty() {
            return;
        }
        let mut refresh = false;
        let mut restack = false;
        for e in events {
            match e {
                Event::Destroyed(w) => refresh |= self.window_destroyed(w),
                Event::Moved(w) | Event::Visibility(w) => {
                    refresh |= self.agents.window_state(w).is_some();
                }
                // Any window, not only an agent's: a terminal also comes up
                // when one of its own dialogs takes the foreground.
                Event::Foreground(_) => restack = true,
            }
        }
        if refresh {
            self.refresh_borders();
        }
        if restack && let Some(borders) = &self.borders {
            // A raised window keeps its rectangle and colour, so the pass
            // above sends nothing for it, yet its frame is now underneath it.
            if let Err(e) = borders.restack() {
                tracing::warn!(error = %e, "could not restack borders");
            }
        }
    }

    /// Watches agent process `pid` for the end of `session`. A process that
    /// cannot be opened, as one that ended already, is not watched; past
    /// [`MAX_SESSIONS`] processes, new ones are not either. A session is
    /// watched for the last process it reported from only: one resumed in a
    /// new process outlives the old one.
    fn watch_agent(&mut self, pid: u32, session: &str) {
        self.agent_processes.retain(|&other, a| {
            if other != pid {
                a.sessions.remove(session);
            }
            !a.sessions.is_empty()
        });
        if let Some(a) = self.agent_processes.get_mut(&pid) {
            let second = std::time::Duration::from_secs(1);
            a.sure |= a.sessions.contains(session) && a.first.elapsed() >= second;
            if a.sessions.len() < MAX_SESSIONS {
                a.sessions.insert(session.to_owned());
            }
            return;
        }
        if self.agent_processes.len() >= MAX_SESSIONS {
            return;
        }
        if let Some(mut a) = AgentProcess::open(pid) {
            a.sessions.insert(session.to_owned());
            self.agent_processes.insert(pid, a);
        }
    }

    /// Forgets the sessions of every agent whose process ended, and takes
    /// their borders down where no other agent in the window remains. Lets
    /// go of processes whose sessions all ended otherwise.
    fn reap_agents(&mut self) {
        let ended: Vec<u32> = self
            .agent_processes
            .iter()
            .filter(|(_, a)| a.watch.ended())
            .map(|(&pid, _)| pid)
            .collect();
        let mut forgot = false;
        for pid in ended {
            if let Some(AgentProcess { sessions, .. }) = self.agent_processes.remove(&pid) {
                for session in &sessions {
                    forgot |= self.agents.end_session(session, clock::ticks());
                }
                tracing::info!(pid, sessions = sessions.len(), "an agent's process ended");
            }
        }
        // One whose place waits for the next report of a displaced session is
        // still an agent, though none of its sessions is known meanwhile.
        let (agents, displaced) = (&self.agents, &self.displaced);
        self.agent_processes.retain(|pid, a| {
            a.sessions.iter().any(|s| agents.knows(s))
                || displaced.get(pid).is_some_and(|left| waits(left, ""))
        });
        let known = &self.agent_processes;
        self.inner.retain(|_, (pid, _)| known.contains_key(pid));
        self.displaced.retain(|pid, _| known.contains_key(pid));
        if forgot {
            self.note_states();
            self.refresh_borders();
        }
    }

    /// Whether Daifuku opened terminal `w` to run an agent: it is a fleet's
    /// or a peer, and its fleet has a command. A peer opened without a fleet
    /// took the first one's, as `spawn` does. A plain shell is left open.
    fn runs_agents(&self, w: u64) -> bool {
        let runs = |f: &daifuku_core::config::Fleet| f.command.is_some();
        if let Some(name) = self.fleet_of(w) {
            return self.config.fleet(&name).is_some_and(runs);
        }
        self.peers.iter().any(|p| p.window == w)
            && self
                .config
                .fleets
                .first()
                .map_or_else(|| runs(&daifuku_core::config::Fleet::default()), runs)
    }

    /// Watches agent process `agent`, which reported from terminal `w`, so
    /// that the terminal closes once it ends: only in a terminal Daifuku
    /// opened to run an agent, and only when `sender`, the hook's chain of
    /// processes, leads from the agent to `terminal`, the process that shows
    /// the window, so the agent runs in it.
    fn note_resident(&mut self, w: u64, agent: u32, sender: &[u32], terminal: u32) {
        if self.residents.contains_key(&agent)
            || self.residents.len() >= MAX_SESSIONS
            || !self.runs_agents(w)
        {
            return;
        }
        let Some(chain) = resident_chain(agent, sender, terminal, process::started) else {
            return;
        };
        let Some(watch) = process::Watch::open(agent) else {
            return;
        };
        self.left.remove(&w);
        // A hook in an agent's first second can name the shell above it,
        // which outlives the agent and would keep the terminal open.
        let sure = |p: &u32| self.agent_processes.get(p).is_some_and(|a| a.sure);
        self.residents
            .retain(|p, r| r.window != w || sure(p) || !chain.iter().any(|(above, _)| above == p));
        self.residents.insert(
            agent,
            Resident {
                window: w,
                watch,
                chain,
            },
        );
    }

    /// Closes the terminals Daifuku opened whose agent ended, gracefully, as
    /// their close button would: once [`LEFT_GRACE`] passed, no agent runs in
    /// one again, and nothing the agent or its shell started still runs, as
    /// that would end with it. One that holds such a process waits for it;
    /// one Windows Terminal keeps open when asked is left open. Nothing
    /// closes while someone's own shell runs in another tab or pane of it, nor
    /// while Windows signs out or shuts down, `ending`, so that
    /// `daifuku restore` still has the peers. `terminal` tells a window that
    /// is still a terminal, `close` asks one to close.
    fn close_left(
        &mut self,
        ending: bool,
        terminal: impl Fn(u64) -> bool,
        close: impl Fn(u64) -> bool,
    ) {
        if self.residents.is_empty() && self.left.is_empty() {
            return;
        }
        let ended: Vec<u32> = self
            .residents
            .iter()
            .filter(|(_, r)| r.watch.ended())
            .map(|(&pid, _)| pid)
            .collect();
        for pid in ended {
            let Some(r) = self.residents.remove(&pid) else {
                continue;
            };
            if ending {
                continue;
            }
            tracing::info!(pid, window = format!("{:#x}", r.window), exit_code = ?r.watch.exit_code(), "the agent of a terminal Daifuku opened ended");
            self.left.insert(
                r.window,
                Left {
                    chain: r.chain,
                    wait: Leaving::Grace(std::time::Instant::now()),
                },
            );
        }
        if ending {
            return;
        }
        let windows: Vec<u64> = self.left.keys().copied().collect();
        // Finding the other shells of a window takes a helper program for each
        // shell there is, so one terminal has its turn in a sweep.
        let mut asked = false;
        for w in windows {
            let in_use = self.agents.sessions().any(|(_, window, _)| window == w)
                || self.residents.values().any(|r| r.window == w);
            if in_use || !self.runs_agents(w) || !terminal(w) {
                self.left.remove(&w);
                continue;
            }
            let Some(left) = self.left.get_mut(&w) else {
                continue;
            };
            let look = match &left.wait {
                Leaving::Grace(since) => since.elapsed() >= LEFT_GRACE,
                Leaving::Held(still) => !still.iter().any(|(p, at)| process::runs(p.pid, *at)),
                Leaving::Asked(at) => {
                    if at.elapsed() >= CLOSE_WAIT {
                        tracing::info!(
                            window = format!("{w:#x}"),
                            "a terminal whose agent ended was kept open when asked to close"
                        );
                        left.wait = Leaving::Kept;
                    }
                    false
                }
                Leaving::Kept => false,
            };
            if !look {
                continue;
            }
            // The last of the chain is the group the terminal runs in, if it
            // has one: its job knows what still runs there.
            let all = process::snapshot();
            let group = left
                .chain
                .last()
                .filter(|&&(pid, at)| process::runs(pid, at))
                .and_then(|&(pid, _)| job::members(pid));
            let mut still = still_running(&all, process::started, &left.chain, group);
            if still.is_empty() {
                if asked {
                    continue;
                }
                asked = true;
                still = self.desk.other_shells(w, &left.chain);
            }
            if still.is_empty() {
                if close(w) {
                    tracing::info!(
                        window = format!("{w:#x}"),
                        "closed a terminal whose agent ended"
                    );
                    left.wait = Leaving::Asked(std::time::Instant::now());
                } else {
                    left.wait = Leaving::Kept;
                }
            } else {
                let names: Vec<String> = still
                    .iter()
                    .map(|(p, _)| format!("{} ({})", p.name, p.pid))
                    .collect();
                tracing::info!(window = format!("{w:#x}"), still = %names.join(", "), "a terminal whose agent ended still runs what it started");
                left.wait = Leaving::Held(still);
            }
        }
    }

    /// Notes when each terminal Daifuku opened was first seen, for
    /// [`STARTING`], and forgets the ones that went.
    fn note_seen(&mut self) {
        let now = std::time::Instant::now();
        let ours: std::collections::BTreeSet<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .collect();
        self.seen.retain(|w, _| ours.contains(w));
        for w in ours {
            self.seen.entry(w).or_insert(now);
        }
    }

    fn sweep(&mut self) {
        self.reap_agents();
        self.close_left(
            process::session_ending(),
            |w| window::exists(w) && window::class(w) == WINDOW_CLASS,
            window::close,
        );
        self.note_seen();
        self.note_shells(false);
        self.note_hosts();
        self.settle_went();
        // The config changed on disk: take it, as `daifuku reload` would.
        if stamp(&self.config_path) != self.config_stamp {
            tracing::info!("config file changed, reloading");
            let _ = self.control(&Request::Reload);
        }
        // A monitor came, went or changed (a plug, a resolution, a scale, a
        // display link renegotiating, a taskbar): an open fleet whose cells
        // moved goes back into the grid of the monitor it belongs on now.
        let now = daifuku_win::monitor::monitors();
        if now != self.monitors {
            tracing::info!(
                before = self.monitors.len(),
                after = now.len(),
                "monitors changed"
            );
            let before = std::mem::replace(&mut self.monitors, now);
            // A border's corners are worked out at the DPI of its screen, so
            // every border is handed over again, whether its window moved or
            // not.
            if let Some(b) = &self.borders {
                b.invalidate();
            }
            self.follow_monitors(&before);
            self.refresh_borders();
        }
        let (hc, anim) = (access::high_contrast(), access::animations());
        if (hc, anim) != (self.high_contrast, self.animations) {
            tracing::info!(
                high_contrast = hc,
                animations = anim,
                "Windows accessibility settings changed"
            );
            self.high_contrast = hc;
            self.animations = anim;
            self.refresh_borders();
        } else if self.high_contrast {
            // Another contrast theme, or the colours of this one edited,
            // with high contrast on all along: only the colours change, and
            // only a repaint shows them. One that changes nothing sends
            // nothing to the borders.
            self.paint_borders();
        }
        if self.update_warnings() {
            self.paint_borders();
        }
        self.watch_limits();
        let gone = away();
        if gone != self.away {
            tracing::info!(away = gone, "the desktop was left or came back");
            self.away = gone;
            self.refresh_borders();
        }
        let dead = self.forget_dead(window::exists);
        for f in &mut self.fleets {
            f.prune();
        }
        self.drop_closed_fleets();
        if dead {
            self.refresh_borders();
        }
        self.settle_backlogs();
        self.watch_idle();
        self.watch_saver();
        self.save_again();
        self.save(false);
    }

    /// Notes the last input before a new window starts the screen saver's
    /// countdown over.
    fn opening_windows(&mut self) {
        let now = saver::Now::read();
        if now.timeout.is_some() && !now.running {
            self.saver_since = Some(now.last_input);
        }
    }

    /// Starts the screen saver a window of ours put off, once nobody has
    /// touched the machine for its timeout.
    fn watch_saver(&mut self) {
        let Some(since) = self.saver_since else {
            return;
        };
        match saver::step(since, &saver::Now::read(), self.away) {
            saver::Step::Wait => {}
            saver::Step::Forget => self.saver_since = None,
            saver::Step::Start => {
                tracing::info!("starting the screen saver a new window put off");
                saver::start();
                self.saver_since = None;
            }
        }
    }

    /// Lets go of the agents' windows and the tasks' terminals that fail
    /// `alive`, gone without the event that says so. True when an agent's
    /// window went.
    fn forget_dead(&mut self, alive: impl Fn(u64) -> bool) -> bool {
        let dead: Vec<u64> = self
            .agents
            .windows()
            .into_keys()
            .filter(|&w| !alive(w))
            .collect();
        for w in &dead {
            self.agents.forget_window(*w);
        }
        if !dead.is_empty() {
            self.note_states();
        }
        if self.queue.windows_gone(alive) {
            self.queue.save(&self.saved_access);
        }
        !dead.is_empty()
    }

    /// Writes the state to [`Daemon::state_file`] when it changed since the
    /// last save, when that save is a minute old, or always when `now`.
    fn save(&mut self, now: bool) {
        let Some(file) = &self.state_file else {
            return;
        };
        let ticks = clock::ticks();
        let mut saved = self.to_saved(ticks);
        let shown: Vec<_> = saved
            .shown
            .iter()
            .map(|s| (&s.session, s.window, s.state))
            .collect();
        let Ok(key) = serde_json::to_string(&(
            &saved.agents,
            &saved.fleets,
            shown,
            &saved.processes,
            (&saved.labels, &saved.session_labels, &saved.account_folders),
        )) else {
            return;
        };
        let (last, at) = &self.last_saved;
        if !now && key == *last && ticks.saturating_sub(*at) < RESAVE_TICKS {
            return;
        }
        saved.boot_id = clock::boot_id();
        saved.at = ticks;
        let written = serde_json::to_string(&saved)
            .map_err(std::io::Error::other)
            .and_then(|text| replace_file(file, &text, &self.saved_access));
        match written {
            Ok(()) => self.last_saved = (key, ticks),
            Err(e) => {
                tracing::warn!(path = %file.display(), error = %e, "could not save the state")
            }
        }
    }

    /// The state as it is saved at interrupt time `ticks`, its own time
    /// still unset.
    fn to_saved(&self, ticks: u64) -> Saved {
        let now = std::time::Instant::now();
        let mut shown: Vec<SavedShown> = self
            .shown_since
            .iter()
            .map(|((session, window), &(state, t))| SavedShown {
                session: session.clone(),
                window: *window,
                state,
                since: ticks.saturating_sub(
                    u64::try_from(now.duration_since(t).as_nanos() / 100).unwrap_or(u64::MAX),
                ),
            })
            .collect();
        // In a set order, so a state that did not change saves the same.
        shown.sort_by(|a, b| (&a.session, a.window).cmp(&(&b.session, b.window)));
        let mut processes: Vec<SavedProcess> = self
            .agent_processes
            .iter()
            .filter_map(|(&pid, a)| {
                Some(SavedProcess {
                    pid,
                    mark: a.mark.clone()?,
                    sessions: a.sessions.iter().cloned().collect(),
                    displaced: self.displaced.get(&pid).cloned().unwrap_or_default(),
                    sure: a.sure,
                })
            })
            .collect();
        processes.sort_by_key(|p| p.pid);
        let mut labels: Vec<(u64, String)> =
            self.labels.iter().map(|(&w, l)| (w, l.clone())).collect();
        labels.sort();
        // By window, so a status line that reports again saves nothing new.
        let mut account_folders = self.usage.terminals().to_vec();
        account_folders.sort();
        Saved {
            boot_id: 0,
            at: 0,
            sign_in: Some(process::session()),
            agents: self.agents.clone(),
            fleets: self
                .fleets
                .iter()
                .map(|f| SavedFleet {
                    name: f.name.clone(),
                    monitor: f.monitor.clone(),
                    slots: f.slots.clone(),
                })
                .collect(),
            shown,
            processes,
            labels,
            session_labels: self.session_labels.iter().cloned().collect(),
            account_folders,
        }
    }

    /// Takes back the state the daemon before this one saved, when it is
    /// from this start of Windows and fresh. Every window in it is checked
    /// again: an agent's must still be a window a hook could name, a fleet's
    /// still a terminal.
    fn restore(&mut self) {
        let Some(own) = &self.state_file else {
            return;
        };
        let file = state_to_read(own, self.legacy_state_file.as_deref());
        let text = match read_while_held(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %file.display(), error = %e, "could not read the saved state");
                return;
            }
        };
        let saved = match serde_json::from_str::<Saved>(&text) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "the saved state does not read, starting clean");
                return;
            }
        };
        let ticks = clock::ticks();
        if !saved.usable(clock::boot_id(), process::session(), ticks) {
            tracing::info!(
                "the saved state is from another start of Windows, another sign-in or too old"
            );
            return;
        }
        self.take_back(saved, ticks, |w| {
            daifuku_win::console::visible_window(w) == Some(w)
        });
        tracing::info!(
            sessions = self.agents.len(),
            fleets = self.fleets.len(),
            "took back the saved state"
        );
    }

    /// Puts `saved` in place at interrupt time `ticks`, keeping only the
    /// agents whose window passes `alive` and whose process still runs, where
    /// it is known, only the fleet terminals that are still terminals, and
    /// only the labels and accounts of terminals that pass `alive`.
    fn take_back(&mut self, saved: Saved, ticks: u64, alive: impl Fn(u64) -> bool) {
        self.agents = saved.agents;
        let gone: Vec<u64> = self
            .agents
            .windows()
            .into_keys()
            .filter(|&w| !alive(w))
            .collect();
        for w in gone {
            self.agents.forget_window(w);
        }
        for p in saved.processes {
            let opened = AgentProcess::open(p.pid);
            let ended = opened.as_ref().is_some_and(|a| a.watch.ended());
            let running = opened.filter(|a| a.mark.as_ref() == Some(&p.mark) && !ended);
            let now = process::started(p.pid).map(|at| process_mark(p.pid, at, clock::boot_id()));
            let there = || {
                same_process(
                    &p.mark,
                    now.as_deref(),
                    ended,
                    process::snapshot().contains_key(&p.pid),
                )
            };
            let (known, _): (Vec<String>, Vec<String>) =
                p.sessions.into_iter().partition(|s| self.agents.knows(s));
            match running {
                Some(mut a) if !known.is_empty() => {
                    a.sessions.extend(known);
                    a.sure = p.sure;
                    self.agent_processes.insert(p.pid, a);
                    if !p.displaced.is_empty() {
                        self.displaced.insert(p.pid, p.displaced);
                    }
                }
                Some(_) => {}
                // Running, but not this daemon's to watch.
                None if there() => {}
                // It ended while no daemon ran, and its sessions with it.
                None => {
                    // Alive at the save: a resume since, whose hook may start this daemon, comes later.
                    for session in known {
                        self.agents.end_session(&session, saved.at);
                    }
                }
            }
        }
        self.fleets = saved
            .fleets
            .into_iter()
            .map(|f| {
                let mut record = OpenFleet::new(&f.name);
                record.monitor = f.monitor;
                record.slots = f.slots;
                record.prune();
                record
            })
            .collect();
        self.drop_closed_fleets();
        self.labels = saved
            .labels
            .into_iter()
            .filter(|&(w, _)| alive(w))
            .collect();
        let skip = saved.session_labels.len().saturating_sub(MAX_SESSIONS);
        self.session_labels = saved.session_labels.into_iter().skip(skip).collect();
        self.usage
            .take_back_terminals(saved.account_folders, &alive);
        let now = std::time::Instant::now();
        self.shown_since = saved
            .shown
            .into_iter()
            .map(|s| {
                let ago = std::time::Duration::from_nanos(
                    ticks.saturating_sub(s.since).saturating_mul(100),
                );
                (
                    (s.session, s.window),
                    (s.state, now.checked_sub(ago).unwrap_or(now)),
                )
            })
            .collect();
        // Drops what was forgotten above and times anything missing from now.
        self.note_states();
    }

    /// Snaps back only the open fleets whose cells moved when the monitors
    /// changed from `before` to what they are now. A terminal
    /// someone minimised or maximised stays so: only a snap they ask for
    /// restores it.
    fn follow_monitors(&mut self, before: &[daifuku_core::monitor::MonitorInfo]) {
        let cursor = daifuku_win::monitor::cursor();
        let open = self.open_fleets();
        let definitions: Vec<_> = self
            .fleets
            .iter()
            .map(|r| self.definition(&r.name))
            .collect();
        for (record, definition) in self.fleets.iter_mut().zip(definitions) {
            if let Some(fleet) = definition
                && fleet::moved(
                    &fleet,
                    &self.config,
                    &open,
                    record,
                    before,
                    &self.monitors,
                    cursor,
                )
            {
                tracing::info!(fleet = %record.name, "monitors changed, snapping the fleet");
                let _ = fleet::snap(&fleet, &self.config, &open, record, false);
            }
        }
        self.drop_closed_fleets();
    }

    /// Lets go of every fleet whose terminals are all closed, so it is no
    /// longer listed as open. Its record holds nothing worth keeping: a fleet
    /// opened again starts from its config, as a new one does. The fleets
    /// that shared a grid with it are snapped into the cells it leaves.
    fn drop_closed_fleets(&mut self) {
        self.drop_closed(process::session_ending());
    }

    /// [`Daemon::drop_closed_fleets`], snapping nothing when the session is
    /// `ending`: every terminal closes then.
    fn drop_closed(&mut self, ending: bool) {
        let before = self.open_fleets();
        self.fleets.retain(|f| f.windows().next().is_some());
        if !ending {
            self.snap_sharing(&before, &[]);
        }
        let before = self.peers.len();
        let open = |w: u64| window::exists(w) && window::class(w) == WINDOW_CLASS;
        let gone: Vec<u64> = self.host_of.keys().copied().collect();
        for w in gone.into_iter().filter(|&w| !open(w)) {
            self.note_went(w);
        }
        self.peers.retain(|p| open(p.window));
        let went: Vec<u64> = self.asked.keys().copied().filter(|&w| !open(w)).collect();
        for w in &went {
            self.keep_asked(*w);
        }
        if self.peers.len() != before || !went.is_empty() {
            self.save_peers();
        }
        // A handle Windows hands to a new window must not bring a label.
        self.labels.retain(|&w, _| window::exists(w));
    }

    /// Lets go of window `w`, which was destroyed: its agents, its cell in a
    /// fleet, its peer, which leaves the peers file, and its label. Says
    /// whether an agent was forgotten.
    fn window_destroyed(&mut self, w: u64) -> bool {
        let forgot = self.agents.forget_window(w);
        if forgot {
            self.note_states();
        }
        for f in &mut self.fleets {
            f.forget(w);
        }
        let peers = self.peers.len();
        self.note_went(w);
        self.peers.retain(|p| p.window != w);
        if self.keep_asked(w) || self.peers.len() != peers {
            self.save_peers();
        }
        self.labels.remove(&w);
        if self.queue.window_closed(w) {
            self.queue.save(&self.saved_access);
        }
        self.residents.retain(|_, r| r.window != w);
        self.left.remove(&w);
        self.seen.remove(&w);
        self.seats.remove(&w);
        self.drop_closed_fleets();
        forgot
    }

    /// What to call terminal `w`: the label of the session it runs, else
    /// the label `daifuku label` or `spawn` gave it while its own session
    /// runs nowhere else, else its fleet's name and its number in the
    /// fleet, a peer in a fleet's cell included.
    fn label_of(&self, w: u64) -> Option<String> {
        if let Some(label) = self
            .sessions_in(w)
            .iter()
            .find_map(|s| self.session_label(s))
        {
            return Some(label.to_owned());
        }
        if let Some(label) = self.labels.get(&w) {
            return Some(label.clone());
        }
        if let Some(label) = self
            .peers
            .iter()
            .find(|p| p.window == w)
            .filter(|p| {
                p.spawn
                    .resume
                    .as_deref()
                    .and_then(|s| self.agents.session_window(s))
                    .is_none_or(|other| other == w)
            })
            .and_then(|p| p.spawn.label.clone())
        {
            return Some(label);
        }
        self.fleets.iter().find_map(|f| {
            f.slots
                .iter()
                .position(|s| *s == Some(w))
                .map(|i| format!("{} {}", f.name, i + 1))
        })
    }

    /// The sessions terminal `w` runs, the one whose state it shows first.
    fn sessions_in(&self, w: u64) -> Vec<String> {
        let mut out: Vec<String> = self
            .agents
            .window_state(w)
            .and_then(|state| shown_session(&self.agents, w, state))
            .into_iter()
            .collect();
        for (id, window, _) in self.agents.sessions() {
            if window == w && !out.iter().any(|s| s == id) {
                out.push(id.to_owned());
            }
        }
        out
    }

    /// The label of `session`: the one it was given outside any peer, else
    /// the label of the peer that runs it.
    fn session_label(&self, session: &str) -> Option<&str> {
        self.session_labels
            .iter()
            .find(|(s, _)| s == session)
            .map(|(_, label)| label.as_str())
            .or_else(|| {
                self.peers
                    .iter()
                    .find(|p| p.spawn.resume.as_deref() == Some(session))
                    .and_then(|p| p.spawn.label.as_deref())
            })
    }

    /// Gives `session` a label outside any peer, or takes it away with
    /// `None`.
    fn set_session_label(&mut self, session: &str, label: Option<String>) {
        self.session_labels.retain(|(s, _)| s != session);
        if let Some(label) = label {
            if self.session_labels.len() >= MAX_SESSIONS {
                self.session_labels.pop_front();
            }
            self.session_labels.push_back((session.to_owned(), label));
        }
    }

    /// Takes away the label `session` has outside any peer, and returns it.
    fn take_session_label(&mut self, session: &str) -> Option<String> {
        let i = self.session_labels.iter().position(|(s, _)| s == session)?;
        self.session_labels.remove(i).map(|(_, label)| label)
    }

    /// Takes away the labels of `sessions`, a peer's included.
    fn drop_session_labels(&mut self, sessions: &[String]) {
        self.session_labels
            .retain(|(s, _)| !sessions.iter().any(|other| other == s));
        let mut changed = false;
        for p in &mut self.peers {
            if p.spawn.label.is_some()
                && p.spawn
                    .resume
                    .as_ref()
                    .is_some_and(|r| sessions.contains(r))
            {
                p.spawn.label = None;
                changed = true;
            }
        }
        if changed {
            self.save_peers();
        }
    }

    /// Notes `session` as the one peer `i` runs now. The peer's label stays
    /// with the session it named when the peer moves on to another, which
    /// brings its own label, if it has one.
    fn peer_moved_on(&mut self, i: usize, session: &str) {
        let carried = self.take_session_label(session);
        let spawn = &mut self.peers[i].spawn;
        match spawn.resume.replace(session.to_owned()) {
            Some(left) if left != session => {
                let label = std::mem::replace(&mut spawn.label, carried);
                self.set_session_label(&left, label);
            }
            _ => {
                if spawn.label.is_none() {
                    spawn.label = carried;
                }
            }
        }
    }

    /// Gives terminal `w` a label, or takes it away with `None`. The label
    /// goes to the session the terminal runs, or else to the first one that
    /// reports from it. A peer's label is kept with it across a restart.
    fn label(&mut self, w: u64, label: Option<&str>) -> Response {
        if let Some(text) = label
            && let Some(problem) = (Spawn {
                label: Some(text.to_owned()),
                ..Spawn::default()
            })
            .problem()
        {
            return Response::error(problem);
        }
        if !window::exists(w) {
            return Response::error(format!("there is no window {w:#010x}"));
        }
        let mut sessions = self.sessions_in(w);
        if let Some(i) = self.peers.iter().position(|p| p.window == w) {
            sessions.extend(self.peers[i].spawn.resume.clone());
            self.drop_session_labels(&sessions);
            self.peers[i].spawn.label = label.map(str::to_owned);
            self.save_peers();
            return Response::ok();
        }
        self.drop_session_labels(&sessions);
        self.labels.remove(&w);
        match (label, sessions.first()) {
            (Some(text), Some(session)) => self.set_session_label(session, Some(text.to_owned())),
            (Some(text), None) => {
                self.labels.insert(w, text.to_owned());
            }
            (None, _) => {}
        }
        Response::ok()
    }

    /// Notes `session` as the one peer window `w` runs now, so the peer
    /// resumes it after a restart of Windows.
    ///
    /// The hook pipe is open to every process of the user, and `restore`
    /// runs the session in an administrator terminal. So a session is kept
    /// only when it can go into a command line, and only from `agent`, the
    /// process the hook ran under, when that process is in the peer's own
    /// terminal: its console leads to `w`. A process of the user outside the
    /// peer cannot be under the peer's agent, and one that is not elevated
    /// cannot reach an administrator peer's console.
    fn note_peer_session(&mut self, w: u64, session: &str, agent: Option<u32>) {
        if !peer::session_id_ok(session) {
            return;
        }
        let i = self.peers.iter().position(|p| p.window == w);
        if i.is_none() && self.opened_late(w, session, agent) {
            return;
        }
        let cell = if i.is_none() {
            self.resuming_cell(w)
        } else {
            None
        };
        if i.is_none() && cell.is_none() {
            return;
        }
        if i.is_some_and(|i| self.peers[i].spawn.resume.as_deref() == Some(session)) {
            return;
        }
        if !agent.is_some_and(|a| self.desk.holds(a, w)) {
            // Every hook of a fleet terminal comes here until one can be
            // placed, so only a peer's is worth a warning.
            if i.is_some() {
                tracing::warn!(
                    window = format!("{w:#x}"),
                    "a hook outside the peer named its session; kept the old one"
                );
            } else {
                tracing::debug!(
                    window = format!("{w:#x}"),
                    "a hook outside the fleet terminal named its session; not kept"
                );
            }
            return;
        }
        if let Some(i) = i {
            self.peer_moved_on(i, session);
        } else if let Some((fleet, n, directory)) = cell {
            // A terminal of a fleet that resumes becomes a peer in its cell,
            // kept as `daifuku spawn` keeps one.
            tracing::info!(window = format!("{w:#x}"), %fleet, cell = n, "kept a fleet terminal with its session");
            let carried = self.take_session_label(session);
            let label = self.labels.remove(&w).or(carried);
            self.peers.push(Peer {
                window: w,
                spawn: Spawn {
                    directory,
                    label,
                    resume: Some(session.to_owned()),
                    fleet: Some(fleet),
                    cell: Some(peer::Cell::At(n)),
                    adopted: true,
                    ..Spawn::default()
                },
            });
        }
        self.save_peers();
    }

    /// The fleet window `w` is a terminal of, its cell numbered from one and
    /// the folder it started in, when that fleet resumes its sessions.
    fn resuming_cell(&self, w: u64) -> Option<(String, u32, PathBuf)> {
        self.fleets.iter().find_map(|record| {
            let slot = record.slots.iter().position(|s| *s == Some(w))?;
            let fleet = self.config.fleet(&record.name).filter(|f| f.resume)?;
            let n = slot + 1;
            // Its sessions belong to the folder it started in, which a
            // folder made or taken away since would change.
            let directory = record.folders.iter().find(|(f, _)| *f == w).map_or_else(
                || fleet::directory(fleet, n, fleet::as_user(fleet, self.elevated)),
                |(_, d)| d.clone(),
            );
            Some((fleet.name.clone(), u32::try_from(n).ok()?, directory))
        })
    }

    /// Whether fleet `name` keeps its terminals with their sessions.
    fn resumes(&self, name: Option<&str>) -> bool {
        name.and_then(|n| self.config.fleet(n))
            .is_some_and(|f| f.resume)
    }

    /// Lets go of the terminals waiting to be restored that a fleet kept
    /// for resuming, once that fleet no longer resumes or is gone.
    /// Not while the daemon runs on the built-in config, as after it started
    /// with a file it could not use: that file may resume them again.
    fn drop_unresumed(&mut self) {
        if self.on_defaults() {
            return;
        }
        let before = self.dormant.len() + self.closed.len();
        let config = &self.config;
        let keep = |s: &Spawn| {
            !s.adopted
                || s.fleet
                    .as_deref()
                    .and_then(|n| config.fleet(n))
                    .is_some_and(|f| f.resume)
        };
        self.dormant.retain(keep);
        self.closed.retain(keep);
        if self.dormant.len() + self.closed.len() != before {
            self.save_peers();
        }
    }

    /// Opens the terminals of `fleet` that wait to be restored, dormant or
    /// closed with the fleet, each in its own cell resuming its session,
    /// lowest cell first. Opening a fleet that resumes does this first, so
    /// its other cells are the only ones that start afresh. One whose cell
    /// is past the fleet's count, or holds a terminal already, stays for
    /// `daifuku restore`. One that fails to open goes on waiting and its cell
    /// stays empty: what stops it, such as a drive not there yet, says
    /// nothing about its session. With a terminal still to show, no other
    /// starts, as its window would be taken for the next one's.
    fn resume_cells(&mut self, fleet: &daifuku_core::config::Fleet) -> Resumed {
        self.drop_unresumed();
        let of_fleet = |s: &Spawn| {
            let name = s.fleet.as_deref();
            name.is_some_and(|f| f.eq_ignore_ascii_case(&fleet.name))
        };
        if self.undecided().iter().any(|s| of_fleet(s)) {
            return Resumed {
                notes: vec![JUST_WENT.to_owned()],
                kept: every_cell(fleet),
            };
        }
        let mut waiting: Vec<(u32, Spawn)> = self
            .dormant
            .iter()
            .chain(&self.closed)
            .filter(|s| of_fleet(s))
            .filter_map(|s| Some((s.cell?.number()?, s.clone())))
            .collect();
        if waiting.is_empty() {
            return self.hold_cells(fleet).unwrap_or_default();
        }
        if let Some(message) = self.still_opening() {
            return Resumed {
                notes: vec![message],
                kept: every_cell(fleet),
            };
        }
        waiting.sort_by_key(|(n, _)| *n);
        let mut notes = Vec::new();
        let mut kept = Vec::new();
        for (n, spawn) in waiting {
            if let Some(running) = self.running(&spawn) {
                tracing::info!(fleet = %fleet.name, %running, "not resuming a cell");
                self.forget_waiting(&spawn);
                continue;
            }
            let taken = self
                .fleets
                .iter()
                .find(|r| r.name.eq_ignore_ascii_case(&fleet.name))
                .and_then(|r| {
                    let slot = usize::try_from(n).ok()?.checked_sub(1)?;
                    r.slots.get(slot).copied().flatten()
                })
                .is_some_and(window::exists);
            if n == 0 || n > fleet.count || taken {
                notes.push(format!(
                    "cell {n} is not free for session {}, so `daifuku restore` opens it beside the fleet",
                    spawn.resume.as_deref().unwrap_or_default()
                ));
                continue;
            }
            if let Response::Error { message } = self.spawn(&spawn, true) {
                tracing::warn!(fleet = %fleet.name, cell = n, %message, "could not resume a cell");
                notes.push(format!("cell {n} stays empty: {message}"));
                kept.extend(usize::try_from(n - 1));
                if self.openings.iter().any(|o| o.spawn == spawn) {
                    kept = every_cell(fleet);
                    break;
                }
                continue;
            }
            self.forget_waiting(&spawn);
        }
        if !kept.is_empty() {
            notes.push(self.how_to_forget());
        }
        self.save_peers();
        Resumed { notes, kept }
    }

    /// How to let go of what waits to be restored, and how much that is.
    fn how_to_forget(&self) -> String {
        let all = self.dormant.len() + self.closed.len();
        let what = if all == 1 {
            "the one waiting session".to_owned()
        } else {
            format!("all {all} waiting sessions")
        };
        format!("`daifuku restore --forget` lets go of {what}")
    }

    /// Starts nothing in `fleet` right after a terminal that did not show in
    /// time: its window would be taken for the next one's.
    fn hold_cells(&mut self, fleet: &daifuku_core::config::Fleet) -> Option<Resumed> {
        Some(Resumed {
            notes: vec![self.just_started()?],
            kept: every_cell(fleet),
        })
    }

    /// What to say while a window may still come up that is not the one of
    /// the terminal started next. Later than an agent takes to start, only
    /// the sessions that wait are held back: [`Daemon::still_opening`].
    fn just_started(&mut self) -> Option<String> {
        let message = self.still_opening()?;
        self.openings
            .iter()
            .any(|o| o.waited() < STARTING)
            .then_some(message)
    }

    /// What to say while a terminal started earlier has yet to show, `None`
    /// once every one is settled.
    fn still_opening(&mut self) -> Option<String> {
        self.settle_openings();
        let o = self.openings.first()?;
        let session = o.spawn.resume.as_deref().unwrap_or_default();
        Some(if o.waited() < STARTING {
            format!("session {session} is still opening, so nothing else starts yet")
        } else {
            format!(
                "session {session} may run in a terminal that opened late: close that terminal, then try again"
            )
        })
    }

    /// Notes the shells that can be the own one of a terminal that has yet to
    /// show: the ones that came since it was started, for as long as [`LATE`].
    /// `now` takes in what runs at this moment however late it is, for a
    /// daemon that was not there to see them come.
    fn note_shells(&mut self, now: bool) {
        if !self.openings.iter().any(|o| now || o.waited() < LATE) {
            return;
        }
        let shells = self.desk.shells();
        for o in &mut self.openings {
            if now || o.waited() < LATE {
                let new = shells.iter().map(|(_, mark)| mark);
                o.own
                    .extend(new.filter(|m| !o.started.shells.contains(m)).cloned());
            }
        }
    }

    /// Lets go of every terminal that was started and will not show any more:
    /// an agent's usual time to start passed, and no shell runs that can be
    /// its own. Done when someone asks for a terminal, as finding out which
    /// window a shell is in takes a moment.
    fn settle_openings(&mut self) {
        if self.openings.is_empty() {
            return;
        }
        self.note_shells(false);
        let shells = self.desk.shells();
        // One an agent reported from is not the one looked for.
        let agents: Vec<u32> = self
            .residents
            .values()
            .flat_map(|r| r.chain.iter().map(|&(pid, _)| pid))
            .collect();
        let all = self.openings.len();
        // One let go of meanwhile holds nothing back.
        let waits = |s: &Spawn| self.dormant.contains(s) || self.closed.contains(s);
        let desk = &self.desk;
        self.openings.retain(|o| {
            let runs = || {
                shells.iter().any(|(pid, mark)| {
                    let old = |w: &u64| window::exists(*w) && desk.holds(*pid, *w);
                    o.own.contains(mark)
                        && !agents.contains(pid)
                        && !o.started.before.iter().any(old)
                })
            };
            waits(&o.spawn) && (o.waited() < STARTING || runs())
        });
        if self.openings.len() != all {
            tracing::info!("a terminal that did not show in time will not any more");
            self.save_peers();
        }
    }

    /// Takes in the terminal of a session that did not show in time, once
    /// its `agent` reports `session` from window `w`: it no longer waits, and
    /// goes into its cell. False when `session` is no such one, or runs in a
    /// window that was there before.
    fn opened_late(&mut self, w: u64, session: &str, agent: Option<u32>) -> bool {
        let Some(i) = self.openings.iter().position(|o| {
            o.spawn.resume.as_deref() == Some(session) && !o.started.before.contains(&w)
        }) else {
            return false;
        };
        if !agent.is_some_and(|a| self.desk.holds(a, w)) {
            return false;
        }
        let spawn = self.openings.remove(i).spawn;
        tracing::info!(
            window = format!("{w:#x}"),
            "a terminal that did not show in time is here"
        );
        self.forget_waiting(&spawn);
        let cell = spawn.cell.and_then(peer::Cell::number);
        let seat = spawn.fleet.clone().zip(cell);
        self.peers.push(Peer { window: w, spawn });
        if let Some((fleet, cell)) = seat {
            let name = fleet.clone();
            self.rejoin_fleets(vec![(w, FleetCell { fleet, cell })]);
            self.snap_one(&name);
        }
        self.save_peers();
        true
    }

    /// Writes the peers, open and dormant, to [`Daemon::peers_file`]. Not
    /// while the session ends: its terminals close then, and the file must
    /// keep them for `daifuku restore`.
    fn save_peers(&self) {
        let Some(file) = &self.peers_file else {
            return;
        };
        if process::session_ending() {
            return;
        }
        let boot_id = clock::boot_id();
        let sign_in = Some(process::session());
        let opening = |spawn: &Spawn| {
            let o = self.openings.iter().find(|o| o.spawn == *spawn)?;
            Some(o.started.clone())
        };
        let kept = KeptFile {
            boot_id,
            dormant_boot_id: self.dormant_boot_id,
            peers: self
                .peers
                .iter()
                .map(|p| Kept {
                    spawn: p.spawn.clone(),
                    window: p.window,
                    boot_id,
                    closed_with_fleet: false,
                    in_cell: self
                        .cell_of(p.window)
                        .or_else(|| self.seats.get(&p.window).cloned()),
                    sign_in,
                    asked: self.asked.contains_key(&p.window),
                    opening: None,
                })
                .chain(
                    self.asked
                        .iter()
                        .filter(|(w, _)| !self.peers.iter().any(|p| p.window == **w))
                        .map(|(&window, spawn)| Kept {
                            spawn: spawn.clone(),
                            window,
                            boot_id,
                            closed_with_fleet: true,
                            in_cell: None,
                            sign_in,
                            asked: true,
                            opening: None,
                        }),
                )
                .chain(self.dormant.iter().map(|spawn| Kept {
                    spawn: spawn.clone(),
                    window: 0,
                    boot_id: self.dormant_boot_id,
                    closed_with_fleet: false,
                    in_cell: None,
                    sign_in: opening(spawn).and(sign_in),
                    asked: false,
                    opening: opening(spawn),
                }))
                // Not known yet whether it was closed by hand: kept until then.
                .chain(
                    self.went
                        .iter()
                        .filter_map(|g| g.spawn.as_ref())
                        .map(|spawn| Kept {
                            spawn: spawn.clone(),
                            window: 0,
                            boot_id,
                            closed_with_fleet: true,
                            in_cell: None,
                            sign_in: None,
                            asked: false,
                            opening: None,
                        }),
                )
                .chain(self.closed.iter().map(|spawn| Kept {
                    spawn: spawn.clone(),
                    window: 0,
                    boot_id,
                    closed_with_fleet: true,
                    in_cell: None,
                    sign_in: opening(spawn).and(sign_in),
                    asked: false,
                    opening: opening(spawn),
                }))
                .collect(),
        };
        let written = serde_json::to_string_pretty(&kept)
            .map_err(std::io::Error::other)
            .and_then(|text| replace_file(file, &text, &self.saved_access));
        let failed = written.is_err();
        if let Err(e) = written
            && !self.peers_unsaved.get()
        {
            tracing::warn!(path = %file.display(), error = %e, "could not save the peers, trying again");
        }
        self.peers_unsaved.set(failed);
    }

    /// Saves the peers and the tasks again where the last save failed, as
    /// while a scanner or a backup tool held the file.
    fn save_again(&self) {
        if self.peers_unsaved.get() {
            self.save_peers();
        }
        self.queue.save_again(&self.saved_access);
    }

    /// The fleet and the cell terminal `w` is in, if it is in one.
    fn cell_of(&self, w: u64) -> Option<FleetCell> {
        self.fleets.iter().find_map(|f| {
            let i = f.slots.iter().position(|s| *s == Some(w))?;
            Some(FleetCell {
                fleet: f.name.clone(),
                cell: u32::try_from(i + 1).ok()?,
            })
        })
    }

    /// Reads [`Daemon::peers_file`]: a peer whose terminal is still open,
    /// as after an install, is open again, and back in the cell of its
    /// fleet it was in; one that was open when Windows last stopped is
    /// dormant, when it has a session to resume, and one a sign-out closed
    /// waits like those closed with their fleet. Peers from any start of
    /// Windows before that are dropped, as is one closed in this sign-in
    /// while no daemon ran. Written back at once, so the file says
    /// which start of Windows its dormant peers are from.
    ///
    /// A file that is there but does not read, held by another program for
    /// longer than [`read_while_held`] waits or written by a version this one
    /// cannot read, stays as it is: this run keeps its peers in memory only,
    /// as saving would lose the ones in it.
    fn load_peers(&mut self) {
        let Some(file) = self.peers_file.clone() else {
            return;
        };
        let read = match read_while_held(&file) {
            Ok(text) => peer::read_kept(&text).map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => Err(e),
        };
        let kept = match read {
            Ok(kept) => kept,
            Err(e) => {
                tracing::warn!(path = %file.display(), error = %e, "the peers file does not read; it stays as it is and the peers are not saved until the daemon starts again");
                self.peers_file = None;
                return;
            }
        };
        let Sorted {
            open,
            dormant,
            closed,
            asked,
            openings,
            from: dormant_boot_id,
        } = sort_kept(kept, clock::boot_id(), process::session(), |w| {
            window::exists(w) && window::class(w) == WINDOW_CLASS
        });
        let mut seats = Vec::new();
        self.peers = open
            .into_iter()
            .map(|(window, spawn, in_cell)| {
                seats.extend(in_cell.map(|c| (window, c)));
                Peer { window, spawn }
            })
            .collect();
        self.dormant = dormant;
        self.dormant_boot_id = dormant_boot_id;
        self.closed = closed;
        self.asked = asked.into_iter().collect();
        self.openings = openings;
        self.note_shells(true);
        self.rejoin_fleets(seats);
        self.drop_unresumed();
        self.save_peers();
        tracing::info!(
            open = self.peers.len(),
            dormant = self.dormant.len(),
            "read the peers"
        );
    }

    /// Puts each peer read back open that was in a cell of a fleet back in
    /// that cell, when the fleets taken back do not hold it already. A save
    /// of the fleets is taken back only while it is a few minutes old, the
    /// peers whenever their terminal is still open: outside its fleet, a
    /// peer would get a terminal opened over it by the fleet's key, and stay
    /// open when the fleet closes.
    fn rejoin_fleets(&mut self, seats: Vec<(u64, FleetCell)>) {
        let before = self.open_fleets();
        self.held(|d| d.rejoin_each(seats));
        self.snap_sharing(&before, &[]);
    }

    /// Keeps the cell of the peer in window `w`, which it could not take back,
    /// while the config in use is not the one in the file. With that one in use
    /// the fleet or the cell is really gone.
    fn hold_seat(&mut self, w: u64, seat: FleetCell) {
        if self.config_error.is_some() {
            self.seats.insert(w, seat);
        }
    }

    /// [`Daemon::rejoin_fleets`] for each seat, leaving the snap to it.
    fn rejoin_each(&mut self, seats: Vec<(u64, FleetCell)>) {
        for (w, seat) in seats {
            if self.fleets.iter().any(|f| f.slots.contains(&Some(w))) {
                continue;
            }
            let Some(definition) = self.definition(&seat.fleet) else {
                self.hold_seat(w, seat);
                continue;
            };
            let before = self.open_fleets();
            let mut record = self
                .fleets
                .iter()
                .position(|f| f.name.eq_ignore_ascii_case(&definition.name))
                .map_or_else(
                    || OpenFleet::new(&definition.name),
                    |i| self.fleets.remove(i),
                );
            let window = format!("{w:#x}");
            let open = self.open_fleets();
            match fleet::rejoin(&definition, &self.config, &open, &mut record, w, seat.cell) {
                Ok(true) => {
                    tracing::info!(%window, fleet = %definition.name, cell = seat.cell, "a peer is back in its cell");
                }
                Ok(false) => {
                    tracing::info!(%window, fleet = %definition.name, cell = seat.cell, "a peer's cell is taken, it stays beside its fleet");
                    self.hold_seat(w, seat);
                }
                Err(e) => {
                    tracing::warn!(%window, error = %e, "could not put a peer back in its fleet");
                }
            }
            self.keep_fleet(record, &before);
        }
    }

    /// Opens the dormant peers again, each resuming its session in its own
    /// folder; or with `dry_run` only lists them, and with `forget` drops
    /// them.
    fn restore_peers(&mut self, dry_run: bool, forget: bool) -> Response {
        let listed = |s: &Spawn, window: Option<u64>, error: Option<String>| RestoredPeer {
            label: s.label.clone(),
            directory: s.directory.display().to_string(),
            session_id: s.resume.clone().unwrap_or_default(),
            window,
            error,
        };
        self.look_now();
        let undecided: Vec<RestoredPeer> = self
            .undecided()
            .into_iter()
            .map(|s| listed(s, None, Some(JUST_WENT.to_owned())))
            .collect();
        if dry_run || forget {
            let peers = self
                .dormant
                .iter()
                .chain(&self.closed)
                .map(|s| listed(s, None, None))
                .chain(undecided)
                .collect();
            if forget && !dry_run {
                self.went.clear();
                self.dormant.clear();
                self.closed.clear();
                self.openings.clear();
                self.save_peers();
            }
            return Response::Restored { peers };
        }
        // Each stays dormant until it is open, so a daemon that stops part
        // way loses none of the rest.
        let waiting: Vec<Spawn> = self.dormant.iter().chain(&self.closed).cloned().collect();
        let mut peers: Vec<Option<RestoredPeer>> = waiting.iter().map(|_| None).collect();
        // Those that had a cell open first, so a peer without one cannot take it.
        let mut order: Vec<usize> = (0..waiting.len()).collect();
        order.sort_by_key(|&i| waiting[i].cell.is_none());
        // Snapped once at the end, so a fleet open already moves once.
        let before = self.open_fleets();
        self.held(|d| {
            for i in order {
                let spawn = &waiting[i];
                if let Some(message) = d.still_opening() {
                    peers[i] = Some(listed(spawn, None, Some(message)));
                    continue;
                }
                if let Some(running) = d.running(spawn) {
                    peers[i] = Some(listed(spawn, None, Some(running)));
                    d.forget_waiting(spawn);
                    continue;
                }
                match d.spawn(spawn, true) {
                    Response::Spawned { window, .. } => {
                        peers[i] = Some(listed(spawn, Some(window), None));
                        d.forget_waiting(spawn);
                    }
                    Response::Error { message } => {
                        peers[i] = Some(listed(spawn, None, Some(message)));
                    }
                    _ => {}
                }
            }
        });
        self.snap_sharing(&before, &[]);
        self.save_peers();
        Response::Restored {
            peers: peers.into_iter().flatten().chain(undecided).collect(),
        }
    }

    /// Lets go of one peer waiting to be restored, dormant or closed with
    /// its fleet.
    fn forget_waiting(&mut self, spawn: &Spawn) {
        if let Some(i) = self.dormant.iter().position(|d| d == spawn) {
            self.dormant.remove(i);
        } else if let Some(i) = self.closed.iter().position(|d| d == spawn) {
            self.closed.remove(i);
        }
    }

    /// Keeps the peers among `asked`, terminals a fleet close asked to go,
    /// whose terminals went, for `daifuku restore`: closed with their fleet,
    /// not by hand. Only those with a session to resume, as a new session
    /// in their folder would not be theirs.
    fn keep_closed_peers(&mut self, asked: &[u64]) {
        let mut kept = false;
        let mut i = 0;
        while i < self.peers.len() {
            let w = self.peers[i].window;
            if asked.contains(&w) && !window::exists(w) {
                let peer = self.peers.remove(i);
                self.asked.remove(&w);
                if self.restorable(&peer.spawn) {
                    self.keep_closed(peer.spawn);
                    kept = true;
                }
            } else {
                i += 1;
            }
        }
        // One still open is kept once it goes, also by the next daemon.
        if kept || !self.asked.is_empty() {
            self.save_peers();
        }
    }

    /// Watches the Windows Terminal process of every terminal of ours, so that
    /// its end is known once the windows went.
    fn note_hosts(&mut self) {
        let ours: std::collections::BTreeSet<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .collect();
        // One that went is for the sweep to note.
        self.host_of
            .retain(|w, _| ours.contains(w) || !window::exists(*w));
        for w in ours {
            let host = window::pid(w);
            let moved = host != 0 && self.host_of.insert(w, host) != Some(host);
            if moved
                && let std::collections::hash_map::Entry::Vacant(e) = self.hosts.entry(host)
                && let Some(watch) = process::Watch::open(host)
            {
                e.insert(watch);
            }
        }
        let (host_of, went) = (&self.host_of, &self.went);
        self.hosts
            .retain(|h, _| host_of.values().any(|x| x == h) || went.iter().any(|g| g.host == *h));
    }

    /// Notes the terminal in window `w`, which is going, to see whether it
    /// went with its Windows Terminal. One asked to close is kept already, and
    /// one whose agent ended before has nothing left to open again.
    fn note_went(&mut self, w: u64) {
        let Some(host) = self.host_of.remove(&w) else {
            return;
        };
        if self.asked.contains_key(&w) || self.left.contains_key(&w) {
            return;
        }
        let peer = self.peers.iter().find(|p| p.window == w);
        let spawn = peer.map(|p| p.spawn.clone()).filter(|s| self.restorable(s));
        self.went.push(Went {
            host,
            spawn,
            looked: false,
        });
    }

    /// Keeps the peers whose Windows Terminal ended under them, by a fault or
    /// an update, for `daifuku restore`, and lets go of the ones closed by
    /// hand: see [`died`]. The process outlives its last window for a moment,
    /// so each is looked at twice.
    fn settle_went(&mut self) {
        self.look_at_went(true);
    }

    /// Decides what is sure by now, for a command that comes before the next
    /// sweep and even before the events of the windows that went.
    fn look_now(&mut self) {
        let gone = |w: &u64| !window::exists(*w);
        let gone: Vec<u64> = self.host_of.keys().copied().filter(gone).collect();
        let mut agents = false;
        for w in gone {
            agents |= self.window_destroyed(w);
        }
        if agents {
            self.refresh_borders();
        }
        self.look_at_went(false);
    }

    /// [`Daemon::settle_went`]; without `sweep` it counts as no look.
    fn look_at_went(&mut self, sweep: bool) {
        let went = std::mem::take(&mut self.went);
        if went.is_empty() {
            return;
        }
        let of = |host: u32| went.iter().filter(|g| g.host == host).count();
        let mut keep = Vec::new();
        let mut later = Vec::new();
        for g in &went {
            let watch = self.hosts.get(&g.host);
            let ended = watch.is_some_and(process::Watch::ended);
            let code = watch.and_then(process::Watch::exit_code);
            if died(ended, code, of(g.host)) {
                keep.extend(g.spawn.clone());
            } else if !ended && !(sweep && g.looked) {
                later.push(Went {
                    host: g.host,
                    spawn: g.spawn.clone(),
                    looked: sweep || g.looked,
                });
            }
        }
        self.went = later;
        for spawn in keep {
            tracing::info!(session = ?spawn.resume, "a terminal went with its Windows Terminal, kept for restore");
            self.keep_closed(spawn);
        }
        self.save_peers();
    }

    /// The sessions of terminals that went together a moment ago and may have
    /// gone with their Windows Terminal. One that went alone was closed by
    /// hand, as far as anyone can tell.
    fn undecided(&self) -> Vec<&Spawn> {
        let of = |host: u32| self.went.iter().filter(|g| g.host == host).count();
        self.went
            .iter()
            .filter(|g| of(g.host) > 1)
            .filter_map(|g| g.spawn.as_ref())
            .collect()
    }

    /// Whether a peer closed with its fleet is kept for `daifuku restore`:
    /// one with a session to resume, and one a fleet kept only while that
    /// fleet resumes. Not known while the daemon runs on the built-in config,
    /// so it is kept then, as [`Daemon::drop_unresumed`] does.
    fn restorable(&self, spawn: &Spawn) -> bool {
        spawn.resume.as_deref().is_some_and(peer::session_id_ok)
            && (!spawn.adopted || self.on_defaults() || self.resumes(spawn.fleet.as_deref()))
    }

    /// Notes the peers among `asked`, terminals just asked to close with
    /// their fleet or by `stop-agents`, with what is kept of each. Worked out
    /// now: by the time a terminal goes, its agent has ended.
    fn note_asked(&mut self, asked: &[u64]) {
        let keep: Vec<(u64, Spawn)> = self
            .peers
            .iter()
            .filter(|p| asked.contains(&p.window) && self.restorable(&p.spawn))
            .map(|p| (p.window, p.spawn.clone()))
            .collect();
        self.asked.extend(keep);
        // Closed on purpose, however their Windows Terminal ends. One that
        // stays open is watched again from the next sweep on.
        self.host_of.retain(|w, _| !asked.contains(w));
    }

    /// Keeps terminal `w`, which went, for `daifuku restore` when it was
    /// asked to close with its fleet. Says whether it was.
    fn keep_asked(&mut self, w: u64) -> bool {
        let Some(spawn) = self.asked.remove(&w) else {
            return false;
        };
        tracing::info!(
            window = format!("{w:#x}"),
            "a terminal asked to close went later"
        );
        self.keep_closed(spawn);
        true
    }

    /// Keeps `spawn` for `daifuku restore`, in place of any peer kept before
    /// on its session: restore opens a session once.
    fn keep_closed(&mut self, spawn: Spawn) {
        self.dormant.retain(|d| d.resume != spawn.resume);
        self.closed.retain(|c| c.resume != spawn.resume);
        self.closed.push(spawn);
    }

    /// Why a dormant peer must not be opened again, when its session runs
    /// already: in an open peer, or anywhere an agent reports it from. Two
    /// agents on one session would write over each other.
    fn running(&self, spawn: &Spawn) -> Option<String> {
        let id = spawn.resume.as_deref()?;
        let open = self
            .peers
            .iter()
            .any(|p| p.spawn.resume.as_deref() == Some(id));
        (open || self.agents.knows(id))
            .then(|| format!("session {id} {}", daifuku_core::protocol::RUNS_ALREADY))
    }

    /// Opens one peer as `spawn` asks, from the fleet it names or the first
    /// one, or from the defaults when the config has no fleet.
    ///
    /// `restoring` is set for a peer `daifuku restore` opens again. One that
    /// asks for a cell when every cell of its fleet has a terminal in it, as
    /// when the fleet was opened afresh in the meantime, then opens beside
    /// the fleet and keeps asking for its cell, rather than not at all.
    fn spawn(&mut self, spawn: &Spawn, restoring: bool) -> Response {
        if let Some(problem) = spawn.problem() {
            return Response::error(problem);
        }
        // Unnamed, the fleet of the terminal the request came from, so an
        // agent's peer signs in where the agent did.
        let named = spawn.fleet.clone().or_else(|| {
            spawn
                .from
                .and_then(|w| self.fleet_of(w))
                .filter(|name| self.config.fleet(name).is_some())
        });
        // Opened again: from the one it took then, while there is one.
        let took = spawn
            .took
            .as_ref()
            .filter(|name| named.is_none() && self.config.fleet(name).is_some());
        let base = match named.as_ref().or(took) {
            Some(name) => match self.config.fleet(name).cloned() {
                Some(f) => f,
                None => {
                    return Response::error(self.no_fleet(name));
                }
            },
            None => self.config.fleets.first().cloned().unwrap_or_default(),
        };
        // Looked for as whoever the terminal runs as: a drive letter of the
        // user's, as `subst` makes, does not exist for an elevated daemon.
        if !spawn.directory.is_absolute()
            || !fleet::folder_exists(&spawn.directory, fleet::as_user(&base, self.elevated))
        {
            return Response::error(format!("there is no folder {}", spawn.directory.display()));
        }
        if !restoring && let Some(message) = self.just_started() {
            return Response::error(message);
        }
        self.drop_closed_fleets();
        let taken: Vec<u64> = self
            .fleets
            .iter()
            .flat_map(OpenFleet::windows)
            .chain(self.peers.iter().map(|p| p.window))
            .collect();
        // A peer in a cell joins its fleet's record, open or not yet, as does
        // one with no place of its own while the fleet is open: it takes a
        // slot of it, placed, snapped and closed with the fleet.
        let before = self.open_fleets();
        let mut record = self
            .fleets
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(&base.name))
            .map_or_else(|| OpenFleet::new(&base.name), |i| self.fleets.remove(i));
        let open = self.open_fleets();
        let spot = match self
            .desk
            .spot(&base, &self.config, &open, spawn, restoring, &mut record)
        {
            Ok(Some(spot)) => spot,
            Ok(None) => {
                let message = fleet::no_free_cell(&base.name, record.slots.len());
                self.keep_fleet(record, &before);
                return Response::error(message);
            }
            Err(e) => {
                self.keep_fleet(record, &before);
                return Response::error(format!("{e:#}"));
            }
        };
        if restoring && spawn.cell.is_some() && !matches!(spot, fleet::Spot::Cell { .. }) {
            tracing::info!(fleet = %base.name, "no free cell for a restored peer, opening it beside");
        }
        self.opening_windows();
        let started = Started {
            ticks: opening_ticks(),
            before: self.desk.terminals(),
            shells: self.desk.shells().into_iter().map(|(_, m)| m).collect(),
        };
        let opened = self
            .desk
            .spawn(&base, &self.config, spawn, self.elevated, &taken, &spot);
        // Kept with the fleet it took, so `restore` opens it in the same one.
        // Unnamed, it is no terminal of that fleet but in a cell of it.
        let mut kept = Spawn {
            took: (named.is_none() && !self.config.fleets.is_empty()).then(|| base.name.clone()),
            fleet: named,
            from: None,
            ..spawn.clone()
        };
        let mut in_fleet = None;
        if let (Ok(window), fleet::Spot::Cell { slot, .. }) = (&opened, &spot) {
            record.slots[*slot] = Some(*window);
            let number = u32::try_from(slot + 1).unwrap_or(u32::MAX);
            kept.cell = Some(peer::Cell::At(number));
            kept.fleet = Some(record.name.clone());
            kept.took = None;
            in_fleet = Some((record.name.clone(), number));
        }
        self.keep_fleet(record, &before);
        match opened {
            Ok(window) => {
                tracing::info!(window = format!("{window:#x}"), label = ?spawn.label, fleet = ?in_fleet, "spawned a peer");
                // The session it resumes brings its label, unless it was
                // given one.
                if let Some(session) = kept.resume.clone() {
                    let carried = self.take_session_label(&session);
                    if kept.label.is_none() {
                        kept.label = carried;
                    }
                }
                let label = kept.label.clone();
                self.peers.push(Peer {
                    window,
                    spawn: kept,
                });
                self.save_peers();
                self.refresh_borders();
                let (fleet, cell) = in_fleet.unzip();
                let (monitor, area) = match spot {
                    fleet::Spot::Area { device, area, .. } => (Some(device), Some(area)),
                    fleet::Spot::Cell { .. } | fleet::Spot::Loose => (None, None),
                };
                Response::Spawned {
                    window,
                    label,
                    fleet,
                    cell,
                    monitor,
                    area,
                }
            }
            Err(e) => {
                if restoring && e.is::<fleet::Late>() {
                    self.openings.push(Opening {
                        spawn: spawn.clone(),
                        started,
                        own: std::collections::BTreeSet::new(),
                    });
                    self.save_peers();
                }
                Response::error(format!("{e:#}"))
            }
        }
    }

    /// The fleet window `w` is a terminal of, or the one the peer in it was
    /// opened for.
    fn fleet_of(&self, w: u64) -> Option<String> {
        self.fleets
            .iter()
            .find(|f| f.slots.contains(&Some(w)))
            .map(|f| f.name.clone())
            .or_else(|| {
                self.peers
                    .iter()
                    .find(|p| p.window == w)
                    .and_then(|p| p.spawn.fleet.clone())
            })
    }

    /// Puts a fleet's record back among the open fleets, when it has a
    /// terminal open. One that was not open `before` takes its cells from
    /// the fleets it shares a grid with, which are snapped into theirs, as
    /// they are into the cells of one that was and now has none.
    fn keep_fleet(&mut self, record: OpenFleet, before: &[String]) {
        let name = record.name.clone();
        if record.windows().next().is_some() {
            self.fleets.push(record);
        }
        self.snap_sharing(before, &[name]);
    }

    /// Sends the borders their end state: one frame per agent window that is
    /// on screen, in its state's colour and at its state's width. A maximised
    /// window gets none: its frame is the whole screen, and a border outside
    /// it would land on the taskbar and the next monitor. Starts or
    /// stops the pulse to match: it runs only while a waiting agent's window
    /// has a frame, so not for one that is minimised or cloaked away. Hooks
    /// the window events borders follow their windows by while there is an
    /// agent to draw around, and unhooks them once there is none.
    fn refresh_borders(&mut self) {
        self.hooks.follow(
            self.borders.is_some() && self.config.border.enabled && !self.agents.is_empty(),
        );
        self.framed = self
            .agents
            .windows()
            .into_iter()
            .filter(|&(w, _)| {
                window::is_shown(w) && !window::is_minimised(w) && !window::is_maximised(w)
            })
            .filter_map(|(w, state)| window::frame(w).map(|rect| (w, state, rect)))
            .collect();
        self.update_warnings();
        self.update_pulse(
            self.framed
                .iter()
                .any(|&(_, state, _)| state == AgentState::Waiting),
        );
        self.paint_borders();
    }

    /// Hands the frames the last [`Daemon::refresh_borders`] measured to the
    /// border thread, a waiting one at the pulse's brightness of the moment.
    /// This alone is a pulse tick: only the waiting colours change, and a
    /// window that moved, changed or went away has already brought a full
    /// pass through its window event.
    fn paint_borders(&self) {
        let Some(borders) = &self.borders else { return };
        let border = &self.config.border;
        let colours = if self.high_contrast {
            access::high_contrast_colours()
        } else {
            border.colours()
        };
        let breath = self
            .pulse_timer
            .map(|_| breath(self.started.elapsed().as_secs_f64()));
        let specs: Vec<BorderSpec> = self
            .framed
            .iter()
            .map(|&(w, state, rect)| {
                // Working or done only: waiting and failed say more.
                let mut colour = match state {
                    AgentState::Working | AgentState::Done if self.warned.contains(&w) => {
                        colours.warning
                    }
                    _ => colours.of(state),
                };
                if state == AgentState::Waiting
                    && let Some(k) = breath
                {
                    colour = dim(colour, k);
                }
                BorderSpec::new(WindowHandle::from_raw(w), rect, colour).with_width(width_for(
                    border,
                    state,
                    self.high_contrast,
                ))
            })
            .collect();
        if let Err(e) = borders.update(None, specs) {
            tracing::warn!(error = %e, "could not update borders");
        }
    }

    /// Starts the pulse timer when a waiting agent has a frame on screen and
    /// the pulse is wanted and allowed, and stops it otherwise. A high
    /// contrast theme holds it still: dimming the theme's own colours takes
    /// away the contrast it is for. It also rests while nobody is at the
    /// desktop, where it would repaint for hours with no one to see it.
    fn update_pulse(&mut self, waiting: bool) {
        let b = &self.config.border;
        let wanted =
            b.enabled && b.pulse && self.animations && !self.high_contrast && !self.away && waiting;
        match (wanted, self.pulse_timer) {
            (true, None) => {
                // SAFETY: a thread timer, killed below or at exit.
                let id = unsafe { SetTimer(None, 0, PULSE_MS, None) };
                self.pulse_timer = (id != 0).then_some(id);
            }
            (false, Some(id)) => {
                // SAFETY: the timer this thread set.
                unsafe {
                    let _ = KillTimer(None, id);
                }
                self.pulse_timer = None;
            }
            _ => {}
        }
    }
}

/// Whether nobody is at the desktop, as Windows tells a program that wants
/// to show a notification: the session is locked, a screen saver is up, or
/// another account was switched to.
fn away() -> bool {
    // SAFETY: no arguments; only reads the state of the session.
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|state| state == QUNS_NOT_PRESENT)
}

/// How bright a waiting border is at `t` seconds: a slow breath between 70 %
/// and full, never off, so the state stays readable at every moment. Dimmer
/// than 70 % takes the colour-blind palette's orange below 3:1 against a dark
/// background.
fn breath(t: f64) -> f64 {
    let phase = (t / PULSE_PERIOD) * std::f64::consts::TAU;
    0.70 + 0.30 * (0.5 + 0.5 * phase.cos())
}

/// The width a state's border is drawn at. With a high contrast theme on,
/// every state has its own width even when `state_widths` is off: the theme
/// picks the colours, and two of them can look alike.
fn width_for(border: &Border, state: AgentState, high_contrast: bool) -> i32 {
    Border {
        state_widths: border.state_widths || high_contrast,
        ..*border
    }
    .width_for(state)
}

/// The fleets opening `fleet` opens, in order: the ones its `with` names
/// first, then `fleet` itself, so with its key it ends up in front and its
/// first terminal has the focus. The others' own `with` is not followed, and a name that is
/// not in the config is skipped.
fn opening_order(
    config: &Config,
    fleet: daifuku_core::config::Fleet,
) -> Vec<daifuku_core::config::Fleet> {
    let mut order: Vec<_> = fleet
        .with
        .iter()
        .filter_map(|other| config.fleet(other).cloned())
        .collect();
    order.push(fleet);
    order
}

/// Whether `name` is one of `names`, which match in any case.
fn listed(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// The `daifuku.exe` in the folder this daemon runs from.
fn demo_exe() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("daifuku.exe"))
}

/// The command a demo terminal runs, `{n}` standing for its number.
fn demo_command(exe: &std::path::Path) -> String {
    format!(
        "& {} demo-agent {{n}}",
        single_quoted(&exe.display().to_string())
    )
}

/// `text` as a PowerShell string in single quotes, which takes everything as
/// written but the quote itself, doubled. PowerShell also reads the
/// typographic single quotes as one, so a folder named O’Neill needs them
/// doubled too.
fn single_quoted(text: &str) -> String {
    let mut out = String::from("'");
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// Of `found`, what agents started in terminals that went, each with its
/// terminal and when it started, ends what still runs once
/// [`LEFTOVER_WAIT`] passed, by process: never a program in `windowed`, or
/// one that shows a window of its own by then, as a browser an agent was
/// the first to open, nor what that started.
fn end_leftovers(
    found: Vec<(u64, process::Proc, u64)>,
    windowed: &mut std::collections::HashSet<u32>,
) -> Vec<Leftover> {
    let runs = |p: &process::Proc, at: u64| process::runs(p.pid, at);
    let start = std::time::Instant::now();
    while found.iter().any(|(_, p, at)| runs(p, *at)) && start.elapsed() < LEFTOVER_WAIT {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    windowed.extend(shown_window_owners());
    let theirs = started_by_spared(&found, windowed, runs);
    found
        .into_iter()
        .filter(|(_, p, _)| !theirs.contains(&p.pid))
        .map(|(w, p, at)| {
            let (ended, reason) = if !runs(&p, at) {
                (false, None)
            } else if let Some(reason) = spared(p.pid, windowed) {
                (false, Some(reason))
            } else {
                match process::end(p.pid, at) {
                    Ok(ended) => (ended, None),
                    Err(e) => (false, Some(daifuku_core::config::io_reason(&e))),
                }
            };
            if ended {
                tracing::info!(pid = p.pid, name = %p.name, "ended what an agent left running");
            }
            Leftover {
                pid: p.pid,
                name: p.name,
                window: w,
                ended,
                reason,
            }
        })
        .collect()
}

/// Why process `pid` is not ended, when it shows a window of its own, as
/// `windowed` lists them.
fn spared(pid: u32, windowed: &std::collections::HashSet<u32>) -> Option<String> {
    windowed
        .contains(&pid)
        .then(|| "it shows a window of its own".to_owned())
}

/// Of `found`, what a program that shows a window of its own, as `windowed`
/// lists them, started, and so on down: left running with it, and left out
/// as [`process::descendants`] leaves it out. A parent counts only when it
/// started no later than its child and, by `runs`, still runs as itself.
fn started_by_spared(
    found: &[(u64, process::Proc, u64)],
    windowed: &std::collections::HashSet<u32>,
    runs: impl Fn(&process::Proc, u64) -> bool,
) -> std::collections::HashSet<u32> {
    let mut theirs = std::collections::HashSet::new();
    loop {
        let before = theirs.len();
        for (_, p, at) in found {
            let spared_parent = found.iter().any(|(_, q, q_at)| {
                q.pid == p.parent
                    && q.pid != p.pid
                    && q_at <= at
                    && ((windowed.contains(&q.pid) && runs(q, *q_at)) || theirs.contains(&q.pid))
            });
            if spared_parent {
                theirs.insert(p.pid);
            }
        }
        if theirs.len() == before {
            return theirs;
        }
    }
}

/// What `close --terminal` says about terminal `name`, once it `closed` or
/// the wait for it ended, with the `leftovers` its agent started: a
/// terminal still open is a failure, as nothing was closed.
fn close_outcome(name: &str, closed: bool, leftovers: &[Leftover]) -> Response {
    if closed {
        let mut said = format!("closed {name}");
        let ended: Vec<String> = leftovers
            .iter()
            .filter(|l| l.ended)
            .map(|l| format!("{} ({})", l.name, l.pid))
            .collect();
        if !ended.is_empty() {
            said.push_str(&format!(
                "; ended what its agent left running: {}",
                ended.join(", ")
            ));
        }
        for l in leftovers {
            if let Some(reason) = &l.reason {
                said.push_str(&format!("; left {} ({}) running: {reason}", l.name, l.pid));
            }
        }
        Response::said(said)
    } else {
        Response::error(format!(
            "asked {name} to close, and it is still open: Windows Terminal may be asking whether to close its tabs"
        ))
    }
}

/// The terminal of `known`, each with its label, that `target` names: its
/// label in any case, which must name one terminal only, else its window,
/// in decimal or as 0x and hex. A label wins, so one that looks like a
/// number, such as `2`, still names its terminal.
fn pick_terminal(target: &str, known: &[(u64, Option<String>)]) -> Result<u64, String> {
    let called: Vec<u64> = known
        .iter()
        .filter(|(_, label)| {
            label
                .as_ref()
                .is_some_and(|l| l.eq_ignore_ascii_case(target))
        })
        .map(|&(w, _)| w)
        .collect();
    match called.as_slice() {
        [w] => return Ok(*w),
        [] => {}
        many => {
            return Err(format!(
                "{} terminals are called `{target}`: name one by its window, {}",
                many.len(),
                many.iter()
                    .map(|w| format!("{w:#010x}"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ));
        }
    }
    match daifuku_core::protocol::window_number(target) {
        Some(n) if known.iter().any(|&(w, _)| w == n) => Ok(n),
        Some(n) => Err(format!("window {n:#010x} is no terminal Daifuku knows")),
        None => Err(format!("no terminal is called `{target}`")),
    }
}

/// What `close` says about fleet `name`, or about every fleet without one:
/// how many terminals closed, and how many are still `open`.
fn closed_message(name: Option<&str>, closed: usize, open: usize) -> String {
    let of = name.map(|n| format!(" of {n}")).unwrap_or_default();
    if open == 0 {
        return format!("closed {}{of}", fleet::terminals_count(closed));
    }
    format!(
        "closed {closed} of {}{of}; Windows Terminal kept {} open, perhaps to ask about closing tabs",
        fleet::terminals_count(closed + open),
        fleet::terminals_count(open)
    )
}

/// What `close` answers: an error while a terminal is still open.
fn closed_answer(name: Option<&str>, closed: usize, open: usize) -> Response {
    let message = closed_message(name, closed, open);
    if open == 0 {
        Response::said(message)
    } else {
        Response::error(message)
    }
}

/// A colour at `k` of its brightness.
fn dim(c: daifuku_core::config::Colour, k: f64) -> daifuku_core::config::Colour {
    let f = |v: u8| {
        // In range: v is at most 255 and k at most 1.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let out = (f64::from(v) * k).round().clamp(0.0, 255.0) as u8;
        out
    };
    daifuku_core::config::Colour::new(f(c.r), f(c.g), f(c.b))
}

/// Now, as the daemon keeps it on disk: with no clock time.
fn now_stamp() -> Stamp {
    Stamp {
        boot_id: clock::boot_id(),
        ticks: clock::ticks(),
    }
}

/// Now, as [`Opening`] counts how long a terminal takes to show. In the tests
/// Windows has been up for two weeks longer than it has: they put a start many
/// hours back, also on a machine that was only just switched on.
fn opening_ticks() -> u64 {
    let longer = if cfg!(test) { 14 * 24 * 3600 } else { 0 };
    clock::ticks() + longer * daifuku_core::saved::TICKS_PER_SECOND
}

/// The wall clock, in seconds since 1970.
fn wall_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The processes that show a top-level window.
fn shown_window_owners() -> std::collections::HashSet<u32> {
    window::top_level()
        .into_iter()
        .filter(|&w| window::is_shown(w))
        .map(window::pid)
        .collect()
}

/// Whether folder `dir` is `folder` or one inside it, as both are on disk:
/// a link inside that leads out is not.
fn inside(folder: &std::path::Path, dir: &std::path::Path) -> bool {
    match (std::fs::canonicalize(folder), std::fs::canonicalize(dir)) {
        (Ok(folder), Ok(dir)) => dir.starts_with(folder),
        _ => false,
    }
}

/// The time now, as `stop_at` rules read it.
fn local_time() -> LocalTime {
    let (weekday, minute) = clock::local_day_and_minute();
    LocalTime {
        now: wall_seconds(),
        weekday,
        minute,
    }
}

/// What an agent is told along with its task. The title is cut short, as
/// the backlog is the user's file and may hold anything.
fn hand_out_text(path: &std::path::Path, task: &daifuku_core::backlog::Task) -> String {
    format!(
        "Daifuku hands you the next task in {}: {}. {}. It is yours now: read its entry in that file and work it. It stays yours until its status there starts with done.",
        path.display(),
        task.id,
        task.title,
    )
}

/// The agent's process a hook named, when the pipe says the hook ran under
/// it: one of the client's ancestors, not the client itself.
fn trusted_agent(named: Option<u32>, sender: &[u32]) -> Option<u32> {
    named.filter(|p| sender.iter().skip(1).any(|s| s == p))
}

/// What still runs in a terminal whose agent ended, each with when it
/// started by `started`, of the processes in `all`: what `chain`, the agent
/// and what it ran under, started, down the process tree, and the members of
/// its group's job, `group`. The job knows a dev server whose parent ended as
/// well, the tree a program that asked to leave the job. A job the group, the
/// last of `chain`, does not run in was made under its name by someone else
/// and is not asked.
fn still_running(
    all: &HashMap<u32, process::Proc>,
    started: impl Fn(u32) -> Option<u64>,
    chain: &[(u32, u64)],
    group: Option<Vec<u32>>,
) -> Vec<(process::Proc, u64)> {
    let ours = |members: &Vec<u32>| chain.last().is_some_and(|(g, _)| members.contains(g));
    let mut still = process::started_by(all, &started, chain, |_| false);
    let members = group.filter(ours).unwrap_or_default();
    still.extend(
        members
            .into_iter()
            .filter_map(|pid| Some((all.get(&pid)?.clone(), started(pid)?)))
            .filter(|(p, at)| !chain.contains(&(p.pid, *at))),
    );
    still.sort_by_key(|(p, _)| p.pid);
    still.dedup_by_key(|(p, _)| p.pid);
    still
}

/// The other shells in the window of a terminal whose agent ended, each with
/// when it started by `started`: in a second tab or pane, someone's own work
/// ends with the window as much as the agent's. Those are the shells in `all`
/// of the window's process `terminal`, which can own other windows too, that
/// are not of `chain` and run in this one as `here` says, or of which it
/// cannot tell.
pub(crate) fn other_shells(
    all: &HashMap<u32, process::Proc>,
    started: impl Fn(u32) -> Option<u64>,
    chain: &[(u32, u64)],
    terminal: u32,
    here: impl Fn(u32) -> Option<bool>,
) -> Vec<(process::Proc, u64)> {
    shells_in(all)
        .into_iter()
        .filter(|pid| all[pid].parent == terminal)
        .filter_map(|pid| Some((all[&pid].clone(), started(pid)?)))
        .filter(|(p, at)| !chain.contains(&(p.pid, *at)))
        .filter(|(p, _)| here(p.pid) != Some(false))
        .collect()
}

/// The agent `agent` and the processes it runs under, each with when it
/// started by `started`, from `sender`, a hook's chain of processes, the
/// hook first: from the agent up to `terminal`, the process that shows its
/// window, left out. `None` when the chain does not lead there, so the
/// agent runs somewhere else, or a start cannot be read.
fn resident_chain(
    agent: u32,
    sender: &[u32],
    terminal: u32,
    started: impl Fn(u32) -> Option<u64>,
) -> Option<Vec<(u32, u64)>> {
    if terminal == 0 {
        return None;
    }
    let from = sender.iter().skip(1).position(|&p| p == agent)? + 1;
    let to = sender[from..].iter().position(|&p| p == terminal)? + from;
    if to == from {
        return None;
    }
    sender[from..to]
        .iter()
        .map(|&pid| started(pid).map(|at| (pid, at)))
        .collect()
}

/// How long after a terminal was started a new shell can still be its own, as
/// long as a save of the state stays fresh. One that comes later is someone
/// else's, who would hold its session back otherwise.
const LATE: std::time::Duration =
    std::time::Duration::from_secs(daifuku_core::saved::FRESH_SECONDS);

/// Every cell of `fleet`, counted from 0.
fn every_cell(fleet: &Fleet) -> Vec<usize> {
    (0..usize::try_from(fleet.count).unwrap_or(0)).collect()
}

/// The shells Windows Terminal runs in `all`. The hosts of its consoles are
/// none.
pub(crate) fn shells_in(all: &HashMap<u32, process::Proc>) -> Vec<u32> {
    let is = |name: &str, exe: &str| name.eq_ignore_ascii_case(exe);
    let shell = |p: &&process::Proc| {
        all.get(&p.parent)
            .is_some_and(|t| is(&t.name, "WindowsTerminal.exe"))
            && !is(&p.name, "OpenConsole.exe")
            && !is(&p.name, "conhost.exe")
    };
    all.values().filter(shell).map(|p| p.pid).collect()
}

/// Whether the process a save names by its `mark` still runs, by the mark of
/// the one that has its id now, `None` when that does not read, whether that
/// one has `ended`, and whether there is one at all, `listed`: one the daemon
/// has no right to ask counts as running. One that ended says when it started
/// for as long as a program holds on to it, and is listed a moment longer.
fn same_process(mark: &str, now: Option<&str>, ended: bool, listed: bool) -> bool {
    !ended && listed && now.is_none_or(|m| m == mark)
}

/// Whether the windows of a Windows Terminal that `gone` at the same moment
/// went because it did: it `ended`, with an error, or with two windows and
/// more. One window that went and took it along was its last, closed by hand.
const fn died(ended: bool, code: Option<u32>, gone: usize) -> bool {
    ended && (gone > 1 || matches!(code, Some(c) if c != 0))
}

/// What to say of terminals that went together a moment ago, while it is not
/// known yet whether their Windows Terminal ended under them.
const JUST_WENT: &str = "its terminals have only just closed, and whether to resume them is not known yet: try again in a few seconds";

/// How long the daemon waits for `daifuku console-window`.
const CONSOLE_HELPER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether process `pid` runs in the terminal that is window `w`: its
/// console, or one of its ancestors', leads there. `None` when that cannot be
/// told, as when the helper does not start or takes too long.
///
/// Asked of `daifuku console-window`, next to the daemon, never found out
/// here: finding out means attaching to the agent's console, and a process
/// attached to a console that closes is ended with it. The helper may end;
/// the daemon must not.
pub(crate) fn in_terminal(pid: u32, w: u64) -> Option<bool> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe()
        .ok()
        .map(|d| d.with_file_name("daifuku.exe"))
        .filter(|e| e.is_file())?;
    let mut helper = std::process::Command::new(exe)
        .args(["console-window", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let start = std::time::Instant::now();
    loop {
        match helper.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < CONSOLE_HELPER_WAIT => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = helper.kill();
                let _ = helper.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = helper.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
    }
    // Nothing said is no other window.
    out.trim().parse::<u64>().ok().map(|found| found == w)
}

/// Whether one of the sessions `left` displaced, other than `session`, has not
/// ended and so may still have its place back.
fn waits(left: &[(String, u64)], session: &str) -> bool {
    left.iter().any(|(s, at)| *at != u64::MAX && s != session)
}

/// The session whose state window `w` shows as `state`: of the sessions in
/// it, the latest to enter that state.
fn shown_session(agents: &Agents<u64>, w: u64, state: AgentState) -> Option<String> {
    agents.latest_in(w, state).map(str::to_owned)
}

/// Sorts the peers read from `file` into the ones still open, by their
/// window, the dormant ones, the ones closed with their fleet in this start
/// of Windows, and the start of Windows the dormant ones are from.
///
/// A peer is open when it was saved in the start of Windows `boot_id` names,
/// and its window passes `alive`. A file from a version that kept the start
/// as a clock time names none, nor does a start whose id does not read: then
/// a peer is open when its window passes `alive`, and none is dormant or
/// closed with its fleet. Dormant are the
/// peers of one start of Windows only: the one the file was written in when
/// that was an earlier one, as after a restart; else, as after a daemon
/// restart, the one its dormant peers were already from. A peer closed with
/// its fleet in this start of Windows stays closed with it, one from the
/// start before is dormant. One that was open in an earlier sign-in than
/// `sign_in` of this start of Windows went with the sign-out, not by hand:
/// it stays as those closed with their fleet do, and so does one that is
/// gone when either sign-in does not read. One asked to close with its fleet
/// that went since is closed with it. Of all these, only the ones with a
/// session to resume. Everything else is dropped: older peers, and peers of
/// this sign-in whose terminal closed otherwise.
fn sort_kept(file: KeptFile, boot_id: u64, sign_in: u32, alive: impl Fn(u64) -> bool) -> Sorted {
    let known = boot_id != 0 && file.boot_id != 0;
    let from = if !known {
        0
    } else if file.boot_id == boot_id {
        file.dormant_boot_id
    } else {
        file.boot_id
    };
    let mut open = Vec::new();
    let mut dormant = Vec::new();
    let mut closed = Vec::new();
    let mut asked = Vec::new();
    let mut openings = Vec::new();
    for k in file.peers {
        let now = k.of_start(boot_id);
        let was = SignIn::of(k.sign_in, sign_in);
        // Written in this start of Windows, though the session may wait from
        // the one before.
        if let Some(started) = &k.opening
            && file.boot_id == boot_id
            && was != SignIn::Other
        {
            openings.push(Opening {
                spawn: k.spawn.clone(),
                started: started.clone(),
                own: std::collections::BTreeSet::new(),
            });
        }
        let signed_out = k.window != 0 && was != SignIn::Same;
        if k.window != 0 && (now || !known) && was != SignIn::Other && alive(k.window) {
            if k.asked && k.resumable() {
                asked.push((k.window, k.spawn.clone()));
            }
            // Asked and no peer: a terminal of its fleet, not one of these.
            if !(k.asked && k.closed_with_fleet) {
                open.push((k.window, k.spawn, k.in_cell));
            }
        } else if k.resumable() && (k.closed_with_fleet || k.asked || signed_out) && now {
            closed.push(k.spawn);
        } else if k.resumable() && !now && k.of_start(from) {
            dormant.push(k.spawn);
        }
    }
    Sorted {
        open,
        dormant,
        closed,
        asked,
        openings,
        from,
    }
}

/// The peers of a peers file, as [`sort_kept`] sorts them.
struct Sorted {
    /// The ones still open, by their window, with the cell of a fleet each
    /// was in.
    open: Vec<(u64, Spawn, Option<FleetCell>)>,
    /// The ones open when Windows last stopped.
    dormant: Vec<Spawn>,
    /// The ones closed with their fleet or by a sign-out in this start of
    /// Windows.
    closed: Vec<Spawn>,
    /// The ones still open that were asked to close, by their window.
    asked: Vec<(u64, Spawn)>,
    /// The waiting ones whose terminal had yet to show.
    openings: Vec<Opening>,
    /// The start of Windows the dormant ones are from.
    from: u64,
}

/// Where one user's daemon keeps what it saves.
#[derive(Debug, PartialEq, Eq)]
struct SavedFiles {
    /// The fleets and agent states, for a restart in this start of Windows.
    state: PathBuf,
    /// The peers, for `daifuku restore`.
    peers: PathBuf,
    /// Each account's latest limits.
    usage: PathBuf,
    /// The tasks handed out from backlogs.
    tasks: PathBuf,
    /// The state file versions up to 0.1.3 shared between users.
    legacy_state: Option<PathBuf>,
}

impl SavedFiles {
    /// The files in `dir` for the user `sid`: one pair per user, as every
    /// user's daemon writes into the same folder. Without a SID, the shared
    /// names, as there is nothing to tell users apart by.
    fn in_dir(dir: &std::path::Path, sid: Option<&str>) -> Self {
        let name = |what: &str| match sid {
            Some(sid) => format!("{what}-{sid}.json"),
            None => format!("{what}.json"),
        };
        Self {
            state: dir.join(name("state")),
            peers: dir.join(name("peers")),
            usage: dir.join(name("usage")),
            tasks: dir.join(name("tasks")),
            legacy_state: sid.map(|_| dir.join("state.json")),
        }
    }
}

/// The state file to read: the user's own, or the one earlier versions
/// shared while the user's own does not exist yet.
fn state_to_read<'a>(
    own: &'a std::path::Path,
    legacy: Option<&'a std::path::Path>,
) -> &'a std::path::Path {
    match legacy {
        Some(legacy) if !own.exists() => legacy,
        _ => own,
    }
}

/// Writes `text` next to `path` and renames it over `path`, so a daemon that
/// stops half way leaves the last whole save, never one cut short. The new
/// file is made with the access list `sddl` and keeps it through the rename.
pub(crate) fn replace_file(path: &std::path::Path, text: &str, sddl: &str) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    let new = path.with_file_name(name);
    // A save cut short left it with the access it was made with, which
    // creating it again would keep.
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    // On the disk before the rename, so a power cut leaves the old file or
    // the new one, never an empty one.
    let mut f = setup::create_private_file(&new, sddl)?;
    std::io::Write::write_all(&mut f, text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&new, path)?;
    keep_day_only(path);
    Ok(())
}

/// Leaves only the day in the times of `path` and of its folder, which the
/// rename moved too. One whose times cannot be set keeps them: the file
/// itself was written.
pub(crate) fn keep_day_only(path: &std::path::Path) {
    for p in std::iter::once(path).chain(path.parent()) {
        if let Err(e) = daifuku_win::day::keep_day_only(p) {
            tracing::debug!(path = %p.display(), error = %e, "could not set the file times");
        }
    }
}

/// When a file last changed, `None` when it does not exist.
fn stamp(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Reads `file`, again for half a second while another program holds it, as
/// a scanner or a backup tool may for a moment while the daemon starts at
/// logon.
pub(crate) fn read_while_held(file: &std::path::Path) -> std::io::Result<String> {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        match daifuku_win::day::read_day_only(file) {
            // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
            Err(e)
                if matches!(e.raw_os_error(), Some(32 | 33))
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            read => return read,
        }
    }
}

/// Notes that reading the config file saved at `stamp` failed. An editor can
/// hold the file for a moment while it saves: forget the stamp so the next
/// sweep reads it once more. Only once per save: a file that stays unreadable
/// is not read on every sweep, and the next save is tried afresh.
fn retry_once(
    failed: &mut Option<std::time::SystemTime>,
    stamp: &mut Option<std::time::SystemTime>,
) {
    if *failed != *stamp {
        *failed = *stamp;
        *stamp = None;
    }
}

/// Since when each session, in the window it runs in, has shown its state.
type Shown = std::collections::HashMap<(String, u64), (AgentState, std::time::Instant)>;

/// Since when window `w` has shown its state: since the earliest of its
/// sessions that shows that state began to. A window with two tabs waiting
/// has waited since the first of them still waiting began, not since a tab
/// that has been answered since.
fn window_since(agents: &Agents<u64>, shown: &Shown, w: u64) -> Option<std::time::Instant> {
    let state = agents.window_state(w)?;
    agents
        .sessions()
        .filter(|&(_, sw, s)| sw == w && s == state)
        .filter_map(|(id, _, _)| shown.get(&(id.to_owned(), w)).map(|&(_, t)| t))
        .min()
}

/// Keeps `shown` in step with every state as of `now`: one that changed is
/// shown since `now`, one that did not keeps its time, and one that is gone
/// is dropped.
fn note_shown<K: Ord + Eq + std::hash::Hash>(
    shown: &mut std::collections::HashMap<K, (AgentState, std::time::Instant)>,
    states: std::collections::BTreeMap<K, AgentState>,
    now: std::time::Instant,
) {
    shown.retain(|w, _| states.contains_key(w));
    for (w, state) in states {
        if shown.get(&w).map(|&(s, _)| s) != Some(state) {
            shown.insert(w, (state, now));
        }
    }
}

/// The terminal `next` brings up from `queue`, the agents that need you in
/// order; `None` when it is empty.
///
/// Pressed again from the terminal it brought up, while that agent still
/// waits as it did then, it moves on to the next one, wrapping at the end:
/// three waiting agents are three presses. From anywhere else it starts at
/// the front of the queue. A terminal in front for another reason, such as
/// the last one a fleet opened, or the one just approved whose agent has
/// since failed or asks again, is no place in the queue: moving on from it
/// skipped the agents that had waited longest. Measured on a demo, where it
/// landed on a failed agent that Enter cannot approve.
///
/// `front` is the window in front now, `last` the one `next` brought up with
/// the time its agent had shown its state then, and `since` gives that time
/// for a window now.
fn next_target<T: PartialEq + Copy>(
    queue: &[u64],
    front: u64,
    last: Option<(u64, T)>,
    since: impl Fn(u64) -> Option<T>,
) -> Option<u64> {
    let first = *queue.first()?;
    let from = last
        .filter(|&(w, t)| w == front && since(w) == Some(t))
        .and_then(|(w, _)| queue.iter().position(|&q| q == w));
    Some(match from {
        Some(i) => queue[(i + 1) % queue.len()],
        None => first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon on the defaults, whose config file does not exist, with
    /// nothing hooked, registered or drawn.
    fn daemon() -> Daemon {
        Daemon::new(
            PathBuf::from(r"C:\no\such\folder\daifuku.json"),
            false,
            events::Hooks::none(),
        )
    }

    #[test]
    fn stop_keeps_a_peer_by_its_session_and_a_fleet_terminal_only_from_its_own_agent() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let mut crew = OpenFleet::new("crew");
        crew.slots = vec![Some(7)];
        d.fleets.push(crew);
        // A hook named this session for the crew's terminal, yet no agent
        // in it was seen to: restore would run whatever it names there.
        d.agents.apply(
            7,
            &HookEvent {
                session_id: "s-1".into(),
                hook_event_name: "Stop".into(),
                cwd: Some(r"C:\src\site".into()),
                ..HookEvent::default()
            },
        );
        let (t, keep) = d.stop_plan(7);
        assert_eq!(t.label.as_deref(), Some("crew 1"));
        assert_eq!((t.fleet.as_deref(), t.cell), (Some("crew"), Some(1)));
        assert_eq!(t.session_id.as_deref(), Some("s-1"));
        assert_eq!(t.directory.as_deref(), Some(r"C:\src\site"));
        assert!(!t.kept && keep.is_none());
        assert!(!t.closed);

        let peer = |window: u64, resume: Option<&str>| Peer {
            window,
            spawn: Spawn {
                directory: PathBuf::from(r"C:\src\docs"),
                label: Some("docs".into()),
                resume: resume.map(str::to_owned),
                ..Spawn::default()
            },
        };
        d.peers.push(peer(9, Some("p-1")));
        d.peers.push(peer(11, None));
        let (t, keep) = d.stop_plan(9);
        assert_eq!(t.label.as_deref(), Some("docs"));
        assert_eq!(t.session_id.as_deref(), Some("p-1"));
        assert_eq!(t.directory.as_deref(), Some(r"C:\src\docs"));
        assert!(t.kept, "a peer is kept as a fleet close keeps it");
        assert!(keep.is_none(), "the peer's own spawn is what is kept");
        let (t, _) = d.stop_plan(11);
        assert!(!t.kept, "nothing to resume");
    }

    #[test]
    fn a_session_is_kept_only_in_a_folder_inside_the_fleets_own() {
        let base = std::env::temp_dir().join(format!("daifuku-inside-{}", std::process::id()));
        let folder = base.join("site");
        let deeper = folder.join("crates");
        let other = base.join("other");
        std::fs::create_dir_all(&deeper).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert!(inside(&folder, &folder));
        assert!(inside(&folder, &deeper));
        assert!(inside(&folder, &deeper.join("..")));
        assert!(!inside(&folder, &other));
        assert!(!inside(&folder, &folder.join("..").join("other")));
        assert!(!inside(&folder, &base.join("site-2")), "no such folder");
        assert!(!inside(&deeper, &folder));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_kept_session_replaces_the_one_kept_before() {
        let mut d = daemon();
        let kept = |directory: &str, resume: &str| Spawn {
            directory: PathBuf::from(directory),
            resume: Some(resume.into()),
            ..Spawn::default()
        };
        d.dormant.push(kept(r"C:\old", "s-1"));
        d.closed.push(kept(r"C:\src", "s-1"));
        d.closed.push(kept(r"C:\src", "s-2"));
        d.keep_closed(kept(r"C:\src\site", "s-1"));
        assert!(d.dormant.is_empty());
        assert_eq!(
            d.closed,
            [kept(r"C:\src", "s-2"), kept(r"C:\src\site", "s-1")]
        );
    }

    #[test]
    fn stop_with_no_terminal_open_closes_and_keeps_nothing() {
        let mut d = daemon();
        let mut crew = OpenFleet::new("crew");
        crew.slots = vec![Some(7)];
        d.fleets.push(crew);
        for dry_run in [true, false] {
            let stopped = d.stop_agents(dry_run);
            assert_eq!(
                stopped,
                Response::Stopped {
                    dry_run,
                    terminals: Vec::new(),
                    leftovers: Vec::new(),
                }
            );
        }
        assert!(d.closed.is_empty());
        assert!(
            d.fleets.is_empty(),
            "a fleet with no terminal left is dropped"
        );
    }

    #[test]
    fn status_lists_what_the_shown_session_last_said() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let event = |session: &str, name: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        };
        d.agents.apply(
            5,
            &HookEvent {
                tool_name: Some("Bash".into()),
                cwd: Some(r"C:\src\site".into()),
                transcript_path: Some(r"C:\t\asks.jsonl".into()),
                ..event("asks", "PreToolUse")
            },
        );
        d.agents.apply(
            5,
            &HookEvent {
                notification_type: Some("permission_prompt".into()),
                message: Some("may I run Bash".into()),
                ..event("asks", "Notification")
            },
        );
        // A second tab in the same window, working elsewhere.
        d.agents.apply(
            5,
            &HookEvent {
                tool_name: Some("Edit".into()),
                cwd: Some(r"C:\src\other".into()),
                ..event("works", "PreToolUse")
            },
        );
        let status = d.status();
        let a = status.agents.iter().find(|a| a.window == 5).unwrap();
        assert_eq!(a.state, AgentState::Waiting);
        assert_eq!(a.session_id.as_deref(), Some("asks"));
        assert_eq!(a.cwd.as_deref(), Some(r"C:\src\site"));
        assert_eq!(a.last_tool.as_deref(), Some("Bash"));
        assert_eq!(a.last_message.as_deref(), Some("may I run Bash"));
        assert_eq!(a.transcript_path.as_deref(), Some(r"C:\t\asks.jsonl"));
    }

    /// What the hook of agent process `pid` sends when it starts `session`
    /// in terminal `w`, `source` saying how.
    fn session_start(w: u64, pid: u32, session: &str, source: &str) -> HookMessage {
        HookMessage {
            window: w,
            event: daifuku_core::state::HookEvent {
                session_id: session.into(),
                hook_event_name: "SessionStart".into(),
                source: Some(source.into()),
                ..daifuku_core::state::HookEvent::default()
            },
            pid: Some(pid),
            ask: false,
        }
    }

    /// Fleet `crew`, whose agent works a backlog of three tasks in terminal
    /// 7, with the outer agent's process.
    struct Crew {
        d: Daemon,
        outer: std::process::Child,
        /// The process of an agent it runs in a tool.
        inner: std::process::Child,
        _folder: tempfile::Folder,
    }

    impl Crew {
        fn new() -> Self {
            let folder = tempfile::Folder::new();
            let backlog = folder.0.join("BACKLOG.md");
            let tasks = "### A1. One | status: open\n### A2. Two | status: open\n### A3. Three | status: open\n";
            std::fs::write(&backlog, tasks).unwrap();
            let (mut d, notes) =
                with_snaps(r#"{"fleets":[{"name":"crew","count":1,"hotkey":null}]}"#);
            d.config.fleets[0].backlog = Some(backlog);
            let mut record = OpenFleet::new("crew");
            record.slots = vec![Some(7)];
            d.fleets.push(record);
            d.peers.push(Peer {
                window: 7,
                spawn: Spawn {
                    directory: folder.0.clone(),
                    label: Some("site".into()),
                    fleet: Some("crew".into()),
                    ..Spawn::default()
                },
            });
            let (outer, inner) = (sleeper(), sleeper());
            let holds = [(outer.id(), 7), (inner.id(), 7)];
            notes.holds.borrow_mut().extend(holds);
            let mut crew = Self {
                d,
                outer,
                inner,
                _folder: folder,
            };
            crew.outer("SessionStart", "startup");
            // It reported again since, as one at work does.
            crew.sure(true);
            crew
        }

        /// One hook of `session` that names the outer agent's process, with
        /// something `old` between that and the hook, as an inner agent past
        /// its first second is.
        fn named_outer(&mut self, session: &str, name: &str, source: &str, old: bool) -> bool {
            let pid = self.outer.id();
            let mut message = session_start(7, pid, session, source);
            message.event.hook_event_name = name.into();
            let asking = ipc::Asking::default();
            asking.take();
            let young = if old { 1 } else { 3 };
            let sender = [1, 2, 3, pid];
            self.d
                .report_from(7, &message, &sender, young, Some(&asking))
                .is_some()
        }

        /// One hook of `session`, naming `agent`, run under `chain`.
        fn report(&mut self, session: &str, name: &str, source: &str, chain: &[u32]) -> bool {
            let mut message = session_start(7, chain[0], session, source);
            message.event.hook_event_name = name.into();
            let sender: Vec<u32> = std::iter::once(1).chain(chain.iter().copied()).collect();
            let asking = ipc::Asking::default();
            asking.take();
            self.d.report(7, &message, &sender, Some(&asking)).is_some()
        }

        /// Has the outer agent's process known as an agent's, or not.
        fn sure(&mut self, sure: bool) {
            let pid = self.outer.id();
            self.d.agent_processes.get_mut(&pid).unwrap().sure = sure;
        }

        /// The outer agent reports; true when it was handed a task.
        fn outer(&mut self, name: &str, source: &str) -> bool {
            let pid = self.outer.id();
            self.report("outer", name, source, &[pid])
        }

        /// The outer agent is handed a task and ends the turn on it as well.
        fn rests(&mut self) {
            assert!(self.outer("Stop", ""));
            assert!(!self.outer("Stop", ""));
        }

        /// The inner one reports, its hook naming its own process with the
        /// outer one above it, or the outer one's when not `own`.
        fn inner(&mut self, own: bool, name: &str, source: &str) -> bool {
            let (outer, inner) = (self.outer.id(), self.inner.id());
            let chain = if own { vec![inner, outer] } else { vec![outer] };
            self.report("inner", name, source, &chain)
        }

        fn state(&self) -> Option<AgentState> {
            self.d.agents.window_state(7)
        }

        fn kept(&self) -> Option<&str> {
            self.d.peers[0].spawn.resume.as_deref()
        }
    }

    impl Drop for Crew {
        fn drop(&mut self) {
            for p in [&mut self.outer, &mut self.inner] {
                let _ = p.kill();
                let _ = p.wait();
            }
        }
    }

    #[test]
    fn an_agent_run_in_a_tool_takes_neither_the_task_nor_the_place() {
        for own in [false, true] {
            let mut c = Crew::new();
            c.outer("UserPromptSubmit", "");
            c.outer("PreToolUse", "");
            for name in ["SessionStart", "UserPromptSubmit", "PreToolUse"] {
                assert!(!c.inner(own, name, "startup"));
                assert_eq!(c.state(), Some(AgentState::Working), "{own} {name}");
            }
            assert!(!c.inner(own, "Stop", ""), "{own}: handed the task");
            assert_eq!(c.state(), Some(AgentState::Working), "{own}");
            assert!(!c.d.agents.knows("inner"));
            assert_eq!(c.kept(), Some("outer"), "{own}");
            assert_eq!(c.d.label_of(7).as_deref(), Some("site"));
            assert!(!c.inner(own, "SessionEnd", ""));
            assert_eq!(c.state(), Some(AgentState::Working), "{own}");
            assert!(c.d.inner.is_empty());
            assert!(c.outer("Stop", ""), "{own}: the outer one gets the task");
        }
    }

    #[test]
    fn an_inner_agent_whose_first_hook_names_the_outer_one_stays_an_inner_one() {
        // Its first hook runs before its process counts as the agent's.
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        c.inner(false, "SessionStart", "startup");
        assert_eq!(c.d.inner.len(), 1);
        c.inner(true, "UserPromptSubmit", "");
        assert!(!c.inner(true, "Stop", ""));
        c.inner(true, "SessionEnd", "");
        assert!(c.d.inner.is_empty());
        assert_eq!(c.kept(), Some("outer"));
        assert_eq!(c.state(), Some(AgentState::Working));
    }

    #[test]
    fn an_agent_run_after_the_outer_one_stopped_is_an_inner_one_when_its_process_says_so() {
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        c.rests();
        for name in ["SessionStart", "UserPromptSubmit", "Stop"] {
            assert!(!c.inner(true, name, "startup"));
        }
        assert_eq!(c.kept(), Some("outer"));
        assert_eq!(c.state(), Some(AgentState::Done));
    }

    #[test]
    fn a_new_session_takes_the_place_of_one_that_rests_and_gives_it_back() {
        let mut c = Crew::new();
        c.rests();
        c.inner(false, "SessionStart", "startup");
        assert_eq!(c.kept(), Some("outer"), "it may be an inner one");
        c.inner(false, "UserPromptSubmit", "");
        assert_eq!(c.kept(), Some("inner"));
        assert_eq!(c.state(), Some(AgentState::Working));
        c.inner(false, "Stop", "");
        assert_eq!(c.state(), Some(AgentState::Done));
        // The other one is still there after all.
        c.outer("PreToolUse", "");
        assert_eq!(c.kept(), Some("outer"));
        assert_eq!(c.state(), Some(AgentState::Working));
        assert!(!c.d.agents.knows("inner"));
        assert_eq!(c.d.label_of(7).as_deref(), Some("site"));
    }

    #[test]
    fn each_session_left_without_a_word_has_the_place_back_when_it_reports() {
        let mut c = Crew::new();
        let pid = c.outer.id();
        c.rests();
        c.inner(false, "UserPromptSubmit", "");
        c.inner(false, "Stop", "");
        c.report("third", "UserPromptSubmit", "", &[pid]);
        assert_eq!(c.kept(), Some("third"));
        // Also for the next daemon.
        let saved = c.d.to_saved(clock::ticks());
        let (mut next, _) = with_snaps("{}");
        next.take_back(saved, clock::ticks(), |w| w == 7);
        let left: Vec<&str> = next.displaced[&pid]
            .iter()
            .map(|(s, _)| s.as_str())
            .collect();
        assert_eq!(left, ["outer", "inner"]);
        assert!(next.agent_processes[&pid].sure);
        c.outer("PreToolUse", "");
        assert_eq!(c.kept(), Some("outer"));
        assert_eq!(c.state(), Some(AgentState::Working));
    }

    #[test]
    fn an_agent_whose_start_over_was_lost_has_the_place_with_its_second_prompt() {
        let mut c = Crew::new();
        // Interrupted, and the hook of the `/clear` did not get through.
        c.outer("PreToolUse", "");
        c.inner(false, "UserPromptSubmit", "");
        assert_eq!(c.kept(), Some("outer"), "as `claude -p` would report");
        c.inner(false, "Stop", "");
        c.inner(false, "UserPromptSubmit", "");
        assert_eq!(c.kept(), Some("inner"));
        assert_eq!(c.state(), Some(AgentState::Working));
    }

    #[test]
    fn an_agent_that_takes_its_finished_task_out_of_the_file_is_told_idle() {
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        assert!(c.outer("Stop", ""), "handed the first one");
        let file = c.d.config.fleets[0].backlog.clone().unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let rest: String = text.lines().skip(1).map(|l| format!("{l}\n")).collect();
        std::fs::write(&file, rest).unwrap();
        assert!(!c.outer("Stop", ""), "one read may be half a file");
        c.d.watch_idle();
        assert!(c.d.events.is_empty());
        c.d.settle_backlogs();
        c.d.watch_idle();
        assert!(c.d.events.is_empty(), "nor is one right after it");
        c.d.settle_backlogs();
        c.d.watch_idle();
        let (_, _, event) = c.d.events.back().expect("told");
        assert!(
            matches!(event, FleetEvent::Idle { task, .. } if task == "A2"),
            "{event:?}"
        );
        assert!(c.outer("Stop", ""), "and its next stop gets the next one");
    }

    #[test]
    fn a_backlog_a_sweep_could_not_read_is_read_again() {
        // One sweep finds the file held, as a scanner may hold it, and its time unchanged.
        let held = |c: &mut Crew, file: &std::path::Path| {
            let (text, at) = (std::fs::read(file).unwrap(), stamp(file).unwrap());
            let put = |bytes: &[u8]| {
                std::fs::write(file, bytes).unwrap();
                let f = std::fs::File::options().write(true).open(file).unwrap();
                f.set_modified(at).unwrap();
            };
            put(b"\x80");
            c.d.settle_backlogs();
            put(&text);
        };
        // Its agent takes its task out of the file, or marks it done in the
        // file it was told of after its fleet moved to a copy.
        for moved in [false, true] {
            let mut c = Crew::new();
            c.outer("PreToolUse", "");
            assert!(c.outer("Stop", ""), "handed the first one");
            let old = c.d.config.fleets[0].backlog.clone().unwrap();
            let text = std::fs::read_to_string(&old).unwrap();
            let after = if moved {
                let new = old.with_file_name("COPY.md");
                std::fs::copy(&old, &new).unwrap();
                c.d.config.fleets[0].backlog = Some(new);
                c.d.idle_stale = true;
                c.d.settle_backlogs();
                text.replacen("status: open", "status: done", 1)
            } else {
                text.lines().skip(1).map(|l| format!("{l}\n")).collect()
            };
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(&old, after).unwrap();
            assert!(!c.outer("Stop", ""), "{moved}: it holds one still");
            // The sweep that reads the file next.
            let failed = if moved { 0 } else { 1 };
            for sweep in 0..6 {
                if sweep == failed {
                    held(&mut c, &old);
                } else {
                    c.d.settle_backlogs();
                }
                c.d.watch_idle();
            }
            assert!(
                c.d.events
                    .iter()
                    .any(|(_, _, e)| matches!(e, FleetEvent::Idle { .. })),
                "{moved}: told idle"
            );
            assert!(
                c.outer("Stop", ""),
                "{moved}: its next stop gets the next one"
            );
        }
        // One that stays unreadable is read once more, then not until it changes.
        let mut c = Crew::new();
        assert!(c.outer("Stop", ""));
        let file = c.d.config.fleets[0].backlog.clone().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, b"\x80").unwrap();
        for _ in 0..4 {
            c.d.settle_backlogs();
        }
        assert_eq!(c.d.claim_stamps.get(&file), Some(&stamp(&file)));
    }

    #[test]
    fn an_agent_handed_a_task_shows_working_at_once() {
        let mut c = Crew::new();
        c.outer("UserPromptSubmit", "");
        assert!(c.outer("Stop", ""));
        assert_eq!(c.d.agents.window_state(7), Some(AgentState::Working));
        // It holds one already: this stop is the end of its turn.
        assert!(!c.outer("Stop", ""));
        assert_eq!(c.d.agents.window_state(7), Some(AgentState::Done));
    }

    #[test]
    fn a_change_to_a_file_with_a_task_handed_out_is_seen_without_a_stop() {
        let write = |c: &Crew, text: &str| {
            // Past any clock's step, so the change shows.
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(c.d.config.fleets[0].backlog.as_ref().unwrap(), text).unwrap();
        };
        let idle = |c: &mut Crew| {
            c.d.settle_backlogs();
            c.d.watch_idle();
            c.d.events.len()
        };
        let mut c = Crew::new();
        write(&c, "### A1. One | status: open\n");
        assert!(c.outer("Stop", ""));
        // It takes its last task out, which leaves a file without any.
        write(&c, "# Nothing\n");
        assert!(!c.outer("Stop", ""));
        assert_eq!((0..4).map(|_| idle(&mut c)).max(), Some(0));
        assert!(c.d.queue.in_doubt().is_empty(), "read once, not for ever");
        write(&c, "### B1. New | status: open\n");
        assert_eq!((0..3).map(|_| idle(&mut c)).max(), Some(1), "told idle");

        // Another fleet still names the old file, and its own moved on.
        let mut c = Crew::new();
        c.rests();
        let old = c.d.config.fleets[0].backlog.clone().unwrap();
        let mut docs = c.d.config.fleets[0].clone();
        docs.name = "docs".into();
        c.d.config.fleets.push(docs);
        let new = old.with_file_name("OTHER.md");
        std::fs::write(&new, "### C1. Else | status: open\n").unwrap();
        c.d.config.fleets[0].backlog = Some(new);
        idle(&mut c);
        let text = std::fs::read_to_string(&old).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&old, text.replacen("status: open", "status: done", 1)).unwrap();
        assert_eq!(idle(&mut c), 1, "its agent marked it done there");
        assert!(c.outer("Stop", ""), "and gets C1");
    }

    #[test]
    fn an_agent_that_takes_its_task_out_of_the_file_it_was_told_of_is_free_after_a_copy() {
        let mut c = Crew::new();
        assert!(c.outer("Stop", ""));
        let old = c.d.config.fleets[0].backlog.clone().unwrap();
        let new = old.with_file_name("COPY.md");
        std::fs::copy(&old, &new).unwrap();
        c.d.config.fleets[0].backlog = Some(new);
        c.d.idle_stale = true;
        c.d.settle_backlogs();
        let text = std::fs::read_to_string(&old).unwrap();
        let rest: String = text.lines().skip(1).map(|l| format!("{l}\n")).collect();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&old, rest).unwrap();
        // Each sweep settles the file and then asks what is finished there.
        c.d.settle_backlogs();
        assert!(!c.outer("Stop", ""), "one read may be half a file");
        for _ in 0..2 {
            c.d.settle_backlogs();
        }
        assert!(c.outer("Stop", ""), "the next one of the copy");
        assert_eq!(
            c.d.queues()[0].next.as_deref(),
            Some("A3"),
            "A1 is not out again"
        );
    }

    #[test]
    fn a_task_taken_by_hand_is_listed_as_taken() {
        let mut c = Crew::new();
        let backlog = c.d.config.fleets[0].backlog.clone().unwrap();
        std::fs::create_dir_all(backlog.with_file_name("claims").join("A1")).unwrap();
        let q = &c.d.queues()[0];
        let taken: Vec<_> = q.tasks.iter().map(|t| (t.id.as_str(), t.taken)).collect();
        assert_eq!(taken, [("A1", true), ("A2", false), ("A3", false)]);
        assert_eq!(q.next.as_deref(), Some("A2"));
    }

    #[test]
    fn with_every_claim_out_the_list_names_no_next_task_and_says_why() {
        let mut c = Crew::new();
        for i in 0..queue::MAX_CLAIMS {
            assert!(c.d.queue.claim(queue::Claim {
                backlog: PathBuf::from(r"C:\other\BACKLOG.md"),
                id: format!("T{i}"),
                window: 0,
                session: format!("s{i}"),
                since: now_stamp(),
                fleet: None,
                was: None,
                over: false,
            }));
        }
        let q = &c.d.queues()[0];
        assert_eq!(q.next, None);
        assert_eq!(
            q.stopped.as_deref(),
            Some("256 tasks are out already, the most at once")
        );
        assert!(!c.outer("Stop", ""), "and none goes out");
    }

    #[test]
    fn a_listing_that_lets_a_claim_go_below_the_cap_names_the_next_task_and_no_stop() {
        let mut c = Crew::new();
        for i in 1..queue::MAX_CLAIMS {
            assert!(c.d.queue.claim(queue::Claim {
                backlog: PathBuf::from(r"C:\other\BACKLOG.md"),
                id: format!("T{i}"),
                window: 0,
                session: format!("s{i}"),
                since: now_stamp(),
                fleet: None,
                was: None,
                over: false,
            }));
        }
        assert!(
            c.outer("Stop", ""),
            "A1 goes out, the last one under the cap"
        );
        let backlog = c.d.config.fleets[0].backlog.clone().unwrap();
        let text = std::fs::read_to_string(&backlog).unwrap();
        std::fs::write(&backlog, text.replacen("status: open", "status: done", 1)).unwrap();
        let q = &c.d.queues()[0];
        assert_eq!(
            (q.next.as_deref(), q.stopped.as_deref()),
            (Some("A2"), None)
        );
    }

    #[test]
    fn a_later_backlog_that_frees_the_cap_frees_it_for_an_earlier_fleet_too() {
        let mut c = Crew::new();
        let first = c.d.config.fleets[0].backlog.clone().unwrap();
        let other = first.with_file_name("OTHER.md");
        std::fs::write(&other, "### B1. Else | status: open\n").unwrap();
        let mut docs = c.d.config.fleets[0].clone();
        docs.name = "docs".into();
        docs.backlog = Some(other.clone());
        c.d.config.fleets.push(docs);
        for i in 1..queue::MAX_CLAIMS {
            assert!(c.d.queue.claim(queue::Claim {
                backlog: PathBuf::from(r"C:\other\BACKLOG.md"),
                id: format!("T{i}"),
                window: 0,
                session: format!("s{i}"),
                since: now_stamp(),
                fleet: None,
                was: None,
                over: false,
            }));
        }
        assert!(c.d.queue.claim(queue::Claim {
            backlog: other.clone(),
            id: "B1".into(),
            window: 0,
            session: "s0".into(),
            since: now_stamp(),
            fleet: Some("docs".into()),
            was: None,
            over: false,
        }));
        std::fs::write(&other, "### B1. Else | status: done\n").unwrap();
        let q = c.d.queues();
        assert_eq!(
            (q[0].next.as_deref(), q[0].stopped.as_deref()),
            (Some("A1"), None)
        );
        assert_eq!(
            (q[1].next.as_deref(), q[1].stopped.as_deref()),
            (None, None)
        );
    }

    #[test]
    fn a_moved_backlog_hands_no_running_task_out_twice() {
        let mut c = Crew::new();
        assert!(c.outer("Stop", ""));
        let old = c.d.config.fleets[0].backlog.clone().unwrap();
        let new = old.with_file_name("TASKS.md");
        std::fs::rename(&old, &new).unwrap();
        c.d.config.fleets[0].backlog = Some(new.clone());
        c.d.idle_stale = false;
        c.d.settle_backlogs();
        assert_eq!(c.d.queue.claims_in(&new).count(), 0);
        // The config says so as it is read, and no agent has to stop.
        c.d.idle_stale = true;
        c.d.settle_backlogs();
        assert_eq!(c.d.queue.claims_in(&new).count(), 1);
        assert_eq!(c.d.queues()[0].next.as_deref(), Some("A2"));
        assert_eq!(c.d.queue.claims_in(&new).count(), 1);
        // Marked done there, its agent gets the next one.
        let text = std::fs::read_to_string(&new).unwrap();
        let done = text.replacen("status: open", "status: done", 1);
        std::fs::write(&new, done).unwrap();
        assert!(c.outer("Stop", ""));
        // On the built-in config no fleet names a file, and nothing moves.
        c.d.config = Config::default();
        std::fs::remove_file(&new).unwrap();
        c.d.follow_backlogs();
        assert_eq!(c.d.queue.claims_in(&new).count(), 1);
    }

    #[test]
    fn a_late_prompt_of_the_session_before_a_clear_takes_nothing() {
        let mut c = Crew::new();
        let pid = c.outer.id();
        let mut at = |session: &str, name: &str, source: &str, at: u64| {
            let mut m = session_start(7, pid, session, source);
            m.event.hook_event_name = name.into();
            m.event.daifuku_at = Some(at);
            c.d.report(7, &m, &[1, pid], None);
        };
        at("outer", "SessionEnd", "", 30);
        at("next", "SessionStart", "clear", 40);
        at("outer", "UserPromptSubmit", "", 20);
        assert_eq!(c.kept(), Some("next"));
        assert_eq!(c.state(), Some(AgentState::Done));
    }

    #[test]
    fn the_terminal_s_shell_is_no_agent_above_the_next_one() {
        let mut c = Crew::new();
        // An agent whose only hook came so early that it named the shell, and
        // that was then killed. The window's process is the shell's parent.
        let (shell, terminal) = (c.outer.id(), window::pid(7));
        c.sure(false);
        c.d.agents.forget_session("outer");
        c.report("killed", "SessionStart", "startup", &[shell, terminal]);
        let next = c.inner.id();
        let chain = [next, shell, terminal];
        c.report("inner", "SessionStart", "startup", &chain);
        assert!(c.d.agents.knows("inner"), "a normal agent of the terminal");
        assert_eq!(c.kept(), Some("inner"));
        assert!(c.report("inner", "Stop", "", &chain), "it gets the task");
    }

    #[test]
    fn an_inner_agent_taken_for_the_terminal_s_is_let_go_and_keeps_it_open() {
        let mut c = Crew::new();
        // It reported before the outer one was known.
        c.d.agents.forget_session("outer");
        c.d.agent_processes.clear();
        c.inner(true, "PreToolUse", "");
        assert!(c.d.agents.knows("inner"));
        c.outer("PreToolUse", "");
        c.sure(true);
        c.inner(true, "PreToolUse", "");
        assert!(!c.d.agents.knows("inner"));
        // One that names no process stays what it was taken for.
        c.inner(false, "SessionStart", "startup");
        let mut m = session_start(7, 0, "inner", "");
        m.event.hook_event_name = "Stop".into();
        m.pid = None;
        c.d.report(7, &m, &[1], None);
        assert!(!c.d.agents.knows("inner"));
    }

    #[test]
    fn an_inner_agent_that_starts_as_a_session_starts_over_gives_the_place_back() {
        // `claude -p --resume` says `resume`, as `/resume` typed there does.
        // In its first second nothing else tells it from that.
        for (source, prompts) in [("resume", 1), ("startup", 2), ("resume", 2)] {
            let mut c = Crew::new();
            c.outer("PreToolUse", "");
            assert!(!c.named_outer("inner", "SessionStart", source, false));
            for _ in 0..prompts {
                assert!(!c.named_outer("inner", "UserPromptSubmit", "", true));
                assert_eq!(c.kept(), Some("outer"), "{source}");
            }
            assert!(!c.named_outer("inner", "Stop", "", true), "{source}");
            assert!(!c.d.agents.knows("inner"), "{source}");
            c.outer("PreToolUse", "");
            assert_eq!(c.state(), Some(AgentState::Working), "{source}");
            assert_eq!(c.d.label_of(7).as_deref(), Some("site"), "{source}");
            assert!(c.outer("Stop", ""), "{source}: the task is the outer one's");
        }
    }

    #[test]
    fn a_sweep_between_two_hooks_of_an_inner_agent_gives_it_nothing() {
        // The outer agent waits for its tool, so it is silent all the while.
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        c.named_outer("inner", "SessionStart", "resume", false);
        for _ in 0..3 {
            assert!(!c.named_outer("inner", "Stop", "", true));
            c.d.reap_agents();
            assert!(!c.d.agents.knows("inner"));
        }
        // One with a process of its own, before the outer one reports again.
        assert!(!c.inner(true, "SessionStart", "startup"));
        assert!(!c.inner(true, "Stop", ""));
        assert!(!c.d.agents.knows("inner"));
        assert_eq!(c.kept(), Some("outer"));
        assert!(c.outer("Stop", ""), "the task is the outer one's");
        // Once the process ended nothing waits for it.
        c.named_outer("inner", "SessionStart", "resume", false);
        c.outer.kill().unwrap();
        c.outer.wait().unwrap();
        c.d.reap_agents();
        c.d.reap_agents();
        assert!(c.d.agent_processes.is_empty() && c.d.displaced.is_empty());
    }

    #[test]
    fn an_inner_agent_whose_place_a_clear_took_does_not_take_it_back() {
        let mut c = Crew::new();
        c.named_outer("inner", "SessionStart", "resume", false);
        c.named_outer("next", "SessionStart", "clear", false);
        assert!(!c.named_outer("inner", "PreToolUse", "", true));
        assert_eq!(c.kept(), Some("next"));
        assert!(c.d.agents.knows("next") && !c.d.agents.knows("inner"));
        assert!(c.named_outer("next", "Stop", "", false), "it gets the task");
    }

    #[test]
    fn a_hook_that_was_slow_to_start_costs_a_session_that_started_over_one_stop() {
        let mut c = Crew::new();
        c.named_outer("next", "SessionStart", "clear", false);
        assert_eq!(c.kept(), Some("next"));
        // On a slow PC the shell of a hook can be a second old.
        assert!(!c.named_outer("next", "Stop", "", true));
        assert!(!c.named_outer("next", "UserPromptSubmit", "", false));
        assert!(c.d.agents.knows("next"), "known again at once");
        assert!(c.named_outer("next", "Stop", "", false), "gets the task");
        assert_eq!(c.kept(), Some("next"));
        // With nothing to go back to, it costs nothing.
        let mut c = Crew::new();
        assert!(c.named_outer("outer", "Stop", "", true));
    }

    #[test]
    fn an_old_event_of_a_session_left_by_a_clear_takes_nothing_back() {
        let mut c = Crew::new();
        let pid = c.outer.id();
        let mut at = |session: &str, name: &str, source: &str, at: u64| {
            let mut m = session_start(7, pid, session, source);
            m.event.hook_event_name = name.into();
            m.event.daifuku_at = Some(at);
            c.d.report(7, &m, &[1, pid], None);
        };
        at("next", "SessionStart", "clear", 40);
        // Sent before it, and its end, which comes last of all.
        at("outer", "PostToolUse", "", 30);
        at("outer", "SessionEnd", "", 39);
        at("outer", "Stop", "", 41);
        assert_eq!(c.kept(), Some("next"));
        assert!(c.d.agents.knows("next") && !c.d.agents.knows("outer"));
    }

    #[test]
    fn an_agent_that_is_the_terminal_s_first_process_is_no_shell() {
        let mut c = Crew::new();
        let pid = c.outer.id();
        c.sure(false);
        c.outer("UserPromptSubmit", "");
        let first = c.d.agent_processes.get_mut(&pid).unwrap();
        assert!(!first.sure, "still in its first second");
        first.first = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap();
        // Another session naming it says nothing about it.
        c.d.watch_agent(pid, "other");
        assert!(!c.d.agent_processes[&pid].sure);
        c.outer("PreToolUse", "");
        assert!(c.d.agent_processes[&pid].sure, "named again, a second on");
        let terminal = window::pid(7);
        let chain = [c.inner.id(), pid, terminal];
        assert!(!c.report("inner", "SessionStart", "startup", &chain));
        assert!(!c.report("inner", "Stop", "", &chain), "no task");
        assert!(!c.d.agents.knows("inner"));
    }

    #[test]
    fn an_agent_that_starts_over_replaces_its_session_at_once() {
        for source in ["clear", "resume"] {
            let mut c = Crew::new();
            // Interrupted with Esc, which no hook reports.
            c.outer("PreToolUse", "");
            c.inner(false, "SessionStart", source);
            assert!(!c.d.agents.knows("outer"), "{source}");
            assert_eq!(c.kept(), Some("inner"), "{source}");
            assert_eq!(c.state(), Some(AgentState::Done), "{source}");
        }
    }

    #[test]
    fn an_inner_agent_still_at_work_when_the_outer_one_ends_is_the_terminal_s() {
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        c.inner(true, "SessionStart", "startup");
        c.outer.kill().unwrap();
        c.outer.wait().unwrap();
        c.d.reap_agents();
        assert_eq!(c.state(), None);
        c.inner(true, "PreToolUse", "");
        assert_eq!(c.state(), Some(AgentState::Working));
        assert_eq!(c.kept(), Some("inner"));
        // The same before a sweep saw the outer one end.
        let mut c = Crew::new();
        c.outer("PreToolUse", "");
        c.outer.kill().unwrap();
        c.outer.wait().unwrap();
        c.inner(true, "PreToolUse", "");
        assert_eq!(c.kept(), Some("inner"));
    }

    #[test]
    fn status_shows_the_session_a_terminal_resumed_not_the_one_it_left() {
        let mut d = daemon();
        // A new session that never wrote a transcript, left by `/resume` for
        // one whose id sorts after it.
        d.report(5, &session_start(5, 40, "0-new", "startup"), &[1, 40], None);
        d.report(5, &session_start(5, 40, "9-old", "resume"), &[1, 40], None);
        let status = d.status();
        let a = status.agents.iter().find(|a| a.window == 5).unwrap();
        assert_eq!(a.session_id.as_deref(), Some("9-old"));
        assert!(!d.agents.knows("0-new"));
    }

    /// Agent process `pid` in terminal `w` starts `session`, `source` saying
    /// how, its hook run under it.
    fn start(d: &mut Daemon, w: u64, pid: u32, session: &str, source: &str) {
        d.report(w, &session_start(w, pid, session, source), &[1, pid], None);
    }

    /// The windows `status` shows with label `label`.
    fn labelled(d: &Daemon, label: &str) -> Vec<u64> {
        d.status()
            .agents
            .iter()
            .filter(|a| a.label.as_deref() == Some(label))
            .map(|a| a.window)
            .collect()
    }

    #[test]
    fn a_label_goes_with_its_session_and_not_with_the_terminal() {
        let mut d = daemon();
        let one = crate::test_support::OwnWindow::new();
        let two = crate::test_support::OwnWindow::new();
        start(&mut d, one.0, 40, "s-music", "startup");
        assert_eq!(d.label(one.0, Some("music")), Response::ok());
        // The terminal resumes another session, and a second one takes the
        // labelled session up.
        start(&mut d, one.0, 40, "s-other", "resume");
        start(&mut d, two.0, 41, "s-music", "resume");
        assert_eq!(d.label_of(one.0), None);
        assert_eq!(d.label_of(two.0).as_deref(), Some("music"));
        assert_eq!(labelled(&d, "music"), vec![two.0]);
    }

    #[test]
    fn a_label_given_before_any_session_goes_with_the_first_one() {
        let mut d = daemon();
        let one = crate::test_support::OwnWindow::new();
        let two = crate::test_support::OwnWindow::new();
        assert_eq!(d.label(one.0, Some("site")), Response::ok());
        assert_eq!(d.label_of(one.0).as_deref(), Some("site"));
        start(&mut d, one.0, 40, "s-site", "startup");
        start(&mut d, one.0, 40, "s-other", "resume");
        start(&mut d, two.0, 41, "s-site", "resume");
        assert_eq!(labelled(&d, "site"), vec![two.0]);
    }

    #[test]
    fn a_peer_s_label_stays_with_the_session_it_moved_on_from() {
        let mut d = daemon();
        let peer = crate::test_support::OwnWindow::new();
        let two = crate::test_support::OwnWindow::new();
        d.peers.push(Peer {
            window: peer.0,
            spawn: Spawn {
                label: Some("music".into()),
                resume: Some("s-music".into()),
                ..Spawn::default()
            },
        });
        start(&mut d, peer.0, 40, "s-music", "resume");
        assert_eq!(labelled(&d, "music"), vec![peer.0]);
        start(&mut d, peer.0, 40, "s-other", "resume");
        // What the peer's own hook notes; a test process is in no terminal.
        d.peer_moved_on(0, "s-other");
        start(&mut d, two.0, 41, "s-music", "resume");
        assert_eq!(d.peers[0].spawn.label, None);
        assert_eq!(d.peers[0].spawn.resume.as_deref(), Some("s-other"));
        assert_eq!(labelled(&d, "music"), vec![two.0]);
    }

    #[test]
    fn a_peer_s_label_is_not_shown_while_its_session_runs_elsewhere() {
        let mut d = daemon();
        let two = crate::test_support::OwnWindow::new();
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn {
                label: Some("music".into()),
                resume: Some("s-music".into()),
                ..Spawn::default()
            },
        });
        start(&mut d, two.0, 41, "s-music", "resume");
        assert_eq!(d.label_of(7), None);
        assert_eq!(d.label_of(two.0).as_deref(), Some("music"));
    }

    #[test]
    fn a_fleet_whose_terminals_are_all_closed_is_no_longer_open() {
        let mut d = daemon();
        let mut record = OpenFleet::new("agents");
        record.slots = vec![None, None];
        d.fleets.push(record);
        d.sweep();
        assert!(d.status().fleets.is_empty());
    }

    #[test]
    fn a_peer_in_a_folder_that_is_not_there_is_refused_before_anything_starts() {
        let missing = std::env::current_dir().unwrap().join("no-such-folder-here");
        for (elevated, admin) in [(false, false), (true, false), (true, true)] {
            let mut d = daemon();
            d.elevated = elevated;
            d.config.fleets[0].admin = admin;
            for directory in [missing.clone(), PathBuf::from("relative")] {
                let said = d.spawn(
                    &Spawn {
                        directory: directory.clone(),
                        ..Spawn::default()
                    },
                    false,
                );
                assert_eq!(
                    said,
                    Response::error(format!("there is no folder {}", directory.display())),
                    "elevated {elevated}, admin {admin}"
                );
            }
            assert!(d.peers.is_empty());
        }
    }

    #[test]
    fn a_peer_s_folder_on_a_drive_only_the_user_has_is_found_when_it_runs_as_the_user() {
        let here = std::env::current_dir().unwrap();
        // Only where an elevated process runs beside an ordinary desktop
        // shell, as in an administrator terminal: CI's shell is elevated.
        let Some(drive) = crate::test_support::UserDrive::new(&here) else {
            return;
        };
        // A resume for a fleet with no command fails before anything starts,
        // so no terminal opens: the error says how far it got.
        for admin in [true, false] {
            let mut d = daemon();
            d.elevated = true;
            d.config.fleets[0].admin = admin;
            d.config.fleets[0].command = None;
            let said = d.spawn(
                &Spawn {
                    directory: drive.root().to_path_buf(),
                    resume: Some("abc".into()),
                    ..Spawn::default()
                },
                false,
            );
            let Response::Error { message } = said else {
                panic!("a terminal was opened: {said:?}");
            };
            if admin {
                // An administrator terminal does not have the user's drive.
                assert!(message.starts_with("there is no folder"), "{message}");
            } else {
                assert!(message.contains("opens a plain shell"), "{message}");
            }
        }
    }

    #[test]
    fn one_terminal_is_named_by_its_window_or_its_one_label() {
        let known = [
            (0x10, Some("Site QA".to_owned())),
            (0x20, Some("crew 2".to_owned())),
            (0x30, None),
            (0x40, Some("docs".to_owned())),
            (0x50, Some("Docs".to_owned())),
        ];
        assert_eq!(pick_terminal("site qa", &known), Ok(0x10));
        assert_eq!(pick_terminal("CREW 2", &known), Ok(0x20));
        assert_eq!(pick_terminal("48", &known), Ok(0x30));
        assert_eq!(pick_terminal("0x30", &known), Ok(0x30));
        assert_eq!(pick_terminal("0X10", &known), Ok(0x10));
        assert_eq!(
            pick_terminal("0x99", &known),
            Err("window 0x00000099 is no terminal Daifuku knows".into())
        );
        assert_eq!(
            pick_terminal("lead", &known),
            Err("no terminal is called `lead`".into())
        );
        // A label that reads as a number is still a label, and wins over a
        // window of that number.
        let numbered = [
            (0x2, None),
            (0x10, Some("2".to_owned())),
            (0x20, Some("0x1f".to_owned())),
        ];
        assert_eq!(pick_terminal("2", &numbered), Ok(0x10));
        assert_eq!(pick_terminal("0X1F", &numbered), Ok(0x20));
        assert_eq!(pick_terminal("0x2", &numbered), Ok(0x2));
        assert_eq!(
            pick_terminal("docs", &known),
            Err(
                "2 terminals are called `docs`: name one by its window, 0x00000040 or 0x00000050"
                    .into()
            )
        );
    }

    #[test]
    fn a_terminal_window_takes_digits_only() {
        let known = [(0x30, None), (0x10_064e, None)];
        for bad in ["+48", "0x+30", "0X+10064e", "abc"] {
            assert_eq!(
                pick_terminal(bad, &known),
                Err(format!("no terminal is called `{bad}`"))
            );
        }
    }

    #[test]
    fn a_terminal_still_open_after_the_wait_was_not_closed() {
        assert_eq!(
            close_outcome("site", true, &[]),
            Response::said("closed site")
        );
        assert!(matches!(
            close_outcome("site", false, &[]),
            Response::Error { message } if message.starts_with("asked site to close, and it is still open")
        ));
    }

    #[test]
    fn closing_a_terminal_says_what_of_its_agent_was_ended_and_what_was_left() {
        let leftover = |pid: u32, name: &str, ended: bool, reason: Option<&str>| Leftover {
            pid,
            name: name.into(),
            window: 7,
            ended,
            reason: reason.map(str::to_owned),
        };
        let found = [
            leftover(10, "node.exe", true, None),
            leftover(11, "ping.exe", false, None),
            leftover(
                12,
                "chrome.exe",
                false,
                Some("it shows a window of its own"),
            ),
            leftover(13, "bun.exe", true, None),
        ];
        assert_eq!(
            close_outcome("site", true, &found),
            Response::said(
                "closed site; ended what its agent left running: node.exe (10), bun.exe (13); left chrome.exe (12) running: it shows a window of its own"
            )
        );
    }

    /// A daemon with fleet `crew`, whose command runs an agent, in terminal
    /// 7, and `plain`, a shell, in 8.
    fn crew_daemon() -> Daemon {
        let mut d = daemon();
        d.config.fleets = vec![
            daifuku_core::config::Fleet {
                name: "crew".into(),
                command: Some("claude".into()),
                ..daifuku_core::config::Fleet::default()
            },
            daifuku_core::config::Fleet {
                name: "plain".into(),
                command: None,
                // Off crew's grid, so closing one never snaps the other on the live desktop.
                area: daifuku_core::config::Area::Right,
                ..daifuku_core::config::Fleet::default()
            },
        ];
        let mut crew = OpenFleet::new("crew");
        crew.slots = vec![Some(7)];
        let mut plain = OpenFleet::new("plain");
        plain.slots = vec![Some(8)];
        d.fleets.push(crew);
        d.fleets.push(plain);
        d
    }

    /// A process that runs until it is ended and starts nothing.
    /// A process that runs for a minute, without a console: the host of one is
    /// its child and can outlive it for a moment.
    fn sleeper() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        std::process::Command::new("ping.exe")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(DETACHED_PROCESS)
            .spawn()
            .unwrap()
    }

    /// The agent `agent` in terminal `w`, as a hook it ran names it: the
    /// hook, the agent, and 1 as the terminal's process.
    fn resident(d: &mut Daemon, w: u64, agent: u32) {
        d.note_resident(w, agent, &[99, agent, 1], 1);
    }

    #[test]
    fn what_a_program_with_a_window_started_is_left_running_with_it() {
        // The agent 20 started 30, which started 31 and showed a window only
        // while the terminal closed; 40 has no window; 50 names 31 as its
        // parent but started before it, so that id was another's; 60's
        // parent is not in the list.
        let found: Vec<(u64, process::Proc, u64)> = [
            (20, 1, 100),
            (30, 20, 110),
            (40, 20, 120),
            (31, 30, 111),
            (51, 50, 130),
            (50, 31, 90),
            (60, 99, 140),
        ]
        .into_iter()
        .map(|(pid, parent, at)| {
            let name = format!("{pid}.exe");
            (7, process::Proc { pid, parent, name }, at)
        })
        .collect();
        let windowed: std::collections::HashSet<u32> = [30].into_iter().collect();
        let mut theirs: Vec<u32> = started_by_spared(&found, &windowed, |_, _| true)
            .into_iter()
            .collect();
        theirs.sort_unstable();
        assert_eq!(theirs, [31]);
        // In whatever order they were found.
        let mut back = found.clone();
        back.reverse();
        let mut theirs: Vec<u32> = started_by_spared(&back, &windowed, |_, _| true)
            .into_iter()
            .collect();
        theirs.sort_unstable();
        assert_eq!(theirs, [31]);
        let none = std::collections::HashSet::new();
        assert!(started_by_spared(&found, &none, |_, _| true).is_empty());
        // Its id handed to another program with a window: 30 is gone.
        let gone = |p: &process::Proc, _| p.pid != 30;
        assert!(started_by_spared(&found, &windowed, gone).is_empty());
    }

    #[test]
    fn what_runs_in_a_terminal_comes_from_its_group_s_job_when_it_has_one() {
        // The agent 10 ran under the shell 20, in the group 30. The shell
        // started 40; 50 runs in the job, but its parent 90 ended; 60 is
        // nobody's.
        let proc = |pid: u32, parent: u32| process::Proc {
            pid,
            parent,
            name: format!("{pid}.exe"),
        };
        let all: HashMap<u32, process::Proc> = [
            proc(20, 30),
            proc(30, 1),
            proc(40, 20),
            proc(50, 90),
            proc(60, 1),
        ]
        .into_iter()
        .map(|p| (p.pid, p))
        .collect();
        let started = |pid: u32| Some(u64::from(pid) * 10);
        let chain = [(10, 100), (20, 200), (30, 300)];
        let pids = |found: Vec<(process::Proc, u64)>| -> Vec<u32> {
            found.into_iter().map(|(p, _)| p.pid).collect()
        };
        assert_eq!(
            pids(still_running(
                &all,
                started,
                &chain,
                Some(vec![50, 30, 20, 40, 50])
            )),
            [40, 50]
        );
        // One that left the group is still the terminal's.
        assert_eq!(
            pids(still_running(&all, started, &chain, Some(vec![30, 20]))),
            [40]
        );
        // A process given the shell's id after it ended is not the shell.
        assert_eq!(
            pids(still_running(
                &all,
                started,
                &[(10, 100), (20, 150)],
                Some(vec![20])
            )),
            [20]
        );
        // With no job, the tree: the process whose parent ended is missed.
        assert_eq!(pids(still_running(&all, started, &chain, None)), [40]);
        // Nor is a job the group does not run in asked.
        assert_eq!(
            pids(still_running(&all, started, &chain, Some(vec![50]))),
            [40]
        );
    }

    /// Runs [`Daemon::close_left`] as a sweep would `after` the agent was
    /// seen to end, with every window a terminal, and returns the windows it
    /// asked to close.
    fn close_left_after(d: &mut Daemon, after: std::time::Duration) -> Vec<u64> {
        for left in d.left.values_mut() {
            if let Leaving::Grace(since) = &mut left.wait {
                *since = std::time::Instant::now().checked_sub(after).unwrap();
            }
        }
        let asked = std::cell::RefCell::new(Vec::new());
        d.close_left(
            false,
            |_| true,
            |w| {
                asked.borrow_mut().push(w);
                true
            },
        );
        asked.into_inner()
    }

    #[test]
    fn a_terminal_daifuku_opened_closes_once_its_agent_ended() {
        let mut d = crew_daemon();
        let mut agent = sleeper();
        resident(&mut d, 7, agent.id());
        assert_eq!(d.residents.len(), 1);
        assert!(
            close_left_after(&mut d, LEFT_GRACE).is_empty(),
            "its agent runs"
        );
        let _ = agent.kill();
        let _ = agent.wait();
        // Seen to end now: it closes only once the grace passed.
        assert!(close_left_after(&mut d, std::time::Duration::ZERO).is_empty());
        assert!(d.residents.is_empty() && d.left.contains_key(&7));
        assert_eq!(close_left_after(&mut d, LEFT_GRACE), [7]);
        assert!(matches!(d.left[&7].wait, Leaving::Asked(_)));
        // Asked once: still open after that, it is left to whoever keeps it.
        if let Some(left) = d.left.get_mut(&7) {
            left.wait = Leaving::Asked(std::time::Instant::now().checked_sub(CLOSE_WAIT).unwrap());
        }
        assert!(close_left_after(&mut d, LEFT_GRACE).is_empty());
        assert!(matches!(d.left[&7].wait, Leaving::Kept));
        assert!(
            close_left_after(&mut d, LEFT_GRACE).is_empty(),
            "asked only once"
        );
        d.window_destroyed(7);
        assert!(d.left.is_empty());
    }

    #[test]
    fn a_terminal_whose_agent_ended_stays_while_what_it_started_runs() {
        let mut d = crew_daemon();
        // The agent is a cmd that started a ping and ended; the ping
        // outlives it, on the terminal's console as far as anyone can tell.
        let mut agent = std::process::Command::new("cmd.exe")
            .args([
                "/d",
                "/c",
                "start /b ping -n 60 127.0.0.1 >nul & ping -n 2 127.0.0.1 >nul",
            ])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        resident(&mut d, 7, agent.id());
        let _ = agent.wait();
        let _ = close_left_after(&mut d, std::time::Duration::ZERO);
        assert!(
            close_left_after(&mut d, LEFT_GRACE).is_empty(),
            "the ping runs"
        );
        let Leaving::Held(still) = &d.left[&7].wait else {
            panic!("not held");
        };
        let ping = still
            .iter()
            .find(|(p, _)| p.name.eq_ignore_ascii_case("ping.exe"))
            .map(|(p, at)| (p.pid, *at))
            .unwrap();
        assert!(
            close_left_after(&mut d, LEFT_GRACE).is_empty(),
            "still held"
        );
        assert!(process::end(ping.0, ping.1).unwrap());
        // The host of their console can take a moment longer than the ping.
        let start = std::time::Instant::now();
        let mut closed = close_left_after(&mut d, LEFT_GRACE);
        while closed.is_empty() && start.elapsed() < CLOSE_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(25));
            closed = close_left_after(&mut d, LEFT_GRACE);
        }
        assert_eq!(closed, [7]);
        assert!(!process::runs(ping.0, ping.1));
    }

    #[test]
    fn a_shell_named_by_an_early_hook_does_not_keep_the_terminal_open() {
        let mut d = crew_daemon();
        d.fleets[0].slots.push(Some(9));
        let (mut shell, mut agent) = (sleeper(), sleeper());
        // The first hook came within a second of the agent's start.
        d.note_resident(7, shell.id(), &[99, agent.id(), shell.id(), 1], 1);
        assert!(d.residents.contains_key(&shell.id()));
        // Another terminal's agent is none of its business.
        let mut far = sleeper();
        resident(&mut d, 9, far.id());
        d.note_resident(7, agent.id(), &[99, agent.id(), shell.id(), 1], 1);
        let mut left: Vec<u32> = d.residents.keys().copied().collect();
        left.sort_unstable();
        let mut agents = [agent.id(), far.id()];
        agents.sort_unstable();
        assert_eq!(left, agents, "the agent and not its shell");
        let _ = agent.kill();
        let _ = agent.wait();
        close_left_after(&mut d, std::time::Duration::ZERO);
        assert_eq!(close_left_after(&mut d, LEFT_GRACE), [7]);
        // An agent that runs another one stays: it named itself again.
        let mut inner = sleeper();
        let outer = far.id();
        d.watch_agent(outer, "outer");
        d.agent_processes.get_mut(&outer).unwrap().sure = true;
        d.note_resident(9, inner.id(), &[99, inner.id(), outer, 1], 1);
        assert_eq!(d.residents.len(), 2);
        for child in [&mut shell, &mut far, &mut inner] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    #[test]
    fn a_terminal_waits_for_someone_s_own_shell_as_for_what_its_agent_started() {
        let (mut d, notes) = with_snaps(r#"{"fleets":[{"name":"crew","count":1}]}"#);
        let mut record = OpenFleet::new("crew");
        record.slots = vec![Some(7)];
        d.fleets.push(record);
        let (mut agent, mut mine) = (sleeper(), sleeper());
        notes.panes.borrow_mut().push(mine.id());
        resident(&mut d, 7, agent.id());
        let _ = agent.kill();
        let _ = agent.wait();
        let _ = close_left_after(&mut d, std::time::Duration::ZERO);
        let long = LEFT_GRACE + std::time::Duration::from_secs(1);
        assert!(close_left_after(&mut d, long).is_empty(), "theirs runs");
        assert!(close_left_after(&mut d, long).is_empty(), "and still does");
        let _ = mine.kill();
        let _ = mine.wait();
        notes.panes.borrow_mut().clear();
        assert_eq!(close_left_after(&mut d, long), [7]);
    }

    #[test]
    fn terminals_whose_agents_ended_together_are_looked_at_one_a_sweep() {
        let (mut d, _) = with_snaps(r#"{"fleets":[{"name":"crew","count":2}]}"#);
        let mut record = OpenFleet::new("crew");
        record.slots = vec![Some(7), Some(8)];
        d.fleets.push(record);
        for w in [7, 8] {
            let mut agent = sleeper();
            resident(&mut d, w, agent.id());
            let _ = agent.kill();
            let _ = agent.wait();
        }
        let _ = close_left_after(&mut d, std::time::Duration::ZERO);
        let mut closed = close_left_after(&mut d, LEFT_GRACE);
        assert_eq!(closed.len(), 1, "finding the other shells takes a while");
        closed.extend(close_left_after(&mut d, LEFT_GRACE));
        closed.sort_unstable();
        assert_eq!(closed, [7, 8]);
    }

    #[test]
    fn a_shell_in_another_pane_of_the_window_keeps_it_open() {
        let proc = |pid, parent, name: &str| {
            let name = name.to_owned();
            (pid, process::Proc { pid, parent, name })
        };
        // The agent's shell 12, someone's 13, and the shell of a terminal of
        // another process.
        let all = HashMap::from([
            proc(10, 1, "WindowsTerminal.exe"),
            proc(11, 10, "OpenConsole.exe"),
            proc(12, 10, "pwsh.exe"),
            proc(13, 10, "pwsh.exe"),
            proc(20, 1, "WindowsTerminal.exe"),
            proc(21, 20, "pwsh.exe"),
        ]);
        let at = |pid: u32| Some(u64::from(pid) * 100);
        let chain = [(30, 3_000), (12, 1_200)];
        let kept = |here: Option<bool>| {
            let shells = other_shells(&all, at, &chain, 10, |pid| {
                assert_eq!(pid, 13, "only this one is asked about");
                here
            });
            shells.iter().map(|(p, _)| p.pid).collect::<Vec<_>>()
        };
        assert_eq!(kept(Some(true)), [13], "in this window");
        assert!(kept(Some(false)).is_empty(), "in another of its windows");
        assert_eq!(kept(None), [13], "nobody can tell");
        assert!(other_shells(&all, at, &chain, 0, |_| None).is_empty());
    }

    #[test]
    fn a_terminal_stays_while_another_agent_runs_in_it_or_windows_signs_out() {
        let mut d = crew_daemon();
        let mut agent = sleeper();
        resident(&mut d, 7, agent.id());
        let _ = agent.kill();
        let _ = agent.wait();
        // A second agent reported from it meanwhile.
        d.agents.apply(
            7,
            &daifuku_core::state::HookEvent {
                session_id: "s-2".into(),
                hook_event_name: "Stop".into(),
                ..daifuku_core::state::HookEvent::default()
            },
        );
        let _ = close_left_after(&mut d, std::time::Duration::ZERO);
        assert!(close_left_after(&mut d, LEFT_GRACE).is_empty());
        assert!(d.left.is_empty(), "in use again");

        // Windows signs out: what ends then is not looked at again.
        let mut d = crew_daemon();
        let mut agent = sleeper();
        resident(&mut d, 7, agent.id());
        let _ = agent.kill();
        let _ = agent.wait();
        d.close_left(true, |_| true, |_| panic!("closed while signing out"));
        assert!(d.residents.is_empty() && d.left.is_empty());
    }

    #[test]
    fn only_a_terminal_daifuku_opened_for_an_agent_waits_for_it_to_end() {
        let mut d = crew_daemon();
        let agent = std::process::id();
        resident(&mut d, 8, agent);
        resident(&mut d, 9, agent);
        assert!(
            d.residents.is_empty(),
            "a plain shell, and none of Daifuku's"
        );
        // The hook's chain does not lead to the terminal's process.
        d.note_resident(7, agent, &[99, agent, 2], 1);
        assert!(d.residents.is_empty());
        resident(&mut d, 7, agent);
        assert_eq!(d.residents[&agent].window, 7);

        // A peer opened without a fleet runs the first fleet's command.
        let mut d = crew_daemon();
        d.peers.push(Peer {
            window: 10,
            spawn: Spawn {
                directory: std::env::temp_dir(),
                ..Spawn::default()
            },
        });
        assert!(d.runs_agents(10));
        d.config.fleets.swap(0, 1);
        assert!(!d.runs_agents(10), "the first fleet opens a shell");
        assert!(d.runs_agents(7), "a fleet's own terminal");
    }

    #[test]
    fn an_agent_s_chain_runs_from_it_up_to_the_terminal_s_process() {
        let started = |pid: u32| (pid != 66).then_some(u64::from(pid) * 10);
        assert_eq!(
            resident_chain(20, &[10, 20, 30, 40, 50, 60], 50, started),
            Some(vec![(20, 200), (30, 300), (40, 400)])
        );
        // The hook itself is not the agent; the chain must reach the
        // terminal; a start that cannot be read leaves it out.
        assert_eq!(resident_chain(10, &[10, 20, 50], 50, started), None);
        assert_eq!(resident_chain(20, &[10, 20, 30], 50, started), None);
        assert_eq!(resident_chain(20, &[10, 20, 66, 50], 50, started), None);
        assert_eq!(resident_chain(20, &[10, 20, 50], 20, started), None);
        assert_eq!(resident_chain(20, &[10, 20, 0], 0, started), None);
    }

    #[test]
    fn closing_a_terminal_daifuku_does_not_know_is_an_error_and_closes_nothing() {
        let mut d = daemon();
        assert_eq!(
            d.close_terminal("site"),
            Response::error("no terminal is called `site`")
        );
        // A real window, but none of Daifuku's: the desktop.
        // SAFETY: no arguments.
        let desktop = daifuku_win::raw(unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow()
        });
        assert!(window::exists(desktop));
        assert_eq!(
            d.close_terminal(&desktop.to_string()),
            Response::error(format!(
                "window {desktop:#010x} is no terminal Daifuku knows"
            ))
        );
        // Labelled, but not a terminal: still not closed.
        d.labels.insert(desktop, "site".into());
        assert_eq!(
            d.close_terminal("site"),
            Response::error("no terminal is called `site`")
        );
        assert!(window::exists(desktop));
    }

    #[test]
    fn closing_a_fleet_the_config_does_not_know_is_an_error() {
        let mut d = daemon();
        assert!(matches!(
            d.close(Some("agnets")),
            Response::Error { message } if message.contains("no fleet called `agnets`")
        ));
        // A known fleet that is not open is closed already, demo included.
        for name in ["agents", "Demo"] {
            assert_eq!(
                d.close(Some(name)),
                Response::said("that fleet is not open"),
                "{name}"
            );
        }
        assert_eq!(d.close(None), Response::said("that fleet is not open"));
        d.config.fleets.clear();
        assert_eq!(d.close(None), Response::error("the config has no fleets"));
    }

    #[test]
    fn an_invalid_config_says_whether_the_defaults_are_in_use() {
        let dir = std::env::temp_dir().join(format!("daifukud-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daifuku.json");
        std::fs::write(&path, "{ not json").unwrap();
        let mut d = Daemon::new(path.clone(), false, events::Hooks::none());
        d.load_config();
        let started_invalid = d.status().config;
        for said in [d.open(Some("site"), false), d.close(Some("site"))] {
            let Response::Error { message } = said else {
                panic!("{said:?}")
            };
            assert!(
                message.starts_with("no fleet called `site`: the config file cannot be used, so the defaults are in use: "),
                "{message}"
            );
            assert!(message.contains("`daifuku config validate`"), "{message}");
        }
        std::fs::write(&path, r#"{"sound": true}"#).unwrap();
        d.load_config();
        std::fs::write(&path, "{ not json").unwrap();
        d.load_config();
        let broken_later = d.status().config;
        assert!(
            d.not_the_file()
                .is_some_and(|m| m.contains("the last good config is in use"))
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            started_invalid.contains("(invalid, using the defaults: "),
            "{started_invalid}"
        );
        assert!(
            broken_later.contains("(invalid, using the last good one: "),
            "{broken_later}"
        );
    }

    #[test]
    fn an_agent_whose_process_ended_is_forgotten_and_the_others_stay() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let event = |session: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: "PermissionRequest".into(),
            ..HookEvent::default()
        };
        // Two agents in one window, as two tabs: one process ends, one runs.
        let mut ends = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit"])
            .spawn()
            .unwrap();
        let mut runs = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        d.agents.apply(5, &event("gone"));
        d.agents.apply(5, &event("here"));
        d.watch_agent(ends.id(), "gone");
        d.watch_agent(runs.id(), "here");
        ends.wait().unwrap();
        d.reap_agents();
        assert_eq!(d.agents.session_state("gone"), None);
        assert_eq!(d.agents.session_state("here"), Some(AgentState::Waiting));
        assert_eq!(d.agents.window_state(5), Some(AgentState::Waiting));
        assert_eq!(d.agent_processes.len(), 1);
        let _ = runs.kill();
        let _ = runs.wait();
        d.reap_agents();
        assert_eq!(
            d.agents.window_state(5),
            None,
            "no agent left in the window"
        );
        assert!(d.agent_processes.is_empty());
    }

    #[test]
    fn a_late_hook_of_an_agent_whose_process_ended_does_not_bring_it_back() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let event = |name: &str, at: u64| HookEvent {
            session_id: "gone".into(),
            hook_event_name: name.into(),
            daifuku_at: Some(at),
            ..HookEvent::default()
        };
        let mut ends = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit"])
            .spawn()
            .unwrap();
        d.agents.apply(5, &event("PreToolUse", clock::ticks()));
        d.watch_agent(ends.id(), "gone");
        // Its last hook starts before it ends and comes in after the sweep.
        let last = clock::ticks();
        ends.wait().unwrap();
        d.reap_agents();
        assert!(!d.agents.apply(5, &event("PostToolUse", last)));
        assert_eq!(d.agents.window_state(5), None);
    }

    #[test]
    fn a_session_resumed_while_no_daemon_ran_is_taken_at_its_first_hook() {
        use daifuku_core::state::HookEvent;
        let event = |name: &str, at: u64| HookEvent {
            session_id: "s".into(),
            hook_event_name: name.into(),
            daifuku_at: Some(at),
            ..HookEvent::default()
        };
        let mut ends = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit"])
            .spawn()
            .unwrap();
        let pid = ends.id();
        let mark = process::started(pid)
            .map(|at| process_mark(pid, at, clock::boot_id()))
            .unwrap();
        let mut before = daemon();
        before.agents.apply(7, &event("PreToolUse", clock::ticks()));
        let saved = Saved {
            boot_id: clock::boot_id(),
            at: clock::ticks(),
            processes: vec![SavedProcess {
                pid,
                mark,
                sessions: vec!["s".into()],
                displaced: Vec::new(),
                sure: true,
            }],
            ..before.to_saved(0)
        };
        ends.wait().unwrap();
        // Resumed in a new process, whose first hook starts the daemon.
        let resumed = clock::ticks();
        let mut after = daemon();
        after.take_back(saved, clock::ticks(), |w| w == 7);
        assert_eq!(after.agents.window_state(7), None, "its process ended");
        assert!(after.agents.apply(7, &event("SessionStart", resumed)));
        assert_eq!(after.agents.window_state(7), Some(AgentState::Done));
    }

    #[test]
    fn stop_after_a_daemon_restart_still_keeps_an_idle_agent_s_session() {
        let config = r#"{"fleets":[{"name":"crew","count":1,"hotkey":null}]}"#;
        let (mut before, _) = with_snaps(config);
        let mut runs = sleeper();
        let pid = runs.id();
        let mut record = OpenFleet::new("crew");
        record.slots = vec![Some(7)];
        let folder = std::env::temp_dir();
        before.config.fleets[0].directory = Some(folder.clone());
        let mut idle = session_start(7, pid, "idle", "startup");
        idle.event.cwd = Some(folder.display().to_string());
        before.fleets.push(record.clone());
        before.report(7, &idle, &[1, pid], None);
        let saved = before.to_saved(clock::ticks());

        let take = |saved: &Saved| {
            let (mut d, notes) = with_snaps(config);
            d.config.fleets[0].directory = Some(folder.clone());
            d.take_back(saved.clone(), clock::ticks(), |w| w == 7);
            // Its made-up window is no terminal, so the fleet let go of it.
            d.fleets = vec![record.clone()];
            notes.holds.borrow_mut().push((pid, 7));
            d
        };
        let after = take(&saved);
        let (t, keep) = after.stop_plan(7);
        assert!(t.kept, "{t:?}");
        assert_eq!(keep.unwrap().resume.as_deref(), Some("idle"));

        // The same id on a process that started at another moment: the agent
        // is gone, and its session with it.
        let mut other = saved.clone();
        other.processes[0].mark = process_mark(pid, 1, clock::boot_id());
        let after = take(&other);
        assert!(after.agent_processes.is_empty());
        assert!(!after.agents.knows("idle"));

        // A save from before processes were kept takes the session back, as
        // it always did, and knows no process.
        let mut old = saved.clone();
        old.processes.clear();
        let after = take(&old);
        assert!(after.agents.knows("idle"));
        assert!(!after.stop_plan(7).0.kept);

        let _ = runs.kill();
        let _ = runs.wait();
        let after = take(&saved);
        assert!(!after.agents.knows("idle"), "it ended in between");
    }

    #[test]
    fn a_session_reported_again_from_a_new_process_stays_when_the_old_one_ends() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let event = HookEvent {
            session_id: "again".into(),
            hook_event_name: "PermissionRequest".into(),
            ..HookEvent::default()
        };
        let mut ended = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit"])
            .spawn()
            .unwrap();
        let mut runs = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Killed with its console: the window goes before a sweep sees the
        // process end.
        d.agents.apply(5, &event);
        d.watch_agent(ended.id(), "again");
        ended.wait().unwrap();
        d.window_destroyed(5);
        // The same session reports from another terminal before that sweep.
        d.agents.apply(6, &event);
        d.watch_agent(runs.id(), "again");
        d.reap_agents();
        assert_eq!(
            d.agents.window_state(6),
            Some(AgentState::Waiting),
            "the process the session ran in before ended it"
        );
        let _ = runs.kill();
        let _ = runs.wait();
        d.reap_agents();
        assert_eq!(d.agents.window_state(6), None);
        assert!(d.agent_processes.is_empty());
    }

    #[test]
    fn a_terminal_is_called_by_its_label_else_by_its_fleet_and_number() {
        let mut d = daemon();
        let mut record = OpenFleet::new("crew");
        record.slots = vec![Some(1), None, Some(3)];
        d.fleets.push(record);
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn {
                label: Some("site".into()),
                ..Spawn::default()
            },
        });
        assert_eq!(d.label_of(1).as_deref(), Some("crew 1"));
        assert_eq!(d.label_of(3).as_deref(), Some("crew 3"));
        assert_eq!(d.label_of(7).as_deref(), Some("site"));
        assert_eq!(d.label_of(9), None);
        d.labels.insert(3, "lead".into());
        assert_eq!(d.label_of(3).as_deref(), Some("lead"));
    }

    #[test]
    fn a_terminal_s_fleet_is_the_one_it_is_a_cell_of_or_its_peer_was_opened_for() {
        let mut d = daemon();
        let mut record = OpenFleet::new("crew");
        record.slots = vec![Some(1), None];
        d.fleets.push(record);
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn {
                fleet: Some("site".into()),
                ..Spawn::default()
            },
        });
        d.peers.push(Peer {
            window: 8,
            spawn: Spawn::default(),
        });
        assert_eq!(d.fleet_of(1).as_deref(), Some("crew"));
        assert_eq!(d.fleet_of(7).as_deref(), Some("site"));
        assert_eq!(d.fleet_of(8), None);
        assert_eq!(d.fleet_of(9), None);
    }

    #[test]
    fn a_label_with_a_line_break_or_for_no_window_is_refused() {
        let mut d = daemon();
        assert!(matches!(
            d.label(1, Some("a\nb")),
            Response::Error { message } if message.contains("label")
        ));
        assert!(matches!(
            d.label(0, Some("site")),
            Response::Error { message } if message.contains("no window")
        ));
    }

    #[test]
    fn the_session_shown_is_the_one_in_the_window_s_state() {
        use daifuku_core::state::HookEvent;
        let mut agents = Agents::new();
        let event = |session: &str, name: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        };
        agents.apply(5, &event("a", "UserPromptSubmit"));
        agents.apply(5, &event("b", "Stop"));
        let state = agents.window_state(5).unwrap();
        let shown = shown_session(&agents, 5, state).unwrap();
        assert_eq!(agents.session_state(&shown), Some(state));
        assert_eq!(shown_session(&agents, 6, state), None);
    }

    #[test]
    fn of_two_done_sessions_in_a_terminal_the_latest_is_shown() {
        use daifuku_core::state::HookEvent;
        let mut agents = Agents::new();
        let event = |session: &str, name: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        };
        // An earlier session left in the terminal, whose id sorts first.
        agents.apply(5, &event("a", "Stop"));
        agents.apply(5, &event("z", "UserPromptSubmit"));
        agents.apply(5, &event("z", "Stop"));
        let state = agents.window_state(5).unwrap();
        assert_eq!(state, AgentState::Done);
        assert_eq!(shown_session(&agents, 5, state).as_deref(), Some("z"));
    }

    fn kept(resume: Option<&str>, window: u64, boot_id: u64) -> Kept {
        Kept {
            spawn: Spawn {
                directory: format!(r"C:\src\{window}").into(),
                resume: resume.map(Into::into),
                ..Spawn::default()
            },
            window,
            boot_id,
            closed_with_fleet: false,
            in_cell: None,
            sign_in: None,
            asked: false,
            opening: None,
        }
    }

    /// The sign-in the tests run in, by its number.
    const HERE: u32 = 3;

    /// [`kept`] in start of Windows 1000 and sign-in `sign_in`.
    fn kept_in(session: &str, window: u64, sign_in: u32) -> Kept {
        Kept {
            sign_in: Some(sign_in),
            ..kept(Some(session), window, 1_000)
        }
    }

    fn sessions(spawns: &[Spawn]) -> Vec<&str> {
        spawns
            .iter()
            .map(|s| s.resume.as_deref().unwrap())
            .collect()
    }

    #[test]
    fn after_a_restart_only_the_peers_open_when_windows_stopped_come_back() {
        // Written in the start of Windows 500, before this one, 1000.
        let file = KeptFile {
            boot_id: 500,
            dormant_boot_id: 300,
            peers: vec![
                // Open when Windows stopped, with and without a session.
                kept(Some("a"), 2, 500),
                kept(None, 3, 500),
                // Dormant since the start before that and never restored.
                kept(Some("old"), 0, 300),
            ],
        };
        // A window of the same number exists now, but in another start.
        let Sorted {
            open,
            dormant,
            from,
            ..
        } = sort_kept(file, 1_000, HERE, |w| w == 2);
        assert!(open.is_empty());
        assert_eq!(sessions(&dormant), ["a"]);
        assert_eq!(from, 500);
    }

    #[test]
    fn after_a_daemon_restart_open_peers_stay_open_and_dormant_ones_dormant() {
        // Written earlier in this start of Windows, as before an install.
        let file = KeptFile {
            boot_id: 1_000,
            dormant_boot_id: 500,
            peers: vec![
                kept(Some("a"), 1, 1_000),
                kept(None, 2, 1_000),
                // Closed while no daemon ran: gone, not dormant.
                kept(Some("closed"), 4, 1_000),
                kept(Some("b"), 0, 500),
                kept(Some("older"), 0, 300),
            ],
        };
        let Sorted {
            open,
            dormant,
            from,
            ..
        } = sort_kept(file, 1_000, HERE, |w| w == 1 || w == 2);
        let windows: Vec<_> = open.iter().map(|(w, _, _)| *w).collect();
        assert_eq!(windows, [1, 2]);
        assert_eq!(sessions(&dormant), ["b"]);
        assert_eq!(from, 500);
        // A file of nothing but open peers has nothing dormant.
        let Sorted { dormant, .. } = sort_kept(
            KeptFile {
                boot_id: 1_000,
                dormant_boot_id: 0,
                peers: vec![kept(Some("x"), 0, 0)],
            },
            1_000,
            HERE,
            |_| false,
        );
        assert!(dormant.is_empty());
    }

    #[test]
    fn a_sign_out_closes_no_terminal_by_hand() {
        let file = |peers| KeptFile {
            boot_id: 1_000,
            dormant_boot_id: 500,
            peers,
        };
        // Open at the sign-out, one of them with a window number that a
        // terminal of this sign-in has now.
        let left = file(vec![
            kept_in("a", 1, 2),
            kept_in("b", 2, 2),
            // Closed by hand in this sign-in, while no daemon ran.
            kept_in("by-hand", 4, HERE),
            // Closed with its fleet before the sign-out.
            Kept {
                closed_with_fleet: true,
                ..kept_in("with-fleet", 0, 2)
            },
            kept(Some("last-start"), 0, 500),
        ]);
        let Sorted {
            open,
            dormant,
            closed,
            from,
            ..
        } = sort_kept(left, 1_000, HERE, |w| w == 1);
        assert!(open.is_empty(), "another sign-in's window is not ours");
        assert_eq!(sessions(&closed), ["a", "b", "with-fleet"]);
        assert_eq!(sessions(&dormant), ["last-start"]);
        assert_eq!(from, 500);
    }

    #[test]
    fn what_a_sign_out_left_waits_through_the_next_one_and_a_restart() {
        let dir = std::env::temp_dir().join(format!("daifukud-signout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        let write = |kept: &KeptFile| {
            std::fs::write(&file, serde_json::to_string(kept).unwrap()).unwrap();
        };
        let read = || peer::read_kept(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let here = process::session();
        let mut left = kept_in("a", 0x7fff_fff1, here + 7);
        left.boot_id = clock::boot_id();
        write(&KeptFile {
            boot_id: clock::boot_id(),
            dormant_boot_id: 0,
            peers: vec![left],
        });
        let start = || {
            let mut d = daemon();
            d.peers_file = Some(file.clone());
            d.load_peers();
            d
        };
        // The daemon after the sign-out writes the file back, and the one
        // after the next sign-out reads that.
        let first = start();
        let second = start();
        let after_restart = sort_kept(read(), clock::boot_id() + 1, here, |_| false);
        std::fs::remove_dir_all(&dir).unwrap();
        for d in [&first, &second] {
            assert_eq!(sessions(&d.closed), ["a"]);
            assert!(d.peers.is_empty());
        }
        assert_eq!(sessions(&after_restart.dormant), ["a"]);
    }

    #[test]
    fn a_terminal_that_is_gone_is_kept_when_its_sign_in_does_not_read() {
        for (then, now) in [(0, HERE), (HERE, 0)] {
            let Sorted { open, closed, .. } = sort_kept(
                KeptFile {
                    boot_id: 1_000,
                    dormant_boot_id: 0,
                    peers: vec![kept_in("open", 1, then), kept_in("gone", 2, then)],
                },
                1_000,
                now,
                |w| w == 1,
            );
            let windows: Vec<_> = open.iter().map(|(w, _, _)| *w).collect();
            assert_eq!(windows, [1]);
            assert_eq!(sessions(&closed), ["gone"]);
        }
    }

    #[test]
    fn with_no_start_of_windows_known_only_open_terminals_count() {
        let peers = |boot_id| {
            vec![
                kept(Some("a"), 1, boot_id),
                kept(Some("gone"), 2, boot_id),
                kept(Some("b"), 0, boot_id),
                Kept {
                    closed_with_fleet: true,
                    ..kept(Some("c"), 0, boot_id)
                },
            ]
        };
        // A file from a version that kept the start as a clock time, and
        // one this version wrote while the id did not read now.
        let old = KeptFile {
            boot_id: 0,
            dormant_boot_id: 0,
            peers: peers(0),
        };
        let unread = KeptFile {
            boot_id: 1_000,
            dormant_boot_id: 500,
            peers: peers(1_000),
        };
        for (file, boot_id) in [(old, 1_000), (unread, 0)] {
            let Sorted {
                open,
                dormant,
                closed,
                from,
                ..
            } = sort_kept(file, boot_id, HERE, |w| w == 1);
            let windows: Vec<_> = open.iter().map(|(w, _, _)| *w).collect();
            assert_eq!(windows, [1]);
            assert!(dormant.is_empty() && closed.is_empty());
            assert_eq!(from, 0);
        }
    }

    #[test]
    fn only_a_process_the_hook_ran_under_counts_as_its_agent() {
        // The client, then its ancestors, as the pipe found them.
        let sender = [30, 20, 10];
        assert_eq!(trusted_agent(Some(20), &sender), Some(20));
        assert_eq!(trusted_agent(Some(10), &sender), Some(10));
        // Not the hook itself, nothing it did not run under, nothing at all
        // when the pipe could not tell.
        assert_eq!(trusted_agent(Some(30), &sender), None);
        assert_eq!(trusted_agent(Some(99), &sender), None);
        assert_eq!(trusted_agent(Some(20), &[]), None);
        assert_eq!(trusted_agent(None, &sender), None);
    }

    #[test]
    fn a_peer_takes_no_session_from_a_hook_it_cannot_place() {
        let mut d = daemon();
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn::default(),
        });
        d.note_peer_session(7, "planted", None);
        assert_eq!(d.peers[0].spawn.resume, None);
    }

    #[test]
    fn only_a_fleet_that_resumes_keeps_its_terminals_with_their_sessions() {
        let mut d = daemon();
        let name = d.config.fleets[0].name.clone();
        let mut record = OpenFleet::new(&name);
        record.slots = vec![Some(5), Some(6)];
        record.folders = vec![(6, PathBuf::from(r"C:\src\b"))];
        d.fleets.push(record);
        assert!(d.resuming_cell(6).is_none());
        d.config.fleets[0].resume = true;
        // In the folder it started in, the one its sessions belong to.
        let (fleet, n, folder) = d.resuming_cell(6).unwrap();
        assert_eq!((fleet.as_str(), n), (name.as_str(), 2));
        assert_eq!(folder, PathBuf::from(r"C:\src\b"));
        assert!(d.resuming_cell(7).is_none());
        // Still only from a hook in the terminal itself.
        d.note_peer_session(6, "planted", None);
        assert!(d.peers.is_empty());
    }

    #[test]
    fn opening_a_fleet_resumes_only_its_own_cells_and_none_that_run_already() {
        let mut d = daemon();
        let kept = |fleet: &str, session: &str| Spawn {
            directory: PathBuf::from(r"C:\"),
            resume: Some(session.to_owned()),
            fleet: Some(fleet.to_owned()),
            cell: Some(peer::Cell::At(1)),
            ..Spawn::default()
        };
        d.closed = vec![kept("crew", "a"), kept("other", "b")];
        d.dormant = vec![Spawn {
            cell: None,
            ..kept("crew", "c")
        }];
        // Session `a` runs in a peer already, so nothing opens for it.
        d.peers.push(Peer {
            window: 9,
            spawn: Spawn {
                resume: Some("a".to_owned()),
                ..Spawn::default()
            },
        });
        let crew = daifuku_core::config::Fleet {
            name: "Crew".to_owned(),
            count: 2,
            resume: true,
            ..daifuku_core::config::Fleet::default()
        };
        assert!(d.resume_cells(&crew).notes.is_empty());
        let waiting: Vec<_> = d
            .closed
            .iter()
            .chain(&d.dormant)
            .filter_map(|s| s.resume.as_deref())
            .collect();
        assert_eq!(waiting, ["b", "c"]);
    }

    #[test]
    fn a_kept_cell_past_the_fleet_s_count_stays_for_restore() {
        let mut d = daemon();
        d.closed = vec![Spawn {
            directory: PathBuf::from(r"C:\"),
            resume: Some("far".to_owned()),
            fleet: Some("crew".to_owned()),
            cell: Some(peer::Cell::At(3)),
            adopted: true,
            ..Spawn::default()
        }];
        let crew = daifuku_core::config::Fleet {
            name: "crew".to_owned(),
            count: 2,
            resume: true,
            ..daifuku_core::config::Fleet::default()
        };
        let Resumed { notes, .. } = d.resume_cells(&crew);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("cell 3"), "{notes:?}");
        assert_eq!(d.closed.len(), 1);
    }

    #[test]
    fn what_a_fleet_kept_goes_once_it_no_longer_resumes() {
        let mut d = daemon();
        d.config.fleets[0].name = "crew".to_owned();
        let kept = |session: &str, adopted: bool| Spawn {
            directory: PathBuf::from(r"C:\"),
            resume: Some(session.to_owned()),
            fleet: Some("crew".to_owned()),
            cell: Some(peer::Cell::At(1)),
            adopted,
            ..Spawn::default()
        };
        d.dormant = vec![kept("a", true), kept("b", false)];
        d.closed = vec![kept("c", true)];
        d.config.fleets[0].resume = true;
        d.drop_unresumed();
        assert_eq!((d.dormant.len(), d.closed.len()), (2, 1));
        // Without `resume`, only what the fleet kept itself goes: a peer
        // `daifuku spawn` put in a cell stays for `daifuku restore`.
        d.config.fleets[0].resume = false;
        d.drop_unresumed();
        assert_eq!(d.dormant, [kept("b", false)]);
        assert!(d.closed.is_empty());
    }

    #[test]
    fn stop_does_not_say_it_keeps_a_peer_its_fleet_no_longer_resumes() {
        let mut d = daemon();
        d.config.fleets[0].name = "crew".to_owned();
        d.config.fleets[0].resume = false;
        d.peers.push(Peer {
            window: 9,
            spawn: Spawn {
                directory: PathBuf::from(r"C:\src\crew-1"),
                resume: Some("p-1".to_owned()),
                fleet: Some("crew".to_owned()),
                cell: Some(peer::Cell::At(1)),
                adopted: true,
                ..Spawn::default()
            },
        });
        let (t, keep) = d.stop_plan(9);
        assert!(keep.is_none());
        assert!(!t.kept, "a fleet close would not keep it either");
        d.config.fleets[0].resume = true;
        let (t, _) = d.stop_plan(9);
        assert!(t.kept, "kept while its fleet resumes");
    }

    #[test]
    fn each_user_saves_to_files_of_their_own() {
        let dir = std::path::Path::new(r"C:\ProgramData\Daifuku");
        let a = SavedFiles::in_dir(dir, Some("S-1-5-21-1-2-3-1001"));
        let b = SavedFiles::in_dir(dir, Some("S-1-5-21-1-2-3-1002"));
        assert_eq!(a.state, dir.join("state-S-1-5-21-1-2-3-1001.json"));
        assert_eq!(a.peers, dir.join("peers-S-1-5-21-1-2-3-1001.json"));
        assert_eq!(a.tasks, dir.join("tasks-S-1-5-21-1-2-3-1001.json"));
        assert_ne!(a.state, b.state);
        assert_ne!(a.peers, b.peers);
        assert_eq!(a.legacy_state, Some(dir.join("state.json")));
        let shared = SavedFiles::in_dir(dir, None);
        assert_eq!(shared.state, dir.join("state.json"));
        assert_eq!(shared.legacy_state, None);
    }

    #[test]
    fn the_shared_state_file_is_read_only_until_the_user_has_one() {
        let dir = std::env::temp_dir().join(format!("daifuku-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("state-S-1.json");
        let legacy = dir.join("state.json");
        std::fs::write(&legacy, "{}").unwrap();
        assert_eq!(state_to_read(&own, Some(&legacy)), legacy.as_path());
        std::fs::write(&own, "{}").unwrap();
        assert_eq!(state_to_read(&own, Some(&legacy)), own.as_path());
        assert_eq!(state_to_read(&own, None), own.as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_replaces_the_file_whole_and_leaves_nothing_beside_it() {
        let dir = std::env::temp_dir().join(format!("daifuku-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        std::fs::write(&file, "an older save that was longer than the new one").unwrap();
        replace_file(&file, "new", &setup::private_file_sddl(None, false)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, [std::ffi::OsString::from("peers.json")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The owner of the file at `path`, whether its access list is
    /// protected, and who each of its entries lets in, read back from disk.
    fn access_of(path: &std::path::Path) -> (String, bool, Vec<String>) {
        let sddl = setup::file_sddl(path).unwrap();
        let (owner, dacl) = sddl.split_once("D:").unwrap();
        let owner = owner.strip_prefix("O:").unwrap().to_owned();
        let (flags, aces) = dacl.split_once('(').unwrap_or((dacl, ""));
        let who = aces
            .split('(')
            .map(|ace| {
                ace.trim_end_matches(')')
                    .rsplit(';')
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        (owner, flags.contains('P'), who)
    }

    #[test]
    fn the_saved_state_and_peers_are_closed_to_other_users() {
        let dir = std::env::temp_dir().join(format!("daifuku-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sid = setup::user_sid().unwrap();
        let mut d = daemon();
        d.state_file = Some(dir.join("state.json"));
        d.peers_file = Some(dir.join("peers.json"));
        // A save cut short before keeps its file, made with the folder's
        // access, beside the one it was for.
        std::fs::write(dir.join("state.json.new"), "cut short").unwrap();
        d.save(true);
        d.save_peers();
        let access = setup::canonical_sddl(&setup::private_file_sddl(Some(&sid), false)).unwrap();
        for file in ["state.json", "peers.json"] {
            let path = dir.join(file);
            assert_eq!(setup::file_sddl(&path).unwrap(), access, "{file}");
            let (owner, protected, who) = access_of(&path);
            assert!(protected, "{file} takes entries from its folder");
            assert_eq!(who[..2], ["SY", "BA"], "{file}");
            assert_eq!(who[2..], [owner], "{file}");
            assert!(std::fs::read_to_string(&path).is_ok(), "{file}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tasks_and_usage_numbers_are_closed_to_other_users_as_the_state_is() {
        use daifuku_core::usage::{Limits, Window};
        let dir =
            std::env::temp_dir().join(format!("daifuku-private-books-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sid = setup::user_sid().unwrap();
        let mut d = daemon();
        d.queue.file = Some(dir.join("tasks.json"));
        d.usage.file = Some(dir.join("usage.json"));
        d.usage_report(&UsageReport {
            usage: Limits {
                five_hour: Some(Window {
                    used: 40,
                    resets_at: wall_seconds() + 3600,
                }),
                seven_day: None,
            },
            folder: r"C:\Users\me\.claude".into(),
            window: None,
        });
        d.queue.claim(queue::Claim {
            backlog: dir.join("BACKLOG.md"),
            id: "T1".into(),
            window: 7,
            session: "s".into(),
            since: now_stamp(),
            fleet: None,
            was: None,
            over: false,
        });
        d.queue.save(&d.saved_access);
        let access = setup::canonical_sddl(&setup::private_file_sddl(Some(&sid), false)).unwrap();
        for file in ["tasks.json", "usage.json"] {
            let path = dir.join(file);
            assert_eq!(setup::file_sddl(&path).unwrap(), access, "{file}");
            let (owner, protected, who) = access_of(&path);
            assert!(protected, "{file} takes entries from its folder");
            assert_eq!(who[..2], ["SY", "BA"], "{file}");
            assert_eq!(who[2..], [owner], "{file}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peer_in_a_cell_is_kept_with_its_fleet_and_cell_and_read_back_so() {
        let dir = std::env::temp_dir().join(format!("daifuku-cells-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        let mut d = daemon();
        d.peers_file = Some(file.clone());
        let (inside, beside) = (0x7fff_ffe0, 0x7fff_ffe4);
        let mut crew = OpenFleet::new("crew");
        crew.slots = vec![None, Some(inside)];
        d.fleets.push(crew);
        for window in [inside, beside] {
            d.peers.push(Peer {
                window,
                spawn: Spawn {
                    directory: r"C:\src".into(),
                    resume: Some(format!("s{window:x}")),
                    cell: Some(peer::Cell::At(2)),
                    ..Spawn::default()
                },
            });
        }
        d.save_peers();
        let read = peer::read_kept(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let cells: Vec<_> = read.peers.iter().map(|k| k.in_cell.clone()).collect();
        let seat = FleetCell {
            fleet: "crew".into(),
            cell: 2,
        };
        // Only the one the fleet holds; the other asked for the cell too,
        // but opened beside the fleet.
        assert_eq!(cells, [Some(seat.clone()), None]);
        let Sorted { open, .. } =
            sort_kept(read.clone(), read.boot_id, process::session(), |_| true);
        let seats: Vec<_> = open.into_iter().map(|(w, _, c)| (w, c)).collect();
        assert_eq!(seats, [(inside, Some(seat)), (beside, None)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peer_closed_while_the_daemon_runs_leaves_the_peers_file() {
        let dir = std::env::temp_dir().join(format!("daifuku-peers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        let mut d = daemon();
        d.peers_file = Some(file.clone());
        // No window has this handle, so nothing about it is real but the
        // record.
        let w = 0x7fff_fff0;
        d.peers.push(Peer {
            window: w,
            spawn: Spawn {
                directory: r"C:\src".into(),
                resume: Some("abc".into()),
                ..Spawn::default()
            },
        });
        d.save_peers();
        assert_eq!(
            peer::read_kept(&std::fs::read_to_string(&file).unwrap())
                .unwrap()
                .peers
                .len(),
            1
        );
        d.window_destroyed(w);
        assert!(
            peer::read_kept(&std::fs::read_to_string(&file).unwrap())
                .unwrap()
                .peers
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peers_file_that_does_not_read_is_never_saved_over() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("daifuku-unread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        let spawn_one = |d: &mut Daemon| {
            d.peers.push(Peer {
                window: 0x7fff_ffe8,
                spawn: Spawn {
                    directory: r"C:\src".into(),
                    resume: Some("abc".into()),
                    ..Spawn::default()
                },
            });
            d.save_peers();
        };
        // Written by a later version, with a cell this one does not know.
        let foreign = r#"{"boot_id": 1, "dormant_boot_id": 1, "peers": [{"spawn": {"directory": "C:\\old", "resume": "def", "cell": "last"}, "window": 0, "boot_id": 1}]}"#;
        // Whole, but held by another program while the daemon starts.
        let dormant = KeptFile {
            boot_id: 1,
            dormant_boot_id: 1,
            peers: vec![Kept {
                spawn: Spawn {
                    directory: r"C:\old".into(),
                    resume: Some("def".into()),
                    ..Spawn::default()
                },
                window: 0,
                boot_id: 1,
                closed_with_fleet: false,
                in_cell: None,
                sign_in: None,
                asked: false,
                opening: None,
            }],
        };
        let held = serde_json::to_string(&dormant).unwrap();
        for (text, lock) in [(foreign, false), (held.as_str(), true)] {
            std::fs::write(&file, text).unwrap();
            let mut d = daemon();
            d.peers_file = Some(file.clone());
            let holder = lock.then(|| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&file)
                    .unwrap()
            });
            d.load_peers();
            drop(holder);
            spawn_one(&mut d);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peers_file_held_for_a_moment_at_start_is_read() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("daifuku-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("peers.json");
        let kept = KeptFile {
            boot_id: 1,
            dormant_boot_id: 1,
            peers: vec![Kept {
                spawn: Spawn {
                    directory: r"C:\old".into(),
                    resume: Some("def".into()),
                    ..Spawn::default()
                },
                window: 0,
                boot_id: 1,
                closed_with_fleet: false,
                in_cell: None,
                sign_in: None,
                asked: false,
                opening: None,
            }],
        };
        std::fs::write(&file, serde_json::to_string(&kept).unwrap()).unwrap();
        // A scanner or a backup tool lets go of it soon after the daemon
        // starts at logon.
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(holder);
        });
        let mut d = daemon();
        d.peers_file = Some(file.clone());
        d.load_peers();
        release.join().unwrap();
        assert_eq!(d.dormant.len(), 1);
        assert!(d.peers_file.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_file_held_for_a_moment_at_start_is_read() {
        use daifuku_core::state::HookEvent;
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("daifuku-held-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("state.json");
        let event = |name: &str, at: u64| HookEvent {
            session_id: "s".into(),
            hook_event_name: name.into(),
            daifuku_at: Some(at),
            ..HookEvent::default()
        };
        let mut before = daemon();
        before.state_file = Some(file.clone());
        before.agents.apply(7, &event("PreToolUse", 10));
        before.agents.apply(7, &event("SessionEnd", 30));
        before.save(true);
        let mut after = daemon();
        after.state_file = Some(file.clone());
        // A scanner or a backup tool lets go of it soon after the daemon
        // starts at logon.
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(holder);
        });
        after.restore();
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // The save came back: a late hook of the session that ended is still late.
        assert!(!after.agents.apply(7, &event("PostToolUse", 20)));
    }

    #[test]
    fn a_session_that_runs_already_is_not_restored() {
        use daifuku_core::state::HookEvent;
        let mut d = daemon();
        let spawn = |id: &str| Spawn {
            directory: r"C:\no\such\folder".into(),
            resume: Some(id.into()),
            ..Spawn::default()
        };
        d.peers.push(Peer {
            window: 9,
            spawn: spawn("in-a-peer"),
        });
        d.agents.apply(
            5,
            &HookEvent {
                session_id: "elsewhere".into(),
                hook_event_name: "Stop".into(),
                ..HookEvent::default()
            },
        );
        assert!(d.running(&spawn("in-a-peer")).is_some());
        assert!(d.running(&spawn("elsewhere")).is_some());
        assert_eq!(d.running(&spawn("free")), None);
    }

    #[test]
    fn peers_closed_with_their_fleet_stay_restorable_until_the_next_restart() {
        let closed = |resume, boot_id| Kept {
            closed_with_fleet: true,
            ..kept(resume, 0, boot_id)
        };
        let file = KeptFile {
            boot_id: 1_000,
            dormant_boot_id: 500,
            peers: vec![
                closed(Some("crew"), 1_000),
                closed(None, 1_000),
                kept(Some("b"), 0, 500),
            ],
        };
        // A daemon restart in the same start of Windows keeps them closed
        // with their fleet, beside the dormant ones.
        let Sorted {
            dormant,
            closed: kept_closed,
            ..
        } = sort_kept(file.clone(), 1_000, HERE, |_| false);
        assert_eq!(sessions(&dormant), ["b"]);
        assert_eq!(sessions(&kept_closed), ["crew"]);
        // After a restart they are dormant, the older ones gone.
        let Sorted {
            dormant,
            closed: kept_closed,
            from,
            ..
        } = sort_kept(file, 2_000, HERE, |_| false);
        assert_eq!(sessions(&dormant), ["crew"]);
        assert!(kept_closed.is_empty());
        assert_eq!(from, 1_000);
    }

    #[test]
    fn a_fleet_close_keeps_its_peers_with_a_session_for_restore() {
        let mut d = daemon();
        // Handles no window has: as terminals that went.
        let (gone, no_session, other) = (0x7fff_fff1, 0x7fff_fff2, 0x7fff_fff3);
        for (window, resume) in [(gone, Some("s1")), (no_session, None), (other, Some("s3"))] {
            d.peers.push(Peer {
                window,
                spawn: kept(resume, window, 0).spawn,
            });
        }
        d.keep_closed_peers(&[gone, no_session]);
        assert_eq!(sessions(&d.closed), ["s1"]);
        let left: Vec<u64> = d.peers.iter().map(|p| p.window).collect();
        assert_eq!(left, [other], "only the fleet's peers leave");
        // A dry run lists them with the dormant ones, and forget drops both.
        let Response::Restored { peers } = d.restore_peers(true, false) else {
            panic!("not a restore answer");
        };
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].session_id, "s1");
        d.restore_peers(false, true);
        assert!(d.closed.is_empty() && d.dormant.is_empty());
    }

    /// A daemon with two peers, `asked` and `other`, the first in a window it
    /// was just asked to close with its fleet, and that is still open.
    fn asked_to_close(dir: &std::path::Path) -> (Daemon, u64) {
        let (asked, other) = (0x7fff_fff1, 0x7fff_fff2);
        let mut d = daemon();
        d.peers_file = Some(dir.join("peers.json"));
        for (window, session) in [(asked, "asked"), (other, "other")] {
            d.peers.push(Peer {
                window,
                spawn: kept(Some(session), window, 0).spawn,
            });
        }
        d.note_asked(&[asked]);
        d.save_peers();
        (d, asked)
    }

    /// An event of session `session`'s main thread, from no process.
    fn event(session: &str, name: &str) -> HookMessage {
        HookMessage {
            window: 0,
            event: daifuku_core::state::HookEvent {
                session_id: session.into(),
                hook_event_name: name.into(),
                ..daifuku_core::state::HookEvent::default()
            },
            pid: None,
            ask: false,
        }
    }

    #[test]
    fn a_terminal_that_goes_after_the_wait_is_closed_with_its_fleet() {
        let folder = tempfile::Folder::new();
        let (mut d, w) = asked_to_close(&folder.0);
        // The turn it was in still ends meanwhile.
        d.report(w, &event("asked", "PostToolUse"), &[], None);
        d.report(w, &event("asked", "Stop"), &[], None);
        d.window_destroyed(w);
        assert_eq!(sessions(&d.closed), ["asked"]);
        assert_eq!(waiting_in_file(&d), ["asked"]);
        assert!(d.asked.is_empty());
        // The other was closed by hand.
        d.window_destroyed(0x7fff_fff2);
        assert_eq!(sessions(&d.closed), ["asked"]);
    }

    #[test]
    fn a_terminal_its_owner_goes_on_with_is_closed_by_hand_again() {
        let folder = tempfile::Folder::new();
        let (mut d, w) = asked_to_close(&folder.0);
        // Another session's prompt, as an agent run by this one sends, says
        // nothing.
        d.report(w, &event("inner", "UserPromptSubmit"), &[], None);
        assert!(d.asked.contains_key(&w));
        d.report(w, &event("asked", "UserPromptSubmit"), &[], None);
        assert!(d.asked.is_empty());
        d.window_destroyed(w);
        assert!(d.closed.is_empty());
    }

    #[test]
    fn a_session_its_owner_left_with_clear_stays_left() {
        let folder = tempfile::Folder::new();
        let (mut d, w) = asked_to_close(&folder.0);
        // As the agent in it reports a `/clear`: the peer moves on.
        d.peers[0].spawn.resume = Some("next".into());
        let mut clear = event("next", "SessionStart");
        clear.event.source = Some("clear".into());
        d.report(w, &clear, &[], None);
        assert_eq!(d.asked[&w].resume.as_deref(), Some("next"));
        d.report(w, &event("next", "UserPromptSubmit"), &[], None);
        assert!(d.asked.is_empty());
        d.window_destroyed(w);
        assert!(d.closed.is_empty());
    }

    #[test]
    fn a_subagent_s_prompt_is_not_its_owner_s() {
        let folder = tempfile::Folder::new();
        let (mut d, w) = asked_to_close(&folder.0);
        let mut sub = event("asked", "UserPromptSubmit");
        sub.event.agent_id = Some("sub".into());
        d.report(w, &sub, &[], None);
        assert!(d.asked.contains_key(&w));
    }

    #[test]
    fn both_files_say_which_sign_in_they_are_from() {
        let folder = tempfile::Folder::new();
        let (d, _) = asked_to_close(&folder.0);
        let text = std::fs::read_to_string(d.peers_file.as_ref().unwrap()).unwrap();
        let here = Some(process::session());
        let read = peer::read_kept(&text).unwrap();
        assert!(read.peers.iter().all(|k| k.sign_in == here), "{read:?}");
        assert_eq!(d.to_saved(0).sign_in, here);
    }

    #[test]
    fn a_daemon_that_starts_in_between_knows_what_was_asked_to_close() {
        let folder = tempfile::Folder::new();
        let (mut d, w) = asked_to_close(&folder.0);
        // A fleet's own terminal, no peer, that `stop-agents` asked.
        let stopped = 0x7fff_fff3;
        d.asked
            .insert(stopped, kept(Some("stopped"), stopped, 0).spawn);
        d.save_peers();
        let text = std::fs::read_to_string(d.peers_file.as_ref().unwrap()).unwrap();
        let read = |alive: &[u64]| {
            let mut file = peer::read_kept(&text).unwrap();
            // Over ssh the tests run where nobody signs in.
            for k in &mut file.peers {
                k.sign_in = Some(HERE);
            }
            sort_kept(file, clock::boot_id(), HERE, |w| alive.contains(&w))
        };
        let still = read(&[w, stopped]);
        let peers: Vec<u64> = still.open.iter().map(|(w, _, _)| *w).collect();
        assert_eq!(peers, [w], "a fleet's own terminal is no peer");
        let asked: Vec<u64> = still.asked.iter().map(|(w, _)| *w).collect();
        assert_eq!(asked, [w, stopped]);
        assert!(still.closed.is_empty());
        let went = read(&[]);
        assert_eq!(sessions(&went.closed), ["asked", "stopped"]);
    }

    /// A daemon with a peer in each of `n` windows of one Windows Terminal,
    /// the process `host`.
    fn hosted(n: u64, host: u32) -> (Daemon, Vec<u64>, tempfile::Folder) {
        let folder = tempfile::Folder::new();
        let mut d = daemon();
        d.peers_file = Some(folder.0.join("peers.json"));
        d.hosts.insert(host, process::Watch::open(host).unwrap());
        let windows: Vec<u64> = (0..n).map(|i| 0x7fff_ff10 + i).collect();
        for &window in &windows {
            d.host_of.insert(window, host);
            d.peers.push(Peer {
                window,
                spawn: kept(Some(&format!("s{window:x}")), window, 0).spawn,
            });
        }
        (d, windows, folder)
    }

    #[test]
    fn terminals_that_went_with_their_windows_terminal_are_kept() {
        let mut host = sleeper();
        let (mut d, windows, _folder) = hosted(3, host.id());
        for &w in &windows {
            d.window_destroyed(w);
        }
        assert!(d.peers.is_empty() && d.closed.is_empty());
        // The process outlives its windows by a moment.
        d.settle_went();
        assert!(d.closed.is_empty());
        let _ = host.kill();
        let _ = host.wait();
        d.settle_went();
        assert_eq!(d.closed.len(), 3);
        assert_eq!(waiting_in_file(&d).len(), 3);
    }

    #[test]
    fn terminals_that_closed_because_their_agents_ended_are_not_kept() {
        let mut host = sleeper();
        let (mut d, windows, _folder) = hosted(2, host.id());
        for &w in &windows {
            d.left.insert(
                w,
                Left {
                    chain: Vec::new(),
                    wait: Leaving::Asked(std::time::Instant::now()),
                },
            );
        }
        // The last two of their Windows Terminal, which ends with them.
        d.window_destroyed(windows[0]);
        d.settle_went();
        d.window_destroyed(windows[1]);
        let _ = host.kill();
        let _ = host.wait();
        d.settle_went();
        d.settle_went();
        assert!(d.closed.is_empty(), "{:?}", d.closed);
        assert!(waiting_in_file(&d).is_empty());
    }

    // ---- cross ----
    /// Fleet `crew` of three that resumes, its sessions a, b and c at work in
    /// windows of one Windows Terminal, the process `host`.
    fn crew_at_work(host: u32) -> (Daemon, Notes, tempfile::Folder) {
        let (mut d, notes, folder) = waiting_crew(&[]);
        d.hosts.insert(host, process::Watch::open(host).unwrap());
        for (window, spawn) in (0x7fff_ff10..).zip(std::mem::take(&mut d.dormant)) {
            d.host_of.insert(window, host);
            d.peers.push(Peer { window, spawn });
        }
        (d, notes, folder)
    }

    /// Ends `host`, and tells the daemon that the windows went.
    fn dies(d: &mut Daemon, host: &mut std::process::Child) {
        let _ = host.kill();
        let _ = host.wait();
        let windows: Vec<u64> = d.peers.iter().map(|p| p.window).collect();
        for w in windows {
            d.window_destroyed(w);
        }
    }

    #[test]
    fn the_key_right_after_windows_terminal_died_opens_the_sessions_again() {
        let mut host = sleeper();
        let (mut d, notes, _folder) = crew_at_work(host.id());
        dies(&mut d, &mut host);
        // Before the next sweep, at most two seconds later.
        let said = d.open(Some("crew"), true);
        d.settle_went();
        assert_eq!(
            *notes.opened.borrow(),
            ["a", "b", "c"],
            "{said:?}, waiting: {:?}",
            sessions(&d.closed)
        );
    }

    #[test]
    fn restore_right_after_windows_terminal_died_knows_the_sessions() {
        let mut host = sleeper();
        let (mut d, _notes, _folder) = crew_at_work(host.id());
        dies(&mut d, &mut host);
        let Response::Restored { peers } = d.restore_peers(true, false) else {
            panic!("not restored");
        };
        assert_eq!(peers.len(), 3);
        assert!(peers.iter().all(|p| p.error.is_none()), "{peers:?}");
    }

    #[test]
    fn forget_right_after_windows_terminal_died_forgets_them() {
        let mut host = sleeper();
        let (mut d, _notes, _folder) = crew_at_work(host.id());
        dies(&mut d, &mut host);
        d.restore_peers(false, true);
        d.settle_went();
        assert!(d.closed.is_empty(), "{:?}", sessions(&d.closed));

        // Nor when that is still open.
        let mut host = sleeper();
        let (mut d, _notes, _folder) = crew_at_work(host.id());
        let windows: Vec<u64> = d.peers.iter().map(|p| p.window).collect();
        for w in windows {
            d.window_destroyed(w);
        }
        d.restore_peers(false, true);
        let _ = host.kill();
        let _ = host.wait();
        d.settle_went();
        assert!(d.closed.is_empty(), "{:?}", sessions(&d.closed));
    }

    #[test]
    fn a_sweep_after_windows_terminal_died_the_key_opens_the_sessions() {
        let mut host = sleeper();
        let (mut d, notes, _folder) = crew_at_work(host.id());
        dies(&mut d, &mut host);
        d.settle_went();
        d.open(Some("crew"), true);
        assert_eq!(*notes.opened.borrow(), ["a", "b", "c"]);
    }

    #[test]
    fn nothing_starts_while_it_is_open_whether_windows_terminal_died() {
        // Its windows went, and the process has yet to end.
        let mut host = sleeper();
        let (mut d, notes, _folder) = crew_at_work(host.id());
        let windows: Vec<u64> = d.peers.iter().map(|p| p.window).collect();
        for w in windows {
            d.window_destroyed(w);
        }
        for _ in 0..3 {
            let said = d.open(Some("crew"), true);
            assert!(matches!(said, Response::Error { .. }), "{said:?}");
            assert!(text(&said).contains("only just closed"), "{said:?}");
        }
        assert!(d.fleets.is_empty(), "no fresh agent in a cell");
        let Response::Restored { peers } = d.restore_peers(false, false) else {
            panic!("not a restore answer");
        };
        assert_eq!(peers.len(), 3);
        assert!(peers.iter().all(|p| p.error.is_some()), "{peers:?}");
        // Asking is no look: the sweep still has both of its own.
        d.settle_went();
        assert!(matches!(d.open(Some("crew"), true), Response::Error { .. }));
        let _ = host.kill();
        let _ = host.wait();
        assert!(matches!(d.open(Some("crew"), true), Response::Ok { .. }));
        assert_eq!(*notes.opened.borrow(), ["a", "b", "c"]);
    }

    #[test]
    fn a_cell_waits_in_the_file_while_the_config_has_a_mistake() {
        let folder = tempfile::Folder::new();
        let mut d = daemon();
        d.config_path = folder.0.join("daifuku.json");
        d.peers_file = Some(folder.0.join("peers.json"));
        let own = crate::test_support::OwnWindow::new();
        d.peers.push(Peer {
            window: own.0,
            spawn: kept(Some("s"), own.0, 0).spawn,
        });
        let seat = FleetCell {
            fleet: "work".into(),
            cell: 2,
        };
        let in_file = |d: &Daemon| {
            let text = std::fs::read_to_string(d.peers_file.as_ref().unwrap()).unwrap();
            peer::read_kept(&text).unwrap().peers[0].in_cell.clone()
        };
        std::fs::write(&d.config_path, "{ no").unwrap();
        d.load_config();
        d.rejoin_fleets(vec![(own.0, seat.clone())]);
        d.save_peers();
        assert_eq!(in_file(&d), Some(seat.clone()));
        // Empty or gone for a moment, as while an editor saves it.
        std::fs::write(&d.config_path, "\n").unwrap();
        d.load_config();
        std::fs::remove_file(&d.config_path).unwrap();
        d.load_config();
        d.save_peers();
        assert_eq!(in_file(&d), Some(seat.clone()));
        // Mended, and the fleet is not in it: let go.
        std::fs::write(&d.config_path, r#"{"fleets":[]}"#).unwrap();
        d.load_config();
        assert_eq!(in_file(&d), None);
        // Nor is one held that a good config does not know.
        d.rejoin_fleets(vec![(own.0, seat)]);
        assert!(d.seats.is_empty());
    }

    #[test]
    fn what_is_not_known_yet_is_kept_when_the_daemon_stops() {
        let mut host = sleeper();
        let (mut d, windows, _folder) = hosted(1, host.id());
        d.window_destroyed(windows[0]);
        assert_eq!(waiting_in_file(&d).len(), 1, "it may have gone with it");
        d.settle_went();
        d.settle_went();
        assert!(waiting_in_file(&d).is_empty(), "closed by hand");
        let _ = host.kill();
        let _ = host.wait();
    }

    #[test]
    fn a_terminal_closed_by_hand_is_let_go_also_as_the_last_one() {
        // One of three: the process runs on.
        let mut host = sleeper();
        let (mut d, windows, _folder) = hosted(3, host.id());
        d.window_destroyed(windows[0]);
        d.settle_went();
        d.settle_went();
        assert!(d.closed.is_empty() && d.went.is_empty());
        let _ = host.kill();
        let _ = host.wait();
        // The last one takes the process along, which ends well; one that
        // ends with an error took the window along.
        assert!(!died(true, Some(0), 1) && !died(true, None, 1));
        assert!(died(true, Some(0xc000_0005), 1));
        assert!(died(true, Some(0), 2));
        assert!(!died(false, None, 3));
    }

    #[test]
    fn a_save_that_failed_is_tried_again_and_a_file_to_leave_alone_is_not() {
        let folder = tempfile::Folder::new();
        let mut d = daemon();
        // A folder that is not there yet, as a file that is held.
        let dir = folder.0.join("later");
        d.peers_file = Some(dir.join("peers.json"));
        d.queue.file = Some(dir.join("tasks.json"));
        d.peers.push(Peer {
            window: 9,
            spawn: kept(Some("s"), 9, 0).spawn,
        });
        d.save_peers();
        d.queue.save(&d.saved_access);
        std::fs::create_dir(&dir).unwrap();
        d.save_again();
        assert!(dir.join("peers.json").is_file());
        assert!(dir.join("tasks.json").is_file());
        std::fs::remove_file(dir.join("peers.json")).unwrap();
        d.save_again();
        assert!(!dir.join("peers.json").exists(), "written, so left alone");
        // One that did not read is not written over by a later try either.
        d.peers_unsaved.set(true);
        d.peers_file = None;
        d.save_again();
        assert!(!dir.join("peers.json").exists());
    }

    #[test]
    fn a_terminal_opened_without_a_fleet_named_is_opened_as_the_same_one_again() {
        let config = r#"{"fleets":[{"name":"crew","count":2,"hotkey":null}]}"#;
        let fresh = |cell| Spawn {
            directory: std::env::temp_dir(),
            resume: Some("s".into()),
            cell,
            ..Spawn::default()
        };
        // In a cell, it is one of the fleet's, whose key opens it again.
        let (mut d, _) = with_snaps(config);
        d.spawn(&fresh(Some(peer::Cell::Free)), false);
        let crew = &d.peers[0].spawn;
        assert_eq!((crew.fleet.as_deref(), &crew.took), (Some("crew"), &None));
        // Beside it, it is not, and gets none of its tasks.
        let (mut d, _) = with_snaps(config);
        let area = Some(daifuku_core::config::Area::Left);
        d.spawn(
            &Spawn {
                area,
                ..fresh(None)
            },
            false,
        );
        let loose = d.peers[0].spawn.clone();
        assert_eq!((&loose.fleet, loose.took.as_deref()), (&None, Some("crew")));
        assert_eq!(d.fleet_of(d.peers[0].window), None);
        // With another fleet first by then, it still opens as `crew`, and
        // once that is gone as the first one.
        for (fleets, takes) in [
            (
                r#"{"name":"lead","hotkey":null},{"name":"crew","hotkey":null}"#,
                "crew",
            ),
            (r#"{"name":"lead"}"#, "lead"),
        ] {
            let (mut d, _) = with_snaps(&format!(r#"{{"fleets":[{fleets}]}}"#));
            d.spawn(&loose, true);
            assert_eq!(d.peers[0].spawn.took.as_deref(), Some(takes));
        }
    }

    #[test]
    fn what_a_fleet_kept_stays_when_it_closes_on_the_built_in_config() {
        let mut d = daemon();
        assert!(
            d.on_defaults(),
            "as after a start with a mistake in the file"
        );
        let spawn = Spawn {
            fleet: Some("crew".into()),
            adopted: true,
            ..kept(Some("s"), 9, 0).spawn
        };
        let window = 0x7fff_fff1;
        d.peers.push(Peer { window, spawn });
        assert!(d.stop_plan(window).0.kept);
        d.keep_closed_peers(&[window]);
        assert_eq!(sessions(&d.closed), ["s"]);
    }

    #[test]
    fn a_dry_run_lists_the_dormant_peers_and_forget_drops_them() {
        let mut d = daemon();
        d.dormant = vec![Spawn {
            directory: r"C:\src".into(),
            resume: Some("abc".into()),
            label: Some("site".into()),
            ..Spawn::default()
        }];
        let Response::Restored { peers } = d.restore_peers(true, false) else {
            panic!("not a restore answer");
        };
        assert_eq!(peers.len(), 1);
        assert_eq!(
            (peers[0].session_id.as_str(), peers[0].window),
            ("abc", None)
        );
        assert_eq!(d.dormant.len(), 1, "a dry run keeps them");
        let Response::Restored { peers } = d.restore_peers(false, true) else {
            panic!("not a restore answer");
        };
        assert_eq!(peers.len(), 1);
        assert!(d.dormant.is_empty(), "forgotten");
    }

    #[test]
    fn a_fleet_opens_the_ones_it_names_first_and_ends_in_front() {
        let config = Config::from_json(
            r#"{"fleets":[
                {"name":"lead","count":1,"with":["crew","Notes"]},
                {"name":"crew","count":3,"with":["lead"],"hotkey":null},
                {"name":"notes","count":1,"hotkey":null}
            ]}"#,
        )
        .unwrap();
        let names = |name| {
            opening_order(&config, config.fleet(name).unwrap().clone())
                .into_iter()
                .map(|f| f.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("lead"), ["crew", "notes", "lead"]);
        // Each names the other: one level only, so neither opens twice.
        assert_eq!(names("crew"), ["lead", "crew"]);
        assert_eq!(names("notes"), ["notes"]);
    }

    #[test]
    fn the_demo_command_keeps_any_path_whole() {
        assert_eq!(
            demo_command(std::path::Path::new(
                r"C:\Program Files\Daifuku\daifuku.exe"
            )),
            r"& 'C:\Program Files\Daifuku\daifuku.exe' demo-agent {n}"
        );
        assert_eq!(
            single_quoted(r"C:\Users\O'Neill\bin"),
            r"'C:\Users\O''Neill\bin'"
        );
        assert_eq!(
            single_quoted("O\u{2019}Neill \u{2018}x\u{201A}\u{201B}"),
            "'O\u{2019}\u{2019}Neill \u{2018}\u{2018}x\u{201A}\u{201A}\u{201B}\u{201B}'"
        );
    }

    #[test]
    fn a_key_with_nothing_to_act_on_is_idle() {
        let mut d = daemon();
        assert!(d.idle(&Action::Next), "no agent waits");
        assert!(d.idle(&Action::Snap), "no fleet is open");
        assert!(d.idle(&Action::Close), "no fleet is open");
        assert!(!d.idle(&Action::Open("agents".into())));
        let mut record = OpenFleet::new("agents");
        record.slots = vec![Some(1)];
        d.fleets.push(record);
        assert!(!d.idle(&Action::Snap));
        assert!(!d.idle(&Action::Close));
    }

    #[test]
    fn the_pulse_rests_while_nobody_is_at_the_desktop() {
        let mut d = daemon();
        d.animations = true;
        d.high_contrast = false;
        d.away = true;
        d.update_pulse(true);
        assert_eq!(d.pulse_timer, None);
        d.away = false;
        d.update_pulse(true);
        assert!(d.pulse_timer.is_some(), "it runs again on return");
        d.update_pulse(false);
        assert_eq!(d.pulse_timer, None);
    }

    #[test]
    fn close_counts_only_the_terminals_that_went() {
        assert_eq!(
            closed_message(Some("e2e"), 4, 0),
            "closed 4 terminals of e2e"
        );
        assert_eq!(
            closed_message(Some("agents"), 5, 1),
            "closed 5 of 6 terminals of agents; Windows Terminal kept 1 terminal open, perhaps to ask about closing tabs"
        );
        assert_eq!(closed_message(None, 10, 0), "closed 10 terminals");
        assert_eq!(
            closed_message(None, 9, 1),
            "closed 9 of 10 terminals; Windows Terminal kept 1 terminal open, perhaps to ask about closing tabs"
        );
    }

    #[test]
    fn the_breath_never_goes_dark() {
        for i in 0..1000 {
            let k = breath(f64::from(i) * 0.013);
            assert!((0.70..=1.0).contains(&k), "{k}");
        }
        assert!(
            (breath(0.0) - 1.0).abs() < 1e-9,
            "starts at full brightness"
        );
        assert!(
            (breath(PULSE_PERIOD / 2.0) - 0.70).abs() < 1e-9,
            "bottoms out at 70 %"
        );
    }

    #[test]
    fn high_contrast_keeps_a_width_per_state() {
        let border = Border {
            state_widths: false,
            ..Border::default()
        };
        let states = [
            AgentState::Done,
            AgentState::Working,
            AgentState::Failed,
            AgentState::Waiting,
        ];
        let widths = |high_contrast| -> std::collections::BTreeSet<i32> {
            states
                .iter()
                .map(|&s| width_for(&border, s, high_contrast))
                .collect()
        };
        assert_eq!(widths(false).len(), 1, "one width with state widths off");
        assert_eq!(widths(true).len(), 4, "a width per state in high contrast");
    }

    #[test]
    fn dimming_keeps_the_hue() {
        let c = dim(daifuku_core::config::Colour::new(200, 100, 0), 0.5);
        assert_eq!((c.r, c.g, c.b), (100, 50, 0));
    }

    /// `next` from window `front`, having last brought up `last` at time `t`,
    /// while each window in the queue has shown its state since `t`.
    fn next_from(queue: &[u64], front: u64, last: Option<(u64, u32)>) -> Option<u64> {
        next_target(queue, front, last, |_| Some(1))
    }

    #[test]
    fn next_with_nobody_waiting_brings_up_nothing() {
        assert_eq!(next_from(&[], 2, Some((2, 1))), None);
    }

    #[test]
    fn next_starts_at_the_front_of_the_queue() {
        assert_eq!(next_from(&[1, 2, 3], 2, None), Some(1));
    }

    #[test]
    fn next_again_from_the_terminal_it_brought_up_moves_on() {
        assert_eq!(next_from(&[1, 2, 3], 2, Some((2, 1))), Some(3));
    }

    #[test]
    fn next_again_from_the_last_in_the_queue_wraps_to_the_first() {
        assert_eq!(next_from(&[1, 2, 3], 3, Some((3, 1))), Some(1));
    }

    #[test]
    fn next_from_another_terminal_starts_over() {
        assert_eq!(next_from(&[1, 2, 3], 2, Some((1, 1))), Some(1));
    }

    #[test]
    fn next_starts_over_once_the_agent_it_brought_up_has_moved_on() {
        let later = |w: u64| Some(if w == 2 { 2 } else { 1 });
        assert_eq!(next_target(&[1, 2, 3], 2, Some((2, 1)), later), Some(1));
    }

    #[test]
    fn next_starts_over_when_the_last_terminal_is_out_of_the_queue() {
        assert_eq!(next_from(&[1, 2, 3], 4, Some((4, 1))), Some(1));
    }

    #[test]
    fn next_with_one_waiting_stays_on_it() {
        assert_eq!(next_from(&[2], 2, Some((2, 1))), Some(2));
    }

    #[test]
    fn a_state_keeps_its_time_until_it_changes_and_gone_windows_drop_out() {
        use std::collections::{BTreeMap, HashMap};
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let mut shown = HashMap::new();
        note_shown(
            &mut shown,
            BTreeMap::from([(1, AgentState::Waiting), (2, AgentState::Working)]),
            t0,
        );
        note_shown(
            &mut shown,
            BTreeMap::from([(1, AgentState::Waiting), (3, AgentState::Failed)]),
            t1,
        );
        assert_eq!(shown.get(&1), Some(&(AgentState::Waiting, t0)), "unchanged");
        assert_eq!(shown.get(&2), None, "gone");
        assert_eq!(shown.get(&3), Some(&(AgentState::Failed, t1)), "new");
        note_shown(&mut shown, BTreeMap::from([(1, AgentState::Done)]), t1);
        assert_eq!(shown.get(&1), Some(&(AgentState::Done, t1)), "changed");
        assert_eq!(shown.len(), 1);
    }

    /// Every whole number in `value`, with the key it is under, but for the
    /// `resets_at` of a usage window: that is the account's, not ours.
    fn numbers(value: &serde_json::Value, key: &str, out: &mut Vec<(String, u64)>) {
        match value {
            serde_json::Value::Number(n) if key != "resets_at" => {
                out.extend(n.as_u64().map(|n| (key.to_owned(), n)));
            }
            serde_json::Value::String(s) => {
                out.extend(s.parse().ok().map(|n| (key.to_owned(), n)));
                // Longer than a process mark, which is no moment.
                let hex = u64::from_str_radix(s, 16).ok().filter(|_| s.len() > 8);
                out.extend(hex.map(|n| (key.to_owned(), n)));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|v| numbers(v, key, out)),
            serde_json::Value::Object(o) => o.iter().for_each(|(k, v)| numbers(v, k, out)),
            _ => {}
        }
    }

    /// Now, as [`process::started`] says when a process started: 100 ns ticks
    /// since 1601.
    fn file_time_now() -> u64 {
        const FROM_1601: u64 = 11_644_473_600;
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| {
                (d.as_secs() + FROM_1601) * 10_000_000 + u64::from(d.subsec_nanos() / 100)
            })
    }

    #[test]
    fn nothing_the_daemon_keeps_on_disk_holds_a_clock_time() {
        use daifuku_core::state::HookEvent;
        use daifuku_core::usage::{Limits, Window};
        const WEEK: u64 = 7 * 24 * 3600;
        let dir = std::env::temp_dir().join(format!("daifukud-noclock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = daemon();
        d.state_file = Some(dir.join("state.json"));
        d.peers_file = Some(dir.join("peers.json"));
        d.usage.file = Some(dir.join("usage.json"));
        d.queue.file = Some(dir.join("tasks.json"));

        d.agents.apply(
            7,
            &HookEvent {
                session_id: "s".into(),
                hook_event_name: "PermissionRequest".into(),
                daifuku_at: Some(clock::ticks()),
                ..HookEvent::default()
            },
        );
        d.watch_agent(process::current(), "s");
        d.note_states();
        d.save(true);
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn {
                directory: r"C:\src".into(),
                resume: Some("s".into()),
                ..Spawn::default()
            },
        });
        d.save_peers();
        d.usage_report(&UsageReport {
            usage: Limits {
                five_hour: Some(Window {
                    used: 40,
                    resets_at: wall_seconds() + 3600,
                }),
                seven_day: None,
            },
            folder: r"C:\Users\me\.claude".into(),
            window: None,
        });
        d.queue.claim(queue::Claim {
            backlog: dir.join("BACKLOG.md"),
            id: "T1".into(),
            window: 7,
            session: "s".into(),
            since: now_stamp(),
            fleet: None,
            was: None,
            over: false,
        });
        d.queue.save(&d.saved_access);

        // Either way Windows counts a clock time: in seconds since 1970, or in
        // 100 ns ticks since 1601, as the start of a process.
        let now = wall_seconds();
        let ticks = file_time_now();
        let mut clock_times = Vec::new();
        for name in ["state.json", "peers.json", "usage.json", "tasks.json"] {
            let text = std::fs::read_to_string(dir.join(name)).unwrap();
            let mut found = Vec::new();
            numbers(&serde_json::from_str(&text).unwrap(), "", &mut found);
            clock_times.extend(
                found
                    .into_iter()
                    .filter(|(_, n)| {
                        n.abs_diff(now) < WEEK || n.abs_diff(ticks) < WEEK * 10_000_000
                    })
                    .map(|(key, n)| format!("{name}: {key} {n}")),
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(clock_times, Vec::<String>::new());
    }

    #[test]
    fn the_files_the_daemon_keeps_hold_only_the_day_in_their_times() {
        use daifuku_core::state::HookEvent;
        use daifuku_core::usage::{Limits, Window};
        use daifuku_win::day::{Times, start_of_today, times};
        let dir = std::env::temp_dir().join(format!("daifukud-day-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let point = |d: &mut Daemon| {
            d.state_file = Some(dir.join("state.json"));
            d.peers_file = Some(dir.join("peers.json"));
            d.usage.file = Some(dir.join("usage.json"));
            d.queue.file = Some(dir.join("tasks.json"));
        };
        let mut d = daemon();
        point(&mut d);
        d.agents.apply(
            7,
            &HookEvent {
                session_id: "s".into(),
                hook_event_name: "PermissionRequest".into(),
                daifuku_at: Some(clock::ticks()),
                ..HookEvent::default()
            },
        );
        d.watch_agent(process::current(), "s");
        d.note_states();
        d.save(true);
        d.peers.push(Peer {
            window: 7,
            spawn: Spawn {
                directory: r"C:\src".into(),
                resume: Some("s".into()),
                ..Spawn::default()
            },
        });
        d.save_peers();
        d.usage_report(&UsageReport {
            usage: Limits {
                five_hour: Some(Window {
                    used: 40,
                    resets_at: wall_seconds() + 3600,
                }),
                seven_day: None,
            },
            folder: r"C:\Users\me\.claude".into(),
            window: None,
        });
        d.queue.claim(queue::Claim {
            backlog: dir.join("BACKLOG.md"),
            id: "T1".into(),
            window: 7,
            session: "s".into(),
            since: now_stamp(),
            fleet: None,
            was: None,
            over: false,
        });
        d.queue.save(&d.saved_access);
        // A daemon that starts again reads every file back.
        let mut again = daemon();
        point(&mut again);
        again.restore();
        again.load_peers();
        again.usage.load(wall_seconds());
        again.queue.load(|_| false);

        let day = start_of_today().unwrap();
        let only_day = Times {
            created: day,
            accessed: day,
            written: day,
            changed: day,
        };
        let mut finer = Vec::new();
        for name in ["state.json", "peers.json", "usage.json", "tasks.json", ""] {
            let path = if name.is_empty() {
                dir.clone()
            } else {
                dir.join(name)
            };
            let kept = times(&path).unwrap();
            if kept != only_day {
                finer.push(format!("{}: {kept:?}", path.display()));
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(finer, Vec::<String>::new(), "the day starts at {day}");
    }

    #[test]
    fn a_restarted_daemon_takes_back_its_agents_and_lets_go_of_dead_windows() {
        use daifuku_core::state::HookEvent;
        let dir = std::env::temp_dir().join(format!("daifukud-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("state.json");
        let waiting = |session: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: "PermissionRequest".into(),
            daifuku_at: Some(clock::ticks()),
            ..HookEvent::default()
        };

        let mut before = daemon();
        before.state_file = Some(file.clone());
        before.agents.apply(7, &waiting("kept"));
        before.agents.apply(8, &waiting("closed"));
        before.note_states();
        let mut record = OpenFleet::new("agents");
        record.slots = vec![Some(7), None];
        before.fleets.push(record);
        before.save(true);
        // Nothing changed: no new write within the minute.
        std::fs::remove_file(&file).unwrap();
        before.save(false);
        let rewritten = file.exists();
        before.save(true);

        let text = std::fs::read_to_string(&file).unwrap();
        let saved: Saved = serde_json::from_str(&text).unwrap();
        let usable = saved.usable(clock::boot_id(), process::session(), clock::ticks());
        let mut after = daemon();
        after.take_back(saved.clone(), clock::ticks(), |w| w == 7);

        let mut stale = daemon();
        stale.state_file = Some(file.clone());
        let old = Saved {
            boot_id: clock::boot_id() + 1,
            ..saved
        };
        std::fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
        stale.restore();
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(!rewritten, "an unchanged state was written again");
        assert!(usable, "a save just made is from this start and fresh");
        assert_eq!(after.agents.window_state(7), Some(AgentState::Waiting));
        assert_eq!(after.agents.window_state(8), None, "its window is gone");
        assert_eq!(after.agents.needs_you(), vec![7]);
        assert!(window_since(&after.agents, &after.shown_since, 7).is_some());
        assert!(
            after.fleets.is_empty(),
            "a fleet whose windows are not terminals is not open"
        );
        assert!(stale.agents.is_empty(), "a save from another start");
    }

    #[test]
    fn labels_come_back_after_a_restart() {
        use daifuku_core::state::HookEvent;
        let mut before = daemon();
        before.agents.apply(
            7,
            &HookEvent {
                session_id: "s".into(),
                hook_event_name: "PreToolUse".into(),
                daifuku_at: Some(clock::ticks()),
                ..HookEvent::default()
            },
        );
        before.set_session_label("s", Some("tester".into()));
        before.labels.insert(8, "site".into());
        before.labels.insert(9, "closed".into());
        let text = serde_json::to_string(&before.to_saved(clock::ticks())).unwrap();
        let saved: Saved = serde_json::from_str(&text).unwrap();
        let mut after = daemon();
        after.take_back(saved, clock::ticks(), |w| w == 7 || w == 8);
        assert_eq!(after.label_of(7).as_deref(), Some("tester"));
        assert_eq!(after.label_of(8).as_deref(), Some("site"));
        assert_eq!(after.label_of(9), None, "its window is gone");
    }

    #[test]
    fn a_terminal_on_the_profile_s_own_account_still_warns_after_a_restart() {
        use daifuku_core::state::HookEvent;
        use daifuku_core::usage::{Limits, Window};
        let config = r#"{"accounts":{"own":{"claude":"C:\\Users\\me\\.claude","warn":80}}}"#;
        let mut before = daemon();
        before.config = Config::from_json(config).unwrap();
        before.agents.apply(
            7,
            &HookEvent {
                session_id: "s".into(),
                hook_event_name: "Stop".into(),
                daifuku_at: Some(clock::ticks()),
                ..HookEvent::default()
            },
        );
        let report = UsageReport {
            usage: Limits {
                five_hour: Some(Window {
                    used: 90,
                    resets_at: wall_seconds() + 3600,
                }),
                seven_day: None,
            },
            folder: r"C:\Users\me\.claude".into(),
            window: None,
        };
        before.usage.note(&report, Some(7), now_stamp());
        assert!(before.update_warnings());
        assert_eq!(before.warned, vec![7]);
        let text = serde_json::to_string(&before.to_saved(clock::ticks())).unwrap();
        let saved: Saved = serde_json::from_str(&text).unwrap();
        let mut after = daemon();
        after.config = Config::from_json(config).unwrap();
        after.usage.note(&report, None, now_stamp());
        after.take_back(saved, clock::ticks(), |w| w == 7);
        after.update_warnings();
        assert_eq!(
            after.warned,
            vec![7],
            "the warning stays until the window resets"
        );
    }

    #[test]
    fn the_sweep_takes_a_task_off_a_terminal_that_is_gone() {
        let mut d = daemon();
        let claim = |id: &str, window, session: &str| queue::Claim {
            backlog: PathBuf::from(r"C:\work\BACKLOG.md"),
            id: id.to_owned(),
            window,
            session: session.to_owned(),
            since: Stamp::default(),
            fleet: None,
            was: None,
            over: false,
        };
        d.queue.claim(claim("A1", 7, "s1"));
        d.queue.claim(claim("A2", 8, "s2"));
        assert!(!d.forget_dead(|w| w == 7), "no agent's window went");
        assert!(d.queue.held(7, "other", |_| false).is_some());
        assert!(d.queue.held(8, "other", |_| false).is_none());
        assert!(d.queue.held(9, "s2", |_| false).is_some());
    }

    #[test]
    fn a_window_with_two_tabs_waits_since_the_tab_still_waiting() {
        use daifuku_core::state::HookEvent;
        use std::time::{Duration, Instant};
        let ev = |session: &str, name: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        };
        let note = |agents: &Agents<u64>, shown: &mut Shown, t| {
            let states = agents
                .sessions()
                .map(|(id, w, s)| ((id.to_owned(), w), s))
                .collect();
            note_shown(shown, states, t);
        };
        let t0 = Instant::now();
        let (t1, t2) = (t0 + Duration::from_secs(10), t0 + Duration::from_secs(20));
        let mut agents = Agents::new();
        let mut shown = Shown::new();
        agents.apply(1, &ev("a", "PermissionRequest"));
        note(&agents, &mut shown, t0);
        agents.apply(1, &ev("b", "PermissionRequest"));
        note(&agents, &mut shown, t1);
        assert_eq!(
            window_since(&agents, &shown, 1),
            Some(t0),
            "since the first"
        );
        // The first tab is answered; the window still waits, on the second.
        agents.apply(1, &ev("a", "PostToolUse"));
        note(&agents, &mut shown, t2);
        assert_eq!(agents.window_state(1), Some(AgentState::Waiting));
        assert_eq!(
            window_since(&agents, &shown, 1),
            Some(t1),
            "since the second"
        );
        assert_eq!(window_since(&agents, &shown, 2), None);
    }

    #[test]
    fn a_config_another_account_may_change_is_not_used() {
        let folder = tempfile::Folder::new();
        let mut d = daemon();
        d.config_path = folder.0.join("daifuku.json");
        let write = |name: &str| {
            let text = format!(r#"{{"fleets":[{{"name":"{name}","command":"{name}"}}]}}"#);
            std::fs::write(folder.0.join("daifuku.json"), text).unwrap();
        };
        let theirs: fn(&std::path::Path) -> std::io::Result<Vec<u8>> = |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "another account on this PC may change it",
            ))
        };
        // At the start: the defaults, and `status` says why.
        write("theirs");
        d.read_config = theirs;
        d.load_config();
        assert!(d.on_defaults());
        let error = d.status().config;
        assert!(error.contains("another account on this PC"), "{error}");
        // Later: the one it has.
        write("mine");
        d.read_config = |file| std::fs::read(file);
        d.load_config();
        write("theirs");
        d.read_config = theirs;
        d.load_config();
        assert_eq!(d.config.fleets[0].name, "mine");
        assert!(d.status().config.contains("another account on this PC"));
    }

    #[test]
    fn an_unreadable_config_is_read_once_more_per_save() {
        use std::time::{Duration, UNIX_EPOCH};
        let first = Some(UNIX_EPOCH + Duration::from_secs(1));
        let second = Some(UNIX_EPOCH + Duration::from_secs(2));
        // A sweep reads the file again when its stamp is not the one noted.
        let (mut failed, mut noted) = (None, first);
        retry_once(&mut failed, &mut noted);
        assert_eq!((failed, noted), (first, None), "read again after a failure");
        noted = first;
        retry_once(&mut failed, &mut noted);
        assert_eq!(
            (failed, noted),
            (first, first),
            "not again after failing twice on one save"
        );
        noted = second;
        retry_once(&mut failed, &mut noted);
        assert_eq!((failed, noted), (second, None), "a new save gets its retry");
    }

    #[test]
    fn an_agent_done_with_no_task_while_its_backlog_has_one_is_told_idle_once_a_turn() {
        use daifuku_core::state::HookEvent;
        let dir = std::env::temp_dir().join(format!("daifuku-idle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let backlog = dir.join("BACKLOG.md");
        std::fs::write(
            &backlog,
            "### A1. Write the guide | owner: | status: open
",
        )
        .unwrap();
        let mut d = daemon();
        d.config.fleets[0].backlog = Some(backlog);
        let fleet = d.config.fleets[0].name.clone();
        let mut record = OpenFleet::new(&fleet);
        record.slots = vec![Some(1), Some(2)];
        d.fleets.push(record);
        let event = |session: &str, name: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: name.into(),
            ..HookEvent::default()
        };
        d.agents.apply(1, &event("a", "Stop"));
        d.agents.apply(2, &event("b", "UserPromptSubmit"));
        d.watch_idle();
        d.watch_idle();
        let idle = FleetEvent::Idle {
            window: 1,
            label: Some(format!("{fleet} 1")),
            fleet: fleet.clone(),
            task: "A1".into(),
        };
        let Response::Events { events, last, .. } = d.logged_since(0) else {
            panic!("not events");
        };
        assert_eq!(last, 1, "told once, and the working agent not at all");
        assert_eq!(events[0].event, idle);
        // Its next turn ends idle again.
        d.agents.apply(1, &event("a", "UserPromptSubmit"));
        d.watch_idle();
        d.agents.apply(1, &event("a", "Stop"));
        d.watch_idle();
        let Response::Events { events, last, .. } = d.logged_since(1) else {
            panic!("not events");
        };
        assert_eq!((last, events.len()), (2, 1));
        assert_eq!(events[0].seq, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_fleets_on_one_backlog_settle_it_once_a_listing() {
        let dir = std::env::temp_dir().join(format!("daifuku-shared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let backlog = dir.join("BACKLOG.md");
        std::fs::write(
            &backlog,
            "### A1. Write the guide | owner: | status: open\n",
        )
        .unwrap();
        let mut d = daemon();
        d.config.fleets[0].backlog = Some(backlog.clone());
        let mut docs = d.config.fleets[0].clone();
        docs.name = "docs".into();
        d.config.fleets.push(docs);
        d.queue.claim(queue::Claim {
            backlog: backlog.clone(),
            id: "A2".into(),
            window: 1,
            session: "s1".into(),
            since: Stamp::default(),
            fleet: None,
            was: None,
            over: false,
        });
        // Both fleets read the backlog in one listing; A2 is missing from both
        // reads, which is one moment, not two reads in a row.
        let _ = d.queues();
        assert_eq!(
            d.queue.claims_in(&backlog).count(),
            1,
            "kept after one listing"
        );
        let _ = d.queues();
        assert_eq!(
            d.queue.claims_in(&backlog).count(),
            1,
            "two listings in a row are one moment as well"
        );
        d.settle_backlogs();
        d.settle_backlogs();
        assert_eq!(
            d.queue.claims_in(&backlog).count(),
            0,
            "let go by the next sweep"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_fleets_on_one_backlog_settle_it_once_an_idle_sweep() {
        use daifuku_core::state::HookEvent;
        let dir = std::env::temp_dir().join(format!("daifuku-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let backlog = dir.join("BACKLOG.md");
        std::fs::write(
            &backlog,
            "### A1. Write the guide | owner: | status: open\n",
        )
        .unwrap();
        let mut d = daemon();
        d.config.fleets[0].backlog = Some(backlog.clone());
        let crew = d.config.fleets[0].name.clone();
        let mut docs = d.config.fleets[0].clone();
        docs.name = "docs".into();
        d.config.fleets.push(docs);
        for (name, w) in [(crew.as_str(), 1), ("docs", 2)] {
            let mut record = OpenFleet::new(name);
            record.slots = vec![Some(w)];
            d.fleets.push(record);
        }
        d.queue.claim(queue::Claim {
            backlog: backlog.clone(),
            id: "A2".into(),
            window: 9,
            session: "s9".into(),
            since: Stamp::default(),
            fleet: None,
            was: None,
            over: false,
        });
        let stop = |session: &str| HookEvent {
            session_id: session.into(),
            hook_event_name: "Stop".into(),
            ..HookEvent::default()
        };
        d.agents.apply(1, &stop("a"));
        d.agents.apply(2, &stop("b"));
        // A2 missing from both fleets' reads in one sweep is one moment, not two reads in a row.
        d.watch_idle();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            d.queue.claims_in(&backlog).count(),
            1,
            "kept after one sweep"
        );
    }

    #[test]
    fn a_task_out_in_two_fleets_is_not_released_by_its_id_alone() {
        let mut d = daemon();
        let mut docs = d.config.fleets[0].clone();
        docs.name = "docs".into();
        docs.backlog = Some(PathBuf::from(r"C:\docs\BACKLOG.md"));
        d.config.fleets[0].backlog = Some(PathBuf::from(r"C:\work\BACKLOG.md"));
        let crew = d.config.fleets[0].name.clone();
        d.config.fleets.push(docs);
        let claim = |backlog: &str, id: &str, window| queue::Claim {
            backlog: PathBuf::from(backlog),
            id: id.into(),
            window,
            session: format!("s{window}"),
            since: Stamp::default(),
            fleet: None,
            was: None,
            over: false,
        };
        d.queue.claim(claim(r"C:\work\BACKLOG.md", "A1", 1));
        d.queue.claim(claim(r"C:\docs\BACKLOG.md", "A1", 2));
        d.queue.claim(claim(r"C:\docs\BACKLOG.md", "A2", 3));
        let Response::Error { message } = d.release_task("A1") else {
            panic!("released an id out in two fleets");
        };
        assert_eq!(
            message,
            format!("task `A1` is handed out in {crew} and in docs, so none was taken back")
        );
        assert!(
            d.queue.held(1, "-", |_| false).is_some() && d.queue.held(2, "-", |_| false).is_some()
        );
        assert!(matches!(d.release_task("A2"), Response::Ok { .. }));
        assert!(d.queue.held(3, "-", |_| false).is_none());
        assert!(
            d.queue.held(2, "-", |_| false).is_some(),
            "the other A1 stays out"
        );
        assert!(matches!(d.release_task("A9"), Response::Error { .. }));
        // A backlog no fleet names any more goes by its path.
        d.queue.claim(claim(r"C:\gone\BACKLOG.md", "A1", 4));
        let Response::Error { message } = d.release_task("A1") else {
            panic!("released an id out in three backlogs");
        };
        assert_eq!(
            message,
            format!(
                r"task `A1` is handed out in {crew}, in docs and in C:\gone\BACKLOG.md, so none was taken back"
            )
        );
    }

    #[test]
    fn the_event_log_keeps_the_newest() {
        let mut d = daemon();
        for window in 0..u64::try_from(MAX_EVENTS).unwrap() + 3 {
            d.log_event(FleetEvent::Idle {
                window,
                label: None,
                fleet: "crew".into(),
                task: "A1".into(),
            });
        }
        let Response::Events { events, last, .. } = d.logged_since(0) else {
            panic!("not events");
        };
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(events[0].seq, 4);
        assert_eq!(last, events[MAX_EVENTS - 1].seq);
        assert_eq!(events[MAX_EVENTS - 1].seq, events[0].seq + 255);
    }

    /// A desktop of one monitor where every empty cell and every peer gets a
    /// made-up window, and the windows brought to the front, the places
    /// peers open in, the fleets snapped and the open fleets each snap was
    /// planned with are noted. A fleet in `refused` fails to open.
    struct StandIn {
        next: u64,
        focused: std::rc::Rc<std::cell::RefCell<Vec<u64>>>,
        spots: Noted<fleet::Spot>,
        snapped: Noted<String>,
        plans: Noted<Vec<String>>,
        refused: Noted<String>,
        /// The sessions opened, in order.
        opened: Noted<String>,
        /// The sessions, and the fleets, whose terminal does not show in time.
        late: Noted<String>,
        /// The shells Windows Terminal runs, with their marks.
        shells: Noted<(u32, String)>,
        /// The shells in other panes of a terminal.
        panes: Noted<u32>,
        /// The terminals there are before one is started.
        before: Noted<u64>,
        /// Which process runs in which window.
        holds: Noted<(u32, u64)>,
        /// Hidden windows of the test's own in place of made-up ones, which
        /// then take the real marker.
        own: Option<Vec<crate::test_support::OwnWindow>>,
    }

    /// What a stand-in notes, shared with the test.
    type Noted<T> = std::rc::Rc<std::cell::RefCell<Vec<T>>>;

    /// The stand-in desktop's monitor.
    fn stand_in_monitor() -> daifuku_core::monitor::MonitorInfo {
        daifuku_core::monitor::MonitorInfo {
            device: "DISPLAY1".into(),
            bounds: daifuku_core::Rect::new(0, 0, 3840, 2160),
            work: daifuku_core::Rect::new(0, 0, 3840, 2112),
            dpi: 144,
            primary: true,
        }
    }

    impl StandIn {
        fn window(&mut self) -> u64 {
            if let Some(own) = &mut self.own {
                let w = crate::test_support::OwnWindow::new();
                let id = w.0;
                own.push(w);
                return id;
            }
            self.next += 1;
            self.next
        }
    }

    impl fleet::Desk for StandIn {
        fn open(
            &mut self,
            fleet: &daifuku_core::config::Fleet,
            _: &Config,
            _: &[String],
            record: &mut OpenFleet,
            _: bool,
            kept: &[usize],
        ) -> anyhow::Result<String> {
            if listed(&self.refused.borrow(), &fleet.name) {
                anyhow::bail!("could not open {}", fleet.name);
            }
            record
                .slots
                .resize(usize::try_from(fleet.count).unwrap(), None);
            for (i, slot) in record.slots.iter_mut().enumerate() {
                if slot.is_none() && !kept.contains(&i) {
                    *slot = Some(self.window());
                }
            }
            // Its last terminal does not show in time.
            if listed(&self.late.borrow(), &fleet.name) {
                record.slots.last_mut().unwrap().take();
            }
            Ok(format!("opened {}", fleet.name))
        }

        fn spot(
            &mut self,
            base: &daifuku_core::config::Fleet,
            config: &Config,
            open: &[String],
            spawn: &Spawn,
            beside: bool,
            record: &mut OpenFleet,
        ) -> anyhow::Result<Option<fleet::Spot>> {
            fleet::spot_on(
                base,
                config,
                open,
                spawn,
                beside,
                record,
                &[stand_in_monitor()],
                (0, 0),
            )
        }

        fn snap(
            &mut self,
            fleet: &daifuku_core::config::Fleet,
            _: &Config,
            open: &[String],
            _: &mut OpenFleet,
        ) -> anyhow::Result<()> {
            self.snapped.borrow_mut().push(fleet.name.clone());
            self.plans.borrow_mut().push(open.to_vec());
            Ok(())
        }

        fn spawn(
            &mut self,
            _: &daifuku_core::config::Fleet,
            _: &daifuku_core::config::Config,
            spawn: &Spawn,
            _: bool,
            _: &[u64],
            spot: &fleet::Spot,
        ) -> anyhow::Result<u64> {
            if spawn
                .resume
                .as_deref()
                .is_some_and(|s| listed(&self.late.borrow(), s))
            {
                return Err(fleet::Late.into());
            }
            self.opened.borrow_mut().extend(spawn.resume.clone());
            self.spots.borrow_mut().push(spot.clone());
            Ok(self.window())
        }

        fn focus(&mut self, w: u64) -> bool {
            self.focused.borrow_mut().push(w);
            true
        }

        fn mark(&mut self, w: u64, on: bool) {
            // A made-up id could be a real window's, which must keep its own.
            if self.own.is_some() {
                fleet::Live.mark(w, on);
            }
        }

        fn runs_in(&self, pid: u32, w: u64) -> Option<bool> {
            Some(self.holds.borrow().contains(&(pid, w)))
        }

        fn terminals(&self) -> Vec<u64> {
            self.before.borrow().clone()
        }

        fn shells(&self) -> Vec<(u32, String)> {
            self.shells.borrow().clone()
        }

        fn other_shells(&self, _: u64, _: &[(u32, u64)]) -> Vec<(process::Proc, u64)> {
            let shell = |&pid: &u32| {
                let (parent, name) = (1, "pwsh.exe".to_owned());
                Some((process::Proc { pid, parent, name }, process::started(pid)?))
            };
            self.panes.borrow().iter().filter_map(shell).collect()
        }
    }

    /// A daemon on `config` whose desktop is a stand-in, and the windows it
    /// brings to the front.
    fn on_stand_in(config: &str) -> (Daemon, std::rc::Rc<std::cell::RefCell<Vec<u64>>>) {
        let (d, focused, _) = with_spots(config);
        (d, focused)
    }

    /// [`on_stand_in`], with the places peers open in.
    fn with_spots(config: &str) -> (Daemon, Noted<u64>, Noted<fleet::Spot>) {
        let (d, notes) = with_snaps(config);
        (d, notes.focused, notes.spots)
    }

    /// What a stand-in notes, shared with the test, and the fleets it is to
    /// fail to open.
    struct Notes {
        focused: Noted<u64>,
        spots: Noted<fleet::Spot>,
        snapped: Noted<String>,
        plans: Noted<Vec<String>>,
        refused: Noted<String>,
        opened: Noted<String>,
        late: Noted<String>,
        shells: Noted<(u32, String)>,
        before: Noted<u64>,
        panes: Noted<u32>,
        holds: Noted<(u32, u64)>,
    }

    /// [`on_stand_in`], with all a stand-in notes.
    fn with_snaps(config: &str) -> (Daemon, Notes) {
        let mut d = daemon();
        d.config = Config::from_json(config).unwrap();
        let notes = Notes {
            focused: std::rc::Rc::default(),
            spots: std::rc::Rc::default(),
            snapped: std::rc::Rc::default(),
            plans: std::rc::Rc::default(),
            refused: std::rc::Rc::default(),
            opened: std::rc::Rc::default(),
            late: std::rc::Rc::default(),
            shells: std::rc::Rc::default(),
            before: std::rc::Rc::default(),
            panes: std::rc::Rc::default(),
            holds: std::rc::Rc::default(),
        };
        d.desk = Box::new(StandIn {
            next: 0x100,
            focused: std::rc::Rc::clone(&notes.focused),
            spots: std::rc::Rc::clone(&notes.spots),
            snapped: std::rc::Rc::clone(&notes.snapped),
            plans: std::rc::Rc::clone(&notes.plans),
            refused: std::rc::Rc::clone(&notes.refused),
            opened: std::rc::Rc::clone(&notes.opened),
            late: std::rc::Rc::clone(&notes.late),
            shells: std::rc::Rc::clone(&notes.shells),
            before: std::rc::Rc::clone(&notes.before),
            panes: std::rc::Rc::clone(&notes.panes),
            holds: std::rc::Rc::clone(&notes.holds),
            own: None,
        });
        (d, notes)
    }

    /// A daemon on `config` whose fleets and peers open in hidden windows
    /// of the test's own.
    fn on_own_windows(config: &str) -> Daemon {
        let mut d = daemon();
        d.config = Config::from_json(config).unwrap();
        d.desk = Box::new(StandIn {
            next: 0,
            focused: std::rc::Rc::default(),
            spots: std::rc::Rc::default(),
            snapped: std::rc::Rc::default(),
            plans: std::rc::Rc::default(),
            refused: std::rc::Rc::default(),
            opened: std::rc::Rc::default(),
            late: std::rc::Rc::default(),
            shells: std::rc::Rc::default(),
            before: std::rc::Rc::default(),
            panes: std::rc::Rc::default(),
            holds: std::rc::Rc::default(),
            own: Some(Vec::new()),
        });
        d
    }

    /// A daemon whose fleet `crew` of three resumes and has a session waiting
    /// for each cell, `a`, `b` and `c`, in a folder that is there but for the
    /// ones in `gone`, which are not.
    fn waiting_crew(gone: &[&str]) -> (Daemon, Notes, tempfile::Folder) {
        let (mut d, notes) =
            with_snaps(r#"{"fleets":[{"name":"crew","count":3,"resume":true,"hotkey":null}]}"#);
        let folder = tempfile::Folder::new();
        for (n, session) in (1..).zip(["a", "b", "c"]) {
            let directory = if gone.contains(&session) {
                folder.0.join(session)
            } else {
                folder.0.clone()
            };
            d.dormant.push(Spawn {
                directory,
                resume: Some(session.into()),
                fleet: Some("crew".into()),
                cell: Some(peer::Cell::At(n)),
                adopted: true,
                ..Spawn::default()
            });
        }
        d.dormant_boot_id = 1;
        d.peers_file = Some(folder.0.join("peers.json"));
        (d, notes, folder)
    }

    /// A folder of a test's own.
    mod tempfile {
        pub struct Folder(pub std::path::PathBuf);

        impl Folder {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let name = format!("daifukud-crew-{}-{n}", std::process::id());
                let dir = std::env::temp_dir().join(name);
                std::fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
        }

        impl Drop for Folder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn text(said: &Response) -> &str {
        match said {
            Response::Ok { message } => message.as_deref().unwrap_or_default(),
            Response::Error { message } => message,
            other => panic!("neither done nor an error: {other:?}"),
        }
    }

    /// The cells of the first fleet that hold a terminal.
    fn crew_cells(d: &Daemon) -> Vec<bool> {
        d.fleets[0].slots.iter().map(Option::is_some).collect()
    }

    /// The sessions that wait to be restored, as the peers file has them.
    fn waiting_in_file(d: &Daemon) -> Vec<String> {
        let text = std::fs::read_to_string(d.peers_file.as_ref().unwrap()).unwrap();
        peer::read_kept(&text)
            .unwrap()
            .peers
            .into_iter()
            .filter(|k| k.window == 0)
            .filter_map(|k| k.spawn.resume)
            .collect()
    }

    #[test]
    fn a_session_whose_folder_is_missing_goes_on_waiting_and_its_cell_stays_empty() {
        let (mut d, notes, folder) = waiting_crew(&["b"]);
        let said = d.open(Some("crew"), true);
        let text = text(&said);
        assert!(matches!(said, Response::Error { .. }), "{said:?}");
        assert!(
            text.contains("cell 2 stays empty: there is no folder"),
            "{text}"
        );
        assert!(
            text.contains(&folder.0.join("b").display().to_string()),
            "{text}"
        );
        assert!(text.contains("the one waiting session"), "{text}");
        assert_eq!(sessions(&d.dormant), ["b"]);
        assert_eq!(waiting_in_file(&d), ["b"]);
        assert_eq!(*notes.opened.borrow(), ["a", "c"]);
        assert_eq!(crew_cells(&d), [true, false, true]);

        // The folder is back, and the same key opens the session in its cell.
        std::fs::create_dir(folder.0.join("b")).unwrap();
        let said = d.open(Some("crew"), true);
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
        assert_eq!(*notes.opened.borrow(), ["a", "c", "b"]);
        assert_eq!(crew_cells(&d), [true; 3]);
        assert!(d.dormant.is_empty());
    }

    #[test]
    fn opening_or_closing_only_some_of_the_terminals_is_an_error_that_counts_them() {
        let (mut d, _, _folder) = waiting_crew(&["b"]);
        assert!(matches!(d.open(None, false), Response::Error { .. }));
        assert!(matches!(
            closed_answer(Some("crew"), 3, 0),
            Response::Ok { .. }
        ));
        let Response::Error { message } = closed_answer(Some("crew"), 1, 2) else {
            panic!("two are still open");
        };
        assert!(message.starts_with("closed 1 of 3 terminals"), "{message}");
    }

    #[test]
    fn a_crew_whose_folders_are_all_missing_opens_nothing_and_says_so() {
        let (mut d, _, _folder) = waiting_crew(&["a", "b", "c"]);
        let said = d.open(Some("crew"), true);
        assert!(matches!(said, Response::Error { .. }), "{said:?}");
        assert!(text(&said).contains("all 3 waiting sessions"), "{said:?}");
        assert!(d.fleets.is_empty());
        assert_eq!(waiting_in_file(&d), ["a", "b", "c"]);
    }

    #[test]
    fn a_window_that_is_late_shifts_no_cell_and_its_session_is_not_opened_twice() {
        let (mut d, notes, _folder) = waiting_crew(&[]);
        notes.late.borrow_mut().push("a".into());
        let said = d.open(Some("crew"), true);
        assert!(text(&said).contains("cell 1 stays empty"), "{said:?}");
        assert!(notes.opened.borrow().is_empty(), "nothing after a late one");
        assert!(d.fleets.is_empty(), "nor a fresh terminal");
        assert_eq!(sessions(&d.dormant), ["a", "b", "c"]);

        // The key again, before its agent reports: nothing opens.
        notes.late.borrow_mut().clear();
        let said = d.open(Some("crew"), true);
        assert!(
            text(&said).contains("session a is still opening"),
            "{said:?}"
        );
        assert!(notes.opened.borrow().is_empty());
        let Response::Restored { peers } = d.restore_peers(false, false) else {
            panic!("not a restore answer");
        };
        assert!(peers.iter().all(|p| p.window.is_none()), "{peers:?}");
        assert!(notes.opened.borrow().is_empty());

        // It shows up late after all: a session of another name changes
        // nothing, its own takes it in.
        let own = crate::test_support::OwnWindow::new();
        notes.holds.borrow_mut().push((41, own.0));
        d.note_peer_session(own.0, "other", Some(41));
        assert_eq!(d.openings.len(), 1);
        d.note_peer_session(own.0, "a", Some(40));
        assert_eq!(d.openings.len(), 1, "a process outside the terminal");
        d.note_peer_session(own.0, "a", Some(41));
        assert!(d.openings.is_empty());
        assert_eq!(sessions(&d.dormant), ["b", "c"]);
        assert_eq!(crew_cells(&d), [true, false, false]);
        assert!(listed(&notes.snapped.borrow(), "crew"), "put into its cell");
        assert_eq!(waiting_in_file(&d), ["b", "c"]);
    }

    #[test]
    fn restore_starts_nothing_after_a_terminal_that_is_late() {
        let (mut d, notes, _folder) = waiting_crew(&[]);
        notes.late.borrow_mut().push("b".into());
        let Response::Restored { peers } = d.restore_peers(false, false) else {
            panic!("not a restore answer");
        };
        let opened: Vec<bool> = peers.iter().map(|p| p.window.is_some()).collect();
        assert_eq!(opened, [true, false, false]);
        assert_eq!(*notes.opened.borrow(), ["a"]);
        assert_eq!(sessions(&d.dormant), ["b", "c"]);
    }

    /// Makes the terminal that is late have been started `seconds` ago.
    fn started_ago(d: &mut Daemon, seconds: u64) {
        let ago = seconds * daifuku_core::saved::TICKS_PER_SECOND;
        d.openings[0].started.ticks = opening_ticks() - ago;
    }

    #[test]
    fn a_late_terminal_holds_its_session_back_while_its_own_shell_can_run() {
        let shell = |pid: u32| (pid, format!("shell {pid}"));
        // One that was there, and one of a tab in a window that was.
        let there = [shell(1)];
        let late = |came: &[u32]| {
            let (mut d, notes, folder) = waiting_crew(&[]);
            notes.shells.borrow_mut().extend(there.clone());
            notes.late.borrow_mut().push("a".into());
            d.open(Some("crew"), true);
            notes.late.borrow_mut().clear();
            started_ago(&mut d, 20);
            let came = came.iter().map(|&pid| shell(pid));
            notes.shells.borrow_mut().extend(came);
            d.note_shells(false);
            (d, notes, folder)
        };
        // None came: an agent's usual time to start is waited for.
        let (mut d, notes, _folder) = late(&[]);
        started_ago(&mut d, 58);
        assert!(d.still_opening().is_some());
        started_ago(&mut d, 60);
        assert!(matches!(d.open(Some("crew"), true), Response::Ok { .. }));
        assert_eq!(*notes.opened.borrow(), ["a", "b", "c"]);

        // One came: for as long as it runs.
        let (mut d, notes, _folder) = late(&[2]);
        started_ago(&mut d, 100_000);
        let said = d.still_opening().unwrap();
        assert!(said.contains("close that terminal"), "{said}");
        notes.shells.borrow_mut().truncate(1);
        assert!(d.still_opening().is_none());

        // One that comes long after is someone else's.
        let (mut d, notes, _folder) = late(&[]);
        started_ago(&mut d, 301);
        notes.shells.borrow_mut().push(shell(3));
        d.note_shells(false);
        assert!(d.still_opening().is_none());

        // So is one in a window that was there before, and one an agent
        // reported from.
        let (mut d, notes, _folder) = late(&[2]);
        let mine = crate::test_support::OwnWindow::new();
        d.openings[0].started.before = vec![mine.0];
        started_ago(&mut d, 60);
        assert!(d.still_opening().is_some());
        notes.holds.borrow_mut().push((2, mine.0));
        assert!(d.still_opening().is_none());
    }

    #[test]
    fn the_shells_of_windows_terminal_are_told_from_everything_else() {
        let proc = |pid, parent, name: &str| {
            let name = name.to_owned();
            (pid, process::Proc { pid, parent, name })
        };
        let all = HashMap::from([
            proc(1, 0, "explorer.exe"),
            proc(10, 1, "WindowsTerminal.exe"),
            proc(11, 10, "OpenConsole.exe"),
            proc(12, 10, "pwsh.exe"),
            proc(20, 1, "pwsh.exe"),
        ]);
        assert_eq!(shells_in(&all), [12]);
    }

    #[test]
    fn a_process_that_does_not_open_is_not_taken_for_ended() {
        assert!(same_process("m", Some("m"), false, true));
        assert!(!same_process("m", Some("n"), false, true), "another one");
        assert!(same_process("m", None, false, true), "it does not say");
        assert!(!same_process("m", None, false, false), "there is none");
        assert!(
            !same_process("m", Some("m"), true, true),
            "ended, and listed a moment longer"
        );
        assert!(
            !same_process("m", Some("m"), false, false),
            "ended, and still held"
        );
    }

    #[test]
    fn a_late_terminal_is_not_a_window_that_was_there_before() {
        let (mut d, notes, _folder) = waiting_crew(&[]);
        let (mine, own) = (
            crate::test_support::OwnWindow::new(),
            crate::test_support::OwnWindow::new(),
        );
        notes.late.borrow_mut().push("a".into());
        notes.before.borrow_mut().push(mine.0);
        d.open(Some("crew"), true);
        notes.holds.borrow_mut().extend([(41, mine.0), (42, own.0)]);
        // Someone resumes the session in a terminal of theirs.
        d.note_peer_session(mine.0, "a", Some(41));
        assert!(d.peers.is_empty(), "not a terminal of the fleet");
        assert!(d.fleets.is_empty());
        d.note_peer_session(own.0, "a", Some(42));
        assert_eq!(d.peers.len(), 1);
    }

    #[test]
    fn the_next_daemon_does_not_start_a_late_terminal_twice() {
        let (mut d, notes, _folder) = waiting_crew(&[]);
        notes.late.borrow_mut().push("a".into());
        notes.before.borrow_mut().push(5);
        let shell = |pid: u32| (pid, format!("shell {pid}"));
        notes.shells.borrow_mut().push(shell(1));
        d.open(Some("crew"), true);
        let file = d.peers_file.clone().unwrap();
        let restart = || {
            let (mut next, notes) =
                with_snaps(r#"{"fleets":[{"name":"crew","count":3,"resume":true,"hotkey":null}]}"#);
            next.peers_file = Some(file.clone());
            notes.shells.borrow_mut().extend([shell(1), shell(2)]);
            next.load_peers();
            (next, notes)
        };
        drop(restart());
        // The second one reads what the first wrote back.
        let (mut next, notes) = restart();
        assert_eq!(next.openings.len(), 1);
        assert_eq!(next.openings[0].started.before, [5]);
        assert_eq!(next.openings[0].started.shells, ["shell 1"]);
        let own: Vec<&String> = next.openings[0].own.iter().collect();
        assert_eq!(own, ["shell 2"], "it may have come in between");
        let said = next.open(Some("crew"), true);
        assert!(
            text(&said).contains("session a is still opening"),
            "{said:?}"
        );
        assert!(notes.opened.borrow().is_empty());
    }

    #[test]
    fn nothing_else_starts_right_after_a_terminal_that_is_late() {
        let (mut d, notes, folder) = waiting_crew(&[]);
        d.config = Config::from_json(
            r#"{"fleets":[{"name":"lead","count":1,"with":["crew"],"hotkey":null},
                {"name":"crew","count":3,"resume":true,"hotkey":null}]}"#,
        )
        .unwrap();
        notes.late.borrow_mut().push("a".into());
        let said = d.open(Some("lead"), true);
        assert!(
            text(&said).contains("session a is still opening"),
            "{said:?}"
        );
        assert!(d.fleets.is_empty(), "a fresh one could take its window");
        let fresh = Spawn {
            directory: folder.0.clone(),
            ..Spawn::default()
        };
        let said = d.spawn(&fresh, false);
        assert!(
            text(&said).contains("session a is still opening"),
            "{said:?}"
        );
        // Once an agent's usual time to start passed, only what waits is
        // held back, while a shell runs that can be its own.
        notes.shells.borrow_mut().push((2, "shell 2".into()));
        d.note_shells(false);
        started_ago(&mut d, 60);
        assert!(matches!(d.spawn(&fresh, false), Response::Spawned { .. }));
        let said = d.open(Some("crew"), true);
        assert!(text(&said).contains("session a may run"), "{said:?}");
        // Let go of, it holds nothing back.
        d.dormant.clear();
        assert!(d.still_opening().is_none());
    }

    #[test]
    fn fleet_and_peer_terminals_carry_the_marker_while_held() {
        let mut d = on_own_windows(r#"{"fleets":[{"name":"crew","count":2,"hotkey":null}]}"#);
        let open = Request::Open {
            fleet: Some("crew".into()),
        };
        let said = d.control(&open);
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
        d.update_marks();
        let crew: Vec<u64> = d.fleets[0].windows().collect();
        assert_eq!(crew.len(), 2);
        assert!(crew.iter().all(|&w| window::is_marked(w)), "adopted");

        let mine = crate::test_support::OwnWindow::new();
        d.labels.insert(mine.0, "mine".into());
        d.update_marks();
        assert!(!window::is_marked(mine.0), "never adopted");

        d.config = Config::from_json(
            r#"{"fleets":[{"name":"crew","count":1,"hotkey":null},{"name":"solo","hotkey":null}]}"#,
        )
        .unwrap();
        let said = d.control(&open);
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
        d.update_marks();
        assert!(window::is_marked(crew[0]), "kept");
        assert!(!window::is_marked(crew[1]), "let go past the lowered count");

        let said = d.control(&Request::Spawn(Spawn {
            directory: std::env::current_dir().unwrap(),
            fleet: Some("solo".into()),
            ..Spawn::default()
        }));
        let Response::Spawned { window: peer, .. } = said else {
            panic!("{said:?}");
        };
        d.update_marks();
        assert!(window::is_marked(peer), "a peer");
        // Not a terminal's class, so the daemon lets the peer go.
        d.drop_closed_fleets();
        d.update_marks();
        assert!(!window::is_marked(peer), "a peer let go");

        d.unmark_all();
        assert!(!window::is_marked(crew[0]), "the daemon stopping");
    }

    const LEAD_AND_CREW: &str = r#"{"fleets":[
        {"name":"lead","count":1,"with":["crew"],"hotkey":"ctrl + alt + return"},
        {"name":"crew","count":3,"hotkey":"ctrl + alt + w"}
    ]}"#;

    #[test]
    fn open_from_a_command_leaves_the_front_alone() {
        let (mut d, focused) = on_stand_in(LEAD_AND_CREW);
        let said = d.control(&Request::Open {
            fleet: Some("lead".into()),
        });
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
        assert_eq!(d.fleets.len(), 2);
        // Open again, as a script does to bring a fleet back.
        let said = d.control(&Request::Open { fleet: None });
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
        assert_eq!(*focused.borrow(), Vec::<u64>::new());
    }

    #[test]
    fn spawn_leaves_the_front_alone() {
        let (mut d, focused) = on_stand_in(LEAD_AND_CREW);
        let said = d.control(&Request::Spawn(Spawn {
            directory: std::env::current_dir().unwrap(),
            label: Some("peer".into()),
            ..Spawn::default()
        }));
        assert!(matches!(said, Response::Spawned { .. }), "{said:?}");
        assert_eq!(*focused.borrow(), Vec::<u64>::new());
    }

    #[test]
    fn restore_leaves_the_front_alone() {
        let (mut d, focused) = on_stand_in(LEAD_AND_CREW);
        d.dormant = vec![Spawn {
            directory: std::env::current_dir().unwrap(),
            resume: Some("abc".into()),
            ..Spawn::default()
        }];
        let said = d.control(&Request::Restore {
            dry_run: false,
            forget: false,
        });
        let Response::Restored { peers } = said else {
            panic!("{said:?}");
        };
        assert!(peers[0].window.is_some(), "{peers:?}");
        assert_eq!(*focused.borrow(), Vec::<u64>::new());
    }

    #[test]
    fn a_fleet_s_key_brings_its_first_terminal_to_the_front() {
        let (mut d, focused) = on_stand_in(LEAD_AND_CREW);
        d.hotkey(&Action::Open("lead".into()));
        let lead = d.fleets.iter().find(|f| f.name == "lead").unwrap();
        assert_eq!(focused.borrow().last(), lead.windows().next().as_ref());
    }

    const CREW: &str = r#"{"fleets":[
        {"name":"crew","count":3,"area":"right","shape":{"columns":1,"rows":3}}
    ]}"#;

    /// A spawn into fleet `crew` with nothing else asked for but `area`.
    fn crew_peer(area: Option<daifuku_core::config::Area>) -> Request {
        Request::Spawn(Spawn {
            directory: std::env::current_dir().unwrap(),
            fleet: Some("crew".into()),
            area,
            ..Spawn::default()
        })
    }

    /// Where the crew's cells are on the stand-in monitor, and its half.
    fn crew_places(d: &Daemon) -> (Vec<daifuku_core::Rect>, fleet::Spot) {
        use daifuku_core::config::Area;
        use daifuku_core::grid::Grid;
        let crew = d.config.fleet("crew").unwrap();
        let work = stand_in_monitor().work;
        let cells = Grid::plan(3, Area::Right.within(work), d.config.gaps, crew.shape);
        let half = Grid::plan(1, Area::Right.within(work), d.config.gaps, None)[0];
        let half = fleet::Spot::Area {
            device: stand_in_monitor().device,
            area: Area::Right,
            rect: half,
        };
        (cells, half)
    }

    #[test]
    fn a_spawn_without_a_cell_opens_in_a_free_cell_of_its_open_fleet() {
        let (mut d, _, spots) = with_spots(CREW);
        d.control(&Request::Open {
            fleet: Some("crew".into()),
        });
        d.fleets[0].slots[1] = None;
        let said = d.control(&crew_peer(None));
        let Response::Spawned {
            window,
            fleet,
            cell,
            monitor,
            area,
            ..
        } = said
        else {
            panic!("{said:?}");
        };
        assert_eq!(
            (fleet.as_deref(), cell, monitor, area),
            (Some("crew"), Some(2), None, None)
        );
        assert_eq!(d.fleets[0].slots[1], Some(window), "it joined the crew");
        let (cells, _) = crew_places(&d);
        assert_eq!(
            *spots.borrow(),
            vec![fleet::Spot::Cell {
                slot: 1,
                rect: cells[1]
            }]
        );
    }

    #[test]
    fn a_spawn_without_a_cell_opens_on_its_fleet_s_half_when_the_fleet_is_closed_or_full() {
        let (mut d, _, spots) = with_spots(CREW);
        let (_, half) = crew_places(&d);
        let said = d.control(&crew_peer(None));
        let Response::Spawned {
            cell,
            monitor,
            area,
            ..
        } = said
        else {
            panic!("{said:?}");
        };
        assert_eq!(
            (cell, monitor.as_deref(), area),
            (
                None,
                Some("DISPLAY1"),
                Some(daifuku_core::config::Area::Right)
            )
        );
        assert!(d.fleets.is_empty(), "the closed crew stays closed");
        d.control(&Request::Open {
            fleet: Some("crew".into()),
        });
        let full = d.fleets[0].slots.clone();
        let said = d.control(&crew_peer(None));
        assert!(
            matches!(said, Response::Spawned { cell: None, .. }),
            "{said:?}"
        );
        assert_eq!(d.fleets[0].slots, full, "the full crew stays as it was");
        assert_eq!(*spots.borrow(), vec![half.clone(), half]);
    }

    #[test]
    fn a_restored_peer_without_a_cell_leaves_the_cell_another_one_had() {
        let (mut d, _, _) = with_spots(CREW);
        d.control(&Request::Open {
            fleet: Some("crew".into()),
        });
        d.fleets[0].slots[0] = None;
        let peer = |id: &str, cell| Spawn {
            directory: std::env::current_dir().unwrap(),
            fleet: Some("crew".into()),
            resume: Some(id.into()),
            cell,
            ..Spawn::default()
        };
        d.dormant = vec![
            peer("aaa", None),
            peer("bbb", Some(daifuku_core::peer::Cell::At(1))),
        ];
        let said = d.control(&Request::Restore {
            dry_run: false,
            forget: false,
        });
        let Response::Restored { peers } = said else {
            panic!("{said:?}");
        };
        let ids: Vec<&str> = peers.iter().map(|p| p.session_id.as_str()).collect();
        assert_eq!(ids, ["aaa", "bbb"], "listed in the order they were saved");
        assert_eq!(d.fleets[0].slots[0], peers[1].window, "{peers:?}");
    }

    #[test]
    fn an_area_a_spawn_asks_for_wins_over_its_open_fleet() {
        use daifuku_core::config::Area;
        let (mut d, _, spots) = with_spots(CREW);
        d.control(&Request::Open {
            fleet: Some("crew".into()),
        });
        d.fleets[0].slots[1] = None;
        let kept = d.fleets[0].slots.clone();
        let said = d.control(&crew_peer(Some(Area::Left)));
        assert!(
            matches!(said, Response::Spawned { cell: None, .. }),
            "{said:?}"
        );
        assert_eq!(d.fleets[0].slots, kept, "it stays out of the crew");
        let left = daifuku_core::grid::Grid::plan(
            1,
            Area::Left.within(stand_in_monitor().work),
            d.config.gaps,
            None,
        )[0];
        assert_eq!(
            *spots.borrow(),
            vec![fleet::Spot::Area {
                device: "DISPLAY1".into(),
                area: Area::Left,
                rect: left,
            }]
        );
    }

    const SHARED: &str = r#"{"fleets":[
        {"name":"agents","count":6,"hotkey":null},
        {"name":"work","count":4,"hotkey":null},
        {"name":"lead","count":1,"with":["crew"],"hotkey":null},
        {"name":"crew","count":2,"hotkey":null},
        {"name":"mouse","count":2,"monitor":"cursor","hotkey":null},
        {"name":"side","count":2,"area":"right","hotkey":null}
    ]}"#;

    /// Opens fleet `name` on `d`, which must say it did.
    fn open_named(d: &mut Daemon, name: &str) {
        let said = d.control(&Request::Open {
            fleet: Some(name.into()),
        });
        assert!(matches!(said, Response::Ok { .. }), "{said:?}");
    }

    /// Takes what `snapped` noted so far.
    fn taken(snapped: &Noted<String>) -> Vec<String> {
        std::mem::take(&mut *snapped.borrow_mut())
    }

    /// Closes every terminal of open fleet `name` on `d`.
    fn close_named(d: &mut Daemon, name: &str) {
        let record = d.fleets.iter().find(|f| f.name == name).unwrap();
        let windows: Vec<u64> = record.windows().collect();
        for w in windows {
            d.window_destroyed(w);
        }
    }

    /// Asserts no snap brought a terminal to the front.
    fn assert_unfocused(notes: &Notes) {
        assert_eq!(*notes.focused.borrow(), Vec::<u64>::new());
    }

    /// A closed peer of fleet `fleet` waiting for cell `cell`, on session `id`.
    fn waiting_in_cell(fleet: &str, cell: u32, id: &str) -> Spawn {
        Spawn {
            directory: std::env::current_dir().unwrap(),
            fleet: Some(fleet.into()),
            cell: Some(daifuku_core::peer::Cell::At(cell)),
            resume: Some(id.into()),
            ..Spawn::default()
        }
    }

    #[test]
    fn a_fleet_that_opens_snaps_only_the_open_fleets_on_its_grid() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        assert_eq!(taken(&notes.snapped), Vec::<String>::new());
        open_named(&mut d, "agents");
        assert_eq!(taken(&notes.snapped), ["work"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn a_cursor_fleet_and_one_in_another_area_are_never_snapped() {
        let (mut d, notes) = with_snaps(SHARED);
        for name in ["mouse", "side", "work", "agents"] {
            open_named(&mut d, name);
        }
        close_named(&mut d, "agents");
        assert_eq!(taken(&notes.snapped), ["work", "work"]);
        // Nor do they move `work` when they open or close while it is open.
        for name in ["mouse", "side"] {
            close_named(&mut d, name);
            open_named(&mut d, name);
        }
        assert_eq!(d.open_fleets(), ["work", "mouse", "side"]);
        assert_eq!(taken(&notes.snapped), Vec::<String>::new());
        assert_unfocused(&notes);
    }

    #[test]
    fn opening_a_fleet_that_is_open_snaps_nothing() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        open_named(&mut d, "agents");
        taken(&notes.snapped);
        open_named(&mut d, "agents");
        open_named(&mut d, "work");
        assert_eq!(taken(&notes.snapped), Vec::<String>::new());
        assert_unfocused(&notes);
    }

    #[test]
    fn a_spawn_that_opens_a_closed_fleet_snaps_the_fleets_on_its_grid() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "agents");
        let said = d.control(&Request::Spawn(Spawn {
            directory: std::env::current_dir().unwrap(),
            fleet: Some("work".into()),
            cell: Some(daifuku_core::peer::Cell::At(1)),
            ..Spawn::default()
        }));
        assert!(
            matches!(said, Response::Spawned { cell: Some(1), .. }),
            "{said:?}"
        );
        assert_eq!(taken(&notes.snapped), ["agents"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn a_fleet_that_closes_snaps_the_fleets_on_its_grid() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        open_named(&mut d, "agents");
        taken(&notes.snapped);
        close_named(&mut d, "agents");
        assert_eq!(d.open_fleets(), ["work"]);
        assert_eq!(taken(&notes.snapped), ["work"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn the_snap_after_a_close_plans_without_the_closed_fleet() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        open_named(&mut d, "agents");
        notes.plans.borrow_mut().clear();
        close_named(&mut d, "agents");
        assert_eq!(*notes.plans.borrow(), [["work"]]);
        assert_unfocused(&notes);
    }

    #[test]
    fn fleets_that_open_together_are_snapped_once() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "agents");
        open_named(&mut d, "lead");
        assert_eq!(d.open_fleets(), ["agents", "crew", "lead"]);
        assert_eq!(taken(&notes.snapped), ["agents", "crew"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn a_fleet_whose_record_is_emptied_snaps_the_fleets_on_its_grid() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        open_named(&mut d, "agents");
        taken(&notes.snapped);
        let before = d.open_fleets();
        let mut record = d.fleets.remove(1);
        record.slots.fill(None);
        d.keep_fleet(record, &before);
        assert_eq!(d.open_fleets(), ["work"]);
        assert_eq!(taken(&notes.snapped), ["work"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn nothing_opens_after_a_fleet_whose_terminal_was_late() {
        let (mut d, notes) = with_snaps(
            r#"{"fleets":[
                {"name":"crew","count":2,"hotkey":null},
                {"name":"site","count":2,"hotkey":null},
                {"name":"lead","count":1,"hotkey":null,"with":["crew","site"]}
            ]}"#,
        );
        notes.late.borrow_mut().push("crew".into());
        let said = d.open(Some("lead"), true);
        let Response::Error { message } = said else {
            panic!("{said:?}");
        };
        assert!(
            message.ends_with("a terminal of crew may still show, so site, lead did not open"),
            "{message}"
        );
        assert_eq!(d.open_fleets(), ["crew"]);
        // Open already, `site` and `lead` come back after a late one, starting nothing.
        notes.late.borrow_mut().clear();
        open_named(&mut d, "lead");
        notes.late.borrow_mut().push("crew".into());
        let others = |d: &Daemon| -> Vec<Vec<u64>> {
            d.fleets
                .iter()
                .filter(|f| f.name != "crew")
                .map(|f| f.windows().collect())
                .collect()
        };
        let before = others(&d);
        let said = d.open(Some("lead"), true);
        let Response::Error { message } = said else {
            panic!("{said:?}");
        };
        assert!(!message.contains("did not open"), "{message}");
        assert_eq!(others(&d), before);
        let mut open = d.open_fleets();
        open.sort();
        assert_eq!(open, ["crew", "lead", "site"]);
    }

    #[test]
    fn a_fleet_that_fails_to_open_is_still_snapped() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        // Its old terminals stay where `work` alone put them.
        d.config.fleets[1].with = vec!["agents".into()];
        notes.refused.borrow_mut().push("work".into());
        let said = d.control(&Request::Open {
            fleet: Some("work".into()),
        });
        assert!(matches!(said, Response::Error { .. }), "{said:?}");
        assert_eq!(d.open_fleets(), ["agents", "work"]);
        assert_eq!(taken(&notes.snapped), ["agents", "work"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn a_resume_fleet_with_a_waiting_cell_snaps_the_fleets_on_its_grid_once() {
        let (mut d, notes) = with_snaps(
            r#"{"fleets":[
                {"name":"agents","count":6,"hotkey":null},
                {"name":"work","count":4,"resume":true,"hotkey":null}
            ]}"#,
        );
        open_named(&mut d, "agents");
        d.closed.push(waiting_in_cell("work", 1, "s-1"));
        open_named(&mut d, "work");
        assert!(d.closed.is_empty(), "resumed");
        assert_eq!(d.open_fleets(), ["agents", "work"]);
        assert_eq!(taken(&notes.snapped), ["agents"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn restoring_peers_into_two_closed_fleets_on_one_grid_snaps_once() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        d.closed.push(waiting_in_cell("agents", 1, "s-1"));
        d.closed.push(waiting_in_cell("crew", 1, "s-2"));
        let Response::Restored { peers } = d.restore_peers(false, false) else {
            panic!("not restored");
        };
        assert!(peers.iter().all(|p| p.error.is_none()), "{peers:?}");
        assert_eq!(d.open_fleets(), ["work", "agents", "crew"]);
        assert_eq!(taken(&notes.snapped), ["work", "agents", "crew"]);
        assert_unfocused(&notes);
    }

    #[test]
    fn fleets_that_close_as_the_session_ends_snap_nothing() {
        let (mut d, notes) = with_snaps(SHARED);
        open_named(&mut d, "work");
        open_named(&mut d, "agents");
        taken(&notes.snapped);
        d.fleets[1].slots.fill(None);
        d.drop_closed(true);
        assert_eq!(d.open_fleets(), ["work"]);
        assert_eq!(taken(&notes.snapped), Vec::<String>::new());
    }
}
