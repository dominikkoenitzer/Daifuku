//! The config file, `C:\ProgramData\Daifuku\daifuku.json`.
//!
//! Every key is optional. An empty file, or no file, is a working setup: one
//! fleet of six terminals running `claude` with the user's own rights, on the
//! monitor turned on its side, or on the primary one when none is.
//!
//! ```json
//! {
//!   "$schema": "https://portfolio-izanagi.vercel.app/get/daifuku/schema.json",
//!   "fleets": [
//!     { "name": "agents", "count": 6, "monitor": "portrait", "hotkey": "ctrl + alt + return" },
//!     { "name": "site", "count": 4, "directory": "C:\\src\\site", "hotkey": "ctrl + alt + w" }
//!   ]
//! }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::geometry::Rect;
use crate::grid::{Gaps, Shape};
use crate::hotkey::Hotkey;
use crate::state::AgentState;

/// Daifuku's own address. Every link Daifuku writes or prints starts here.
pub const SITE: &str = "https://portfolio-izanagi.vercel.app/get/daifuku";

/// The most terminals one fleet may open. Past this a cell is too small to
/// read, on any monitor sold today.
pub const MAX_FLEET: u32 = 16;

/// How long Windows Terminal gets to show a window. A cold start of the first
/// window on a busy machine is the slow case; later ones take a few hundred
/// milliseconds.
pub const SHOW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

/// How long the daemon may take over one command: the config's largest
/// opening, a fleet with the fleets its `with` names, each terminal taking its
/// whole [`SHOW_TIMEOUT`], and never less than one fleet of [`MAX_FLEET`].
#[must_use]
pub fn run_limit(config: &Config) -> std::time::Duration {
    allow_for(largest_opening(config))
}

/// How long doctor waits for a busy daemon before it calls it stuck:
/// [`run_limit`], and the fleets keys pressed meanwhile open after it.
#[must_use]
pub fn busy_limit(config: &Config) -> std::time::Duration {
    let every = config
        .fleets
        .iter()
        .fold(0, |all: u32, f| all.saturating_add(f.count));
    allow_for(every.max(largest_opening(config)))
}

/// The most terminals one opening starts: a fleet and the fleets its `with`
/// names, whose own `with` is not followed.
fn largest_opening(config: &Config) -> u32 {
    config
        .fleets
        .iter()
        .map(|fleet| {
            fleet
                .with
                .iter()
                .filter_map(|name| config.fleet(name))
                .fold(fleet.count, |all, f| all.saturating_add(f.count))
        })
        .max()
        .unwrap_or(0)
}

/// Time for `terminals`, each taking its whole [`SHOW_TIMEOUT`], never fewer
/// than [`MAX_FLEET`], and half a minute more.
fn allow_for(terminals: u32) -> std::time::Duration {
    SHOW_TIMEOUT
        .saturating_mul(terminals.max(MAX_FLEET))
        .saturating_add(std::time::Duration::from_secs(30))
}

/// Opens each of `fleets` in order with `open`, which says whether a terminal
/// of that fleet did not show in time. The ones after such a one are opened
/// held, starting no terminal, as its window may still come and would be
/// taken for one they start. Returns the index of the late fleet.
pub fn open_until_late<T>(fleets: &[T], mut open: impl FnMut(&T, bool) -> bool) -> Option<usize> {
    let mut late = None;
    for (i, fleet) in fleets.iter().enumerate() {
        if open(fleet, late.is_some()) && late.is_none() {
            late = Some(i);
        }
    }
    late
}

/// What to say when fleet `late` has a terminal that did not show in time,
/// so the fleets `left` after it did not open.
#[must_use]
pub fn left_unopened(late: &str, left: &[&str]) -> String {
    format!(
        "a terminal of {late} may still show, so {} did not open",
        left.join(", ")
    )
}

/// How `"elevated": true` takes effect once it stands in a config its user
/// may write: any program of theirs could have put it there, so one install
/// locks the file and only the next trusts it.
pub const TWO_INSTALLS: &str = "run `daifuku install` twice from an administrator terminal: the first locks the config, the second, once you have looked through it, starts the elevated daemon";

/// Whether the daemon runs elevated, as its answer to doctor tells: its
/// status's `elevated` when it gave one, or whether Windows `refused` the
/// pipe. `terminal` is whether doctor runs elevated: an elevated daemon
/// refuses a terminal that is not. `None` when the answer does not tell.
#[must_use]
pub fn daemon_elevated(status: Option<bool>, refused: bool, terminal: bool) -> Option<bool> {
    status.or((refused && !terminal).then_some(true))
}

/// Whether the daemon runs with the rights the config asks for, `asked`
/// when the config reads, from its answer as [`daemon_elevated`] takes it.
/// `None` when that is not known: a daemon keeps the last config that read.
#[must_use]
pub fn rights_as_asked(
    asked: Option<bool>,
    status: Option<bool>,
    refused: bool,
    terminal: bool,
) -> Option<bool> {
    Some(asked? == daemon_elevated(status, refused, terminal)?)
}

/// Whether the logs doctor names are an elevated daemon's: those of the
/// daemon that runs when its answer tells, as [`daemon_elevated`] takes it,
/// and otherwise of the one the config asks for, `wants`.
#[must_use]
pub fn logs_elevated(wants: bool, status: Option<bool>, refused: bool, terminal: bool) -> bool {
    daemon_elevated(status, refused, terminal).unwrap_or(wants)
}

/// The whole config file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Where the schema lives, for editors. Ignored by Daifuku.
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Spacing around and between terminals.
    pub gaps: Gaps,
    /// The status border drawn around every terminal an agent reports from.
    pub border: Border,
    /// Keys that act on every fleet at once.
    pub hotkeys: Hotkeys,
    /// The fleets, each with its own hotkey.
    pub fleets: Vec<Fleet>,
    /// Accounts the agents sign in with, by a name of your own, for fleets
    /// that should not all run on the one in your profile.
    #[serde(
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_accounts"
    )]
    pub accounts: BTreeMap<String, Account>,
    /// Play Windows' Asterisk sound when an agent starts waiting for you,
    /// for when you are not looking at the screen.
    pub sound: bool,
    /// Start the daemon with administrator rights at sign-in, which fleets
    /// with `"admin": true` need. Off, it runs with your own rights. Takes
    /// effect at the next `daifuku install`, which registers the logon task.
    pub elevated: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema: None,
            gaps: Gaps::default(),
            border: Border::default(),
            hotkeys: Hotkeys::default(),
            fleets: vec![Fleet::default()],
            accounts: BTreeMap::new(),
            sound: false,
            elevated: false,
        }
    }
}

/// An account, as the folders the agents keep it in: the sign-in, settings,
/// hooks and sessions. A fleet that names it starts its agents with these
/// folders, so one fleet can work on one subscription and the next on
/// another.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields, default)]
pub struct Account {
    /// Claude Code's folder, which it takes from `CLAUDE_CONFIG_DIR`. Left
    /// out, Claude Code uses its own, `.claude` in your profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude: Option<PathBuf>,
    /// Codex's folder, which it takes from `CODEX_HOME`. Left out, Codex
    /// uses its own, `.codex` in your profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<PathBuf>,
    /// Warn once its agents' status lines report this share of the 5-hour
    /// or the weekly limit used, in percent, 1 to 100: the borders of its
    /// terminals turn the warning colour until the window resets. Needs
    /// `daifuku status-line` in Claude Code's status line.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100))]
    pub warn: Option<u8>,
    /// When its fleets get no more tasks from their backlog: the first rule
    /// that holds for a window, in the order written, says how much of it
    /// may be used. A window no rule holds for has no stop. Needs
    /// `daifuku status-line` in Claude Code's status line; with rules but no
    /// numbers reported yet, no task is handed out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stop_at: Vec<StopAt>,
}

/// One rule for when an account's fleets get no more tasks, such as
/// `{ "share": 75, "days": "mon-fri", "hours": "9-17" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct StopAt {
    /// No task is handed out once this share of the window is used, in
    /// percent, 1 to 100.
    #[schemars(range(min = 1, max = 100))]
    pub share: u8,
    /// The window it is for, `five_hour` or `seven_day`. Left out, both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<LimitWindow>,
    /// The days it holds on, in local time: `mon-fri`, `sat,sun` or one
    /// day. Left out, every day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<String>,
    /// The hours it holds in, in local time, from the first up to the
    /// second, 0 to 24: `8-18`, or `22-6` past midnight. Left out, all day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours: Option<String>,
    /// It holds only in this many minutes before the window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 10_080))]
    pub last_minutes: Option<u32>,
}

/// One of the two limits Claude Code reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitWindow {
    /// The 5-hour window.
    FiveHour,
    /// The weekly one.
    SevenDay,
}

/// The time a [`StopAt`] is checked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// Seconds since 1970, as windows reset at.
    pub now: u64,
    /// The local day, 0 for Monday to 6 for Sunday.
    pub weekday: u8,
    /// Local minutes since midnight.
    pub minute: u16,
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl StopAt {
    /// Whether it holds for `window`, which resets at `resets_at`, at
    /// `time`.
    #[must_use]
    pub fn holds(&self, window: LimitWindow, resets_at: u64, time: LocalTime) -> bool {
        self.window.is_none_or(|w| w == window)
            && self
                .days
                .as_deref()
                .is_none_or(|d| day_mask(d).is_ok_and(|m| m & (1 << time.weekday) != 0))
            && self.hours.as_deref().is_none_or(|h| {
                hour_span(h).is_ok_and(|(from, to)| {
                    let hour = time.minute / 60;
                    if from < to {
                        (from..to).contains(&hour)
                    } else {
                        hour >= from || hour < to
                    }
                })
            })
            && self
                .last_minutes
                .is_none_or(|m| resets_at > time.now && resets_at - time.now <= u64::from(m) * 60)
    }

    fn problem(&self) -> Option<String> {
        if !(1..=100).contains(&self.share) {
            return Some("a stop_at share is a percentage from 1 to 100".to_owned());
        }
        if let Some(Err(e)) = self.days.as_deref().map(day_mask) {
            return Some(e);
        }
        if let Some(Err(e)) = self.hours.as_deref().map(hour_span) {
            return Some(e);
        }
        if self
            .last_minutes
            .is_some_and(|m| !(1..=10_080).contains(&m))
        {
            return Some("last_minutes is 1 to 10080, a week".to_owned());
        }
        None
    }
}

/// `mon-fri`, `sat,sun` or `wed` as one bit per day, Monday the lowest.
fn day_mask(text: &str) -> Result<u8, String> {
    let day = |name: &str| {
        let name = name.trim().to_ascii_lowercase();
        DAYS.iter()
            .position(|d| *d == name)
            .ok_or_else(|| format!("days: `{name}` is not mon, tue, wed, thu, fri, sat or sun"))
    };
    let mut mask = 0u8;
    for part in text.split(',') {
        if let Some((from, to)) = part.split_once('-') {
            let (from, to) = (day(from)?, day(to)?);
            let mut d = from;
            loop {
                mask |= 1 << d;
                if d == to {
                    break;
                }
                d = (d + 1) % 7;
            }
        } else {
            mask |= 1 << day(part)?;
        }
    }
    Ok(mask)
}

/// `8-18` as its two hours, the first taken as 0 to 23.
fn hour_span(text: &str) -> Result<(u16, u16), String> {
    let bad = || format!("hours: `{text}` is not two hours 0 to 24, such as 8-18");
    let (from, to) = text.split_once('-').ok_or_else(bad)?;
    let hour = |h: &str| {
        let h = h.trim();
        // parse alone also takes a leading +.
        let digits = h.bytes().all(|b| b.is_ascii_digit());
        h.parse::<u16>().ok().filter(|h| digits && *h <= 24)
    };
    let (from, to) = (hour(from).ok_or_else(bad)?, hour(to).ok_or_else(bad)?);
    if from % 24 == to % 24 {
        return Err(format!(
            "hours: `{text}` is no time at all; leave hours out for all day"
        ));
    }
    Ok((from % 24, to))
}

impl Account {
    /// The variables a terminal of this account starts with, each with the
    /// folder it names.
    #[must_use]
    pub fn variables(&self) -> Vec<(&'static str, &Path)> {
        [
            ("CLAUDE_CONFIG_DIR", self.claude.as_deref()),
            ("CODEX_HOME", self.codex.as_deref()),
        ]
        .into_iter()
        .filter_map(|(name, folder)| Some((name, folder?)))
        .collect()
    }
}

/// The status border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields, default)]
pub struct Border {
    /// Draw status borders at all.
    pub enabled: bool,
    /// Thickness in physical pixels, 1 to 64; 0, which earlier versions took,
    /// draws as 1. `enabled: false` draws none.
    #[schemars(range(min = 0, max = 64))]
    pub width: i32,
    /// How far outside the visible frame the border sits, -64 to 64 pixels;
    /// negative overlaps the window's own edge.
    #[schemars(range(min = -64, max = 64))]
    pub offset: i32,
    /// The colours, as a set. `catppuccin` by default; `colorblind` is the
    /// Okabe-Ito palette, which stays distinct for every common kind of
    /// colour blindness.
    pub palette: Palette,
    /// Colours of your own, for any of the states. A state left out keeps
    /// the palette's colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colours: Option<OwnColours>,
    /// Draw each state at its own width, so a state reads without its
    /// colour: at a width of 4, done is 2, working 4, failed 6 and waiting 8.
    /// Always on with a high contrast theme.
    pub state_widths: bool,
    /// Let a waiting border breathe slowly, between 70 % and full brightness,
    /// the one thing on screen that moves. Off whenever Windows is set to
    /// show no animations or a high contrast theme is on.
    pub pulse: bool,
}

impl Default for Border {
    fn default() -> Self {
        Self {
            enabled: true,
            width: 4,
            offset: 0,
            palette: Palette::default(),
            colours: None,
            state_widths: true,
            pulse: true,
        }
    }
}

impl Border {
    /// The colours in use: your own where you set one, else the palette's.
    #[must_use]
    pub fn colours(&self) -> StateColours {
        let palette = self.palette.colours();
        let own = self.colours.unwrap_or_default();
        StateColours {
            working: own.working.unwrap_or(palette.working),
            waiting: own.waiting.unwrap_or(palette.waiting),
            done: own.done.unwrap_or(palette.done),
            failed: own.failed.unwrap_or(palette.failed),
            warning: own.warning.unwrap_or(palette.warning),
        }
    }

    /// The thickness a state is drawn at. With state widths each state is
    /// thicker than the one before it, done, working, failed, waiting, even
    /// at a width of 1, where halving alone would give three of them 1.
    #[must_use]
    pub fn width_for(&self, state: AgentState) -> i32 {
        let w = self.width.max(1);
        if !self.state_widths {
            return w;
        }
        let done = (w / 2).max(1);
        let working = w.max(done + 1);
        let failed = (w + w / 2).max(working + 1);
        let waiting = (w * 2).max(failed + 1);
        match state {
            AgentState::Done => done,
            AgentState::Working => working,
            AgentState::Failed => failed,
            AgentState::Waiting => waiting,
        }
    }
}

/// A named set of state colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Palette {
    /// Catppuccin Mocha: blue, yellow, green and red, and peach for an
    /// account's warning.
    #[default]
    Catppuccin,
    /// Okabe-Ito: sky blue, orange, bluish green and vermilion, and reddish
    /// purple for an account's warning, chosen to stay distinct for
    /// deuteranopia, protanopia and tritanopia.
    Colorblind,
}

impl Palette {
    /// The palette's colours.
    #[must_use]
    pub const fn colours(self) -> StateColours {
        match self {
            Self::Catppuccin => StateColours {
                working: Colour::new(0x89, 0xb4, 0xfa),
                waiting: Colour::new(0xf9, 0xe2, 0xaf),
                done: Colour::new(0xa6, 0xe3, 0xa1),
                failed: Colour::new(0xf3, 0x8b, 0xa8),
                warning: Colour::new(0xfa, 0xb3, 0x87),
            },
            Self::Colorblind => StateColours {
                working: Colour::new(0x56, 0xb4, 0xe9),
                waiting: Colour::new(0xe6, 0x9f, 0x00),
                done: Colour::new(0x00, 0x9e, 0x73),
                failed: Colour::new(0xd5, 0x5e, 0x00),
                warning: Colour::new(0xcc, 0x79, 0xa7),
            },
        }
    }
}

/// Colours of your own, as the file writes them. Each one is optional, so
/// overriding one state keeps the palette's colour for the other three.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields, default)]
pub struct OwnColours {
    /// Thinking and calling tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working: Option<Colour>,
    /// Blocked on you, the one to look for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Colour>,
    /// Finished its turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done: Option<Colour>,
    /// The turn ended on an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<Colour>,
    /// Working or done on an account that has reached its `warn`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<Colour>,
}

/// A colour for each agent state, as drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateColours {
    /// Thinking and calling tools. Blue.
    pub working: Colour,
    /// Blocked on you. Yellow, the one to look for.
    pub waiting: Colour,
    /// Finished its turn. Green.
    pub done: Colour,
    /// The turn ended on an error. Red.
    pub failed: Colour,
    /// Working or done on an account that has reached its `warn`. Peach.
    pub warning: Colour,
}

impl StateColours {
    /// The colour for one state.
    #[must_use]
    pub const fn of(&self, state: AgentState) -> Colour {
        match state {
            AgentState::Working => self.working,
            AgentState::Waiting => self.waiting,
            AgentState::Done => self.done,
            AgentState::Failed => self.failed,
        }
    }
}

/// Keys that act on whatever fleets are open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields, default)]
pub struct Hotkeys {
    /// Focus the terminal that has waited longest for you.
    pub next_waiting: Option<HotkeyText>,
    /// Put every fleet terminal back in its cell.
    pub snap: Option<HotkeyText>,
    /// Close every fleet's terminals at once, ending the agents in them.
    pub close: Option<HotkeyText>,
}

impl Default for Hotkeys {
    /// Ctrl and Alt, because common tiling setups live on Alt alone, and keys
    /// that type nothing with AltGr on the German, Swiss and French layouts,
    /// where AltGr is Ctrl and Alt together. Not Ctrl, Alt and Space: on the
    /// first machine Daifuku ran on, another program already held it. Close
    /// is on F4, as Alt and F4 closes one window.
    fn default() -> Self {
        Self {
            next_waiting: Some(HotkeyText::new("ctrl + alt + n")),
            snap: Some(HotkeyText::new("ctrl + alt + backspace")),
            close: Some(HotkeyText::new("ctrl + alt + f4")),
        }
    }
}

/// One fleet: a set of terminals opened and arranged together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields, default)]
pub struct Fleet {
    /// The name `daifuku open <name>` takes. Unique.
    pub name: String,
    /// How many terminals, 1 to 16.
    #[schemars(range(min = 1, max = MAX_FLEET))]
    pub count: u32,
    /// Which monitor the fleet goes on.
    pub monitor: MonitorPick,
    /// The part of the monitor the fleet fills, all of it by default.
    pub area: Area,
    /// Force a grid shape instead of the automatic one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
    /// The folder every terminal starts in. Defaults to your profile folder.
    /// `{n}` is replaced by the terminal's number, for one folder per agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
    /// What each terminal runs, `claude` by default. `null` opens a shell.
    /// `{n}` is replaced by the terminal's number, 1 for the first cell.
    pub command: Option<String>,
    /// The Windows Terminal profile to open, by name. Defaults to Windows
    /// Terminal's own default profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Open the terminals as administrator. Needs `"elevated": true`.
    pub admin: bool,
    /// Start PowerShell without the user's profile script.
    pub no_profile: bool,
    /// The key that opens this fleet, or brings it back if it is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<HotkeyText>,
    /// Other fleets, by name, that open or come back whenever this one does,
    /// before it, so this one ends up in front. Their own `with` is not
    /// followed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// Run each terminal in a group of its own at this priority: everything
    /// it starts runs at it and ends when the terminal closes. Left out, the
    /// terminals run as any other program.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// The account its agents sign in with, by its name under `accounts`.
    /// Left out, they use the one in your profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Keep each terminal with the session it runs, as `daifuku spawn`
    /// keeps a peer, so the fleet opens again with every cell resuming its
    /// last session: after Windows restarts, and after the fleet was closed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub resume: bool,
    /// A markdown file of tasks its agents work through, by full path. Each
    /// time one of them ends a turn holding no task, Daifuku hands it the
    /// next open one, within its account's `stop_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog: Option<PathBuf>,
}

impl Default for Fleet {
    fn default() -> Self {
        Self {
            name: "agents".to_owned(),
            count: 6,
            monitor: MonitorPick::Portrait,
            area: Area::Full,
            shape: None,
            directory: None,
            command: Some("claude".to_owned()),
            profile: None,
            admin: false,
            no_profile: false,
            hotkey: Some(HotkeyText::new("ctrl + alt + return")),
            with: Vec::new(),
            priority: None,
            account: None,
            resume: false,
            backlog: None,
        }
    }
}

/// Which monitor a fleet goes on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MonitorPick {
    /// The first monitor taller than wide, else the primary one.
    #[default]
    Portrait,
    /// The first monitor wider than tall, preferring the primary one.
    Landscape,
    /// The primary monitor.
    Primary,
    /// The first monitor that is not the primary one, else the primary one.
    Secondary,
    /// The monitor the mouse is on.
    Cursor,
    /// A monitor by its device name, `\\.\DISPLAY2`.
    Device(String),
}

impl FromStr for MonitorPick {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "portrait" => Self::Portrait,
            "landscape" => Self::Landscape,
            "primary" => Self::Primary,
            "secondary" => Self::Secondary,
            "cursor" | "mouse" => Self::Cursor,
            _ => Self::Device(s.to_owned()),
        })
    }
}

impl fmt::Display for MonitorPick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Cursor => "cursor",
            Self::Device(d) => d,
        })
    }
}

impl Serialize for MonitorPick {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MonitorPick {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(s.parse().unwrap_or(Self::Portrait))
    }
}

impl JsonSchema for MonitorPick {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MonitorPick".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        // The enum is what an editor offers; the last pattern takes every
        // word the loader takes, in any case, `mouse` included.
        schemars::json_schema!({
            "description": "portrait, landscape, primary, secondary, cursor, or a device name such as \\\\.\\DISPLAY2",
            "anyOf": [
                { "enum": ["portrait", "landscape", "primary", "secondary", "cursor"] },
                { "type": "string", "pattern": r"^\\\\\.\\" },
                { "type": "string", "pattern": any_case(&MONITOR_WORDS) }
            ]
        })
    }
}

/// Every word [`MonitorPick`] reads as a keyword, in lower case.
const MONITOR_WORDS: [&str; 6] = [
    "portrait",
    "landscape",
    "primary",
    "secondary",
    "cursor",
    "mouse",
];

/// A pattern that matches exactly one of `words`, in any case. Written with
/// a class per letter, which every JSON schema validator reads, not with an
/// inline flag, which many do not.
fn any_case(words: &[&str]) -> String {
    let alternatives: Vec<String> = words
        .iter()
        .map(|w| {
            w.chars()
                .map(|c| format!("[{c}{}]", c.to_ascii_uppercase()))
                .collect()
        })
        .collect();
    format!("^({})$", alternatives.join("|"))
}

/// The processor priority a group of processes runs at. Read in any case,
/// as `monitor` and `area` are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(transform = priority_in_any_case)]
pub enum Priority {
    /// Only when nothing else wants the processor, as a build should run
    /// while someone plays or listens to music.
    Idle,
    /// Below other programs.
    BelowNormal,
    /// As any other program.
    Normal,
}

impl Priority {
    /// The name it is written with.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::BelowNormal => "below-normal",
            Self::Normal => "normal",
        }
    }
}

/// Lets the derived schema of [`Priority`] take every name in any case, as
/// the loader does. The names stay what an editor offers, each with what it
/// means; a pattern built from those same names takes the rest.
fn priority_in_any_case(schema: &mut schemars::Schema) {
    let Some(serde_json::Value::Array(mut names)) = schema.remove("oneOf") else {
        return;
    };
    let words: Vec<String> = names
        .iter()
        .filter_map(|n| Some(n.get("const")?.as_str()?.to_owned()))
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    names.push(serde_json::json!({ "type": "string", "pattern": any_case(&words) }));
    schema.insert("anyOf".into(), serde_json::Value::Array(names));
}

impl<'de> Deserialize<'de> for Priority {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl FromStr for Priority {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "idle" => Ok(Self::Idle),
            "below-normal" => Ok(Self::BelowNormal),
            "normal" => Ok(Self::Normal),
            _ => Err(format!(
                "`{s}` is not a priority, write idle, below-normal or normal"
            )),
        }
    }
}

/// The part of its monitor's work area a fleet fills: all of it, a half, or
/// any rectangle given as fractions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Area {
    /// The whole work area.
    #[default]
    Full,
    /// The left half.
    Left,
    /// The right half.
    Right,
    /// The top half.
    Top,
    /// The bottom half.
    Bottom,
    /// A rectangle of fractions of the work area.
    Part(Part),
}

// JSON has no NaN, so every area a config file holds equals itself.
impl Eq for Area {}

/// A rectangle as fractions of a monitor's work area, from its top left
/// corner: `x` and `width` of its width, `y` and `height` of its height.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    /// The left edge, 0 to 1.
    pub x: f64,
    /// The top edge, 0 to 1.
    pub y: f64,
    /// The width, more than 0 and at most 1.
    pub width: f64,
    /// The height, more than 0 and at most 1.
    pub height: f64,
}

impl Part {
    /// How far past 1 an edge may add up to and still count as 1: fractions
    /// that add up to 1 on paper can come out a hair over it in floating
    /// point.
    const SLACK: f64 = 1e-9;

    /// What is wrong with it, if anything.
    fn problem(&self) -> Option<String> {
        let all = [self.x, self.y, self.width, self.height];
        if all.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Some(
                "x, y, width and height must be 0 to 1, as fractions of the monitor".into(),
            );
        }
        if self.width <= 0.0 || self.height <= 0.0 {
            return Some("width and height must be more than 0".into());
        }
        if self.x + self.width > 1.0 + Self::SLACK {
            return Some("x plus width is more than 1, past the right edge of the monitor".into());
        }
        if self.y + self.height > 1.0 + Self::SLACK {
            return Some(
                "y plus height is more than 1, past the bottom edge of the monitor".into(),
            );
        }
        None
    }
}

impl Area {
    /// The area as fractions of the work area.
    #[must_use]
    pub const fn part(self) -> Part {
        let (x, y, width, height) = match self {
            Self::Full => (0.0, 0.0, 1.0, 1.0),
            Self::Left => (0.0, 0.0, 0.5, 1.0),
            Self::Right => (0.5, 0.0, 0.5, 1.0),
            Self::Top => (0.0, 0.0, 1.0, 0.5),
            Self::Bottom => (0.0, 0.5, 1.0, 0.5),
            Self::Part(p) => return p,
        };
        Part {
            x,
            y,
            width,
            height,
        }
    }

    /// The rectangle the area covers of a monitor's work area `work`.
    #[must_use]
    pub fn within(self, work: Rect) -> Rect {
        let p = self.part();
        work.part(p.x, p.y, p.width, p.height)
    }

    /// The name it is written with, for the four halves and the whole.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::Full => Some("full"),
            Self::Left => Some("left"),
            Self::Right => Some("right"),
            Self::Top => Some("top"),
            Self::Bottom => Some("bottom"),
            Self::Part(_) => None,
        }
    }
}

/// Every name [`Area`] reads, in lower case.
const AREA_WORDS: [&str; 5] = ["full", "left", "right", "top", "bottom"];

impl FromStr for Area {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "full" => Self::Full,
            "left" => Self::Left,
            "right" => Self::Right,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => return Err(ConfigError::AreaName(s.to_owned())),
        })
    }
}

impl Serialize for Area {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.name() {
            Some(name) => s.serialize_str(name),
            None => self.part().serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Area {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Area;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "full, left, right, top, bottom, or an object with x, y, width and height",
                )
            }

            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Area, E> {
                s.parse().map_err(E::custom)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Area, A::Error> {
                Part::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Area::Part)
            }
        }

        d.deserialize_any(Visitor)
    }
}

impl JsonSchema for Area {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Area".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let fraction = |description: &str| serde_json::json!({ "description": description, "type": "number", "minimum": 0, "maximum": 1 });
        let size = |description: &str| serde_json::json!({ "description": description, "type": "number", "exclusiveMinimum": 0, "maximum": 1 });
        schemars::json_schema!({
            "description": "full, left, right, top, bottom, or a rectangle as fractions of the monitor's work area",
            "anyOf": [
                { "enum": AREA_WORDS },
                { "type": "string", "pattern": any_case(&AREA_WORDS) },
                {
                    "type": "object",
                    "properties": {
                        "x": fraction("The left edge, 0 to 1."),
                        "y": fraction("The top edge, 0 to 1."),
                        "width": size("The width, more than 0 and at most 1."),
                        "height": size("The height, more than 0 and at most 1.")
                    },
                    "required": ["x", "y", "width", "height"],
                    "additionalProperties": false
                }
            ]
        })
    }
}

/// A hotkey as written in the file. Kept as text so the file round-trips as
/// the user wrote it; [`Config::validate`] proves every one parses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct HotkeyText(pub String);

impl HotkeyText {
    /// Wraps a spelling.
    #[must_use]
    pub fn new(s: &str) -> Self {
        Self(s.to_owned())
    }

    /// Parses it.
    ///
    /// # Errors
    ///
    /// When the text is not a valid hotkey.
    pub fn parse(&self) -> Result<Hotkey, crate::hotkey::HotkeyError> {
        self.0.parse()
    }
}

/// An sRGB colour, written `#rrggbb` in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colour {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Colour {
    /// A colour from its channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// `#rrggbb`, lower case.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl FromStr for Colour {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        let bad = || ConfigError::Colour(s.to_owned());
        // Hex digits only: the channel parse below would also take a sign.
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad());
        Ok(Self::new(channel(0)?, channel(2)?, channel(4)?))
    }
}

impl Serialize for Colour {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Colour {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Colour {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Colour".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^#?[0-9a-fA-F]{6}$",
            "description": "A colour as #rrggbb"
        })
    }
}

/// Everything that can be wrong with a config file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigError {
    /// Not JSON, or JSON of the wrong shape.
    #[error("the config is not valid: {}", one_line(.0))]
    Parse(String),
    /// A colour that is not `#rrggbb`.
    #[error("`{}` is not a colour, write it as #rrggbb", one_line(.0))]
    Colour(String),
    /// Two fleets with one name.
    #[error("two fleets are called `{}`", one_line(.0))]
    DuplicateFleet(String),
    /// A fleet with no name.
    #[error("a fleet needs a name")]
    UnnamedFleet,
    /// A count outside 1 to 16.
    #[error("fleet `{}` asks for {count} terminals, the range is 1 to {MAX_FLEET}", one_line(.name))]
    Count {
        /// The fleet.
        name: String,
        /// What it asked for.
        count: u32,
    },
    /// A monitor that is neither a keyword nor a device name.
    #[error(
        "fleet `{}`: monitor `{}` is not portrait, landscape, primary, secondary, cursor or a device name such as \\\\.\\DISPLAY2",
        one_line(.name),
        one_line(.text)
    )]
    Monitor {
        /// The fleet.
        name: String,
        /// As written.
        text: String,
    },
    /// An area name that is not one of the halves or `full`.
    #[error(
        "`{}` is not an area, write full, left, right, top, bottom or {{ \"x\", \"y\", \"width\", \"height\" }}",
        one_line(.0)
    )]
    AreaName(String),
    /// An area that does not fit on its monitor.
    #[error("fleet `{}`: area {}", one_line(.name), one_line(.reason))]
    Area {
        /// The fleet.
        name: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A priority for a fleet whose terminals run no command, so no group
    /// to run at it.
    #[error(
        "fleet `{}` has a priority but no command: a priority applies to the command a terminal runs",
        one_line(.0)
    )]
    PriorityWithoutCommand(String),
    /// A fleet that resumes sessions but runs no command to resume them in.
    #[error(
        "fleet `{}` resumes sessions but has no command: a session resumes in the command a terminal runs",
        one_line(.0)
    )]
    ResumeWithoutCommand(String),
    /// A path in which a single backslash was read with the letter after it:
    /// `\t` in `C:\temp` is a tab.
    #[error(
        "{}: `{key}` has a single backslash{}, but a backslash must be written twice, as in \"C:\\\\work\"",
        one_line(.place),
        .line.map_or_else(String::new, |n| format!(" on line {n}"))
    )]
    SingleBackslash {
        /// The fleet or account.
        place: String,
        /// The key the path is under.
        key: &'static str,
        /// What was read, with the tab or the like in it.
        value: String,
        /// The line of the file it is in, from 1.
        line: Option<usize>,
    },
    /// A hotkey that does not parse.
    #[error("hotkey `{}`: {}", one_line(.text), one_line(.reason))]
    Hotkey {
        /// As written.
        text: String,
        /// Why it failed.
        reason: String,
    },
    /// One combination bound twice.
    #[error("`{}` is bound twice, by {} and {}", one_line(.key), one_line(.first), one_line(.second))]
    DuplicateHotkey {
        /// The combination, as Daifuku spells it.
        key: String,
        /// Where it is bound first.
        first: String,
        /// Where it is bound again.
        second: String,
    },
    /// A fleet to open with another that is not in the file, or is that
    /// fleet itself.
    #[error("fleet `{}` opens `{}` with it, which is {reason}", one_line(.name), one_line(.other))]
    With {
        /// The fleet.
        name: String,
        /// The one it names.
        other: String,
        /// `itself`, or `not a fleet in the file`.
        reason: &'static str,
    },
    /// Gaps or border sizes that make no sense.
    #[error("{0}")]
    Size(String),
    /// A fleet's account that is not under `accounts`.
    #[error("fleet `{}` signs in with account `{}`, which is not under accounts", one_line(.name), one_line(.account))]
    UnknownAccount {
        /// The fleet.
        name: String,
        /// The account it names.
        account: String,
    },
    /// A fleet's backlog that is not a full path.
    #[error(
        "fleet `{}`: backlog is not a full path, write it from the drive, such as C:\\work\\BACKLOG.md",
        one_line(.0)
    )]
    Backlog(String),
    /// An account that cannot be told apart from another, names no folder,
    /// or names one that is not a full path.
    #[error("account `{}`: {}", one_line(.name), one_line(.reason))]
    Account {
        /// The account.
        name: String,
        /// What is wrong with it.
        reason: String,
    },
}

/// Text from the file as an error echoes it, with a line break written the way the file writes it.
fn one_line(text: &str) -> String {
    text.replace('\n', "\\n").replace('\r', "\\r")
}

/// A config file's bytes as text: UTF-8, or UTF-16 when the file starts with
/// its byte order mark, as Windows PowerShell's `>` and `Out-File` write it.
///
/// # Errors
///
/// `InvalidData` when the bytes are neither.
pub fn decode(bytes: &[u8]) -> std::io::Result<String> {
    let invalid = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let (pairs, _) = rest.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|&pair| unit(pair)).collect();
        String::from_utf16(&units)
            .map_err(|_| invalid("the file is not whole UTF-16 text: save it as UTF-8".to_owned()))
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8(bytes.to_vec()).map_err(|e| {
            let good = &bytes[..e.utf8_error().valid_up_to()];
            let line = good.iter().filter(|&&b| b == b'\n').count() + 1;
            invalid(format!(
                "line {line} is not UTF-8 text: save the file as UTF-8"
            ))
        }),
    }
}

/// Why a file could not be read, in the words Windows has for it, without the
/// error number Rust adds after them.
#[must_use]
pub fn io_reason(e: &std::io::Error) -> String {
    let said = e.to_string();
    match e.raw_os_error() {
        Some(code) => said
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&said)
            .to_owned(),
        None => said,
    }
}

/// `what` followed by why `e` happened, as [`io_reason`] words it.
#[must_use]
pub fn failed(what: &str, e: &std::io::Error) -> String {
    format!("{what}: {}", io_reason(e))
}

/// `e` and what caused it, joined with ": ", where an I/O error in the chain
/// is worded by [`io_reason`], without its error number.
#[must_use]
pub fn reason_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = Vec::new();
    let mut next = Some(e);
    while let Some(err) = next {
        parts.push(match err.downcast_ref::<std::io::Error>() {
            Some(io) => io_reason(io),
            None => err.to_string(),
        });
        next = err.source();
    }
    parts.join(": ")
}

/// What is wrong with a file that did not parse, in the words of someone
/// editing it rather than the parser's, with where it is.
fn plain_json_error(e: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let full = e.to_string();
    let place = format!(" at line {} column {}", e.line(), e.column());
    let message = full.strip_suffix(&place).unwrap_or(&full);
    let words = match e.classify() {
        Category::Eof => "the file ends before every {, [ and \" in it is closed".to_owned(),
        Category::Syntax => plain_syntax(message).to_owned(),
        Category::Data => plain_data(message),
        Category::Io => message.to_owned(),
    };
    if e.line() == 0 {
        words
    } else if message == CONTROL_IN_STRING && e.column() == 0 && e.line() > 1 {
        // The line break that ended the line before is counted on the next one.
        format!("{words} at the end of line {}", e.line() - 1)
    } else {
        format!("{words}{place}")
    }
}

/// The parser's words for a line break or tab inside double quotes.
const CONTROL_IN_STRING: &str = "control character (\\u0000-\\u001F) found while parsing a string";

/// A JSON syntax error in plain words.
fn plain_syntax(message: &str) -> &str {
    match message {
        "key must be a string" => "a key must be in double quotes, and comments are not allowed",
        "trailing comma" => "there is a comma after the last item",
        "expected `,` or `}`" => "a comma or a } is missing",
        "expected `,` or `]`" => "a comma or a ] is missing",
        "expected `:`" => "a colon is missing after a key",
        "expected value" | "expected ident" => {
            "a value is missing or misspelt; text goes in double quotes, and true, false and null in lower case"
        }
        "invalid escape" => r#"a backslash must be written twice, as in "C:\\work""#,
        CONTROL_IN_STRING => {
            r#"a closing " is missing, or a line break or tab inside double quotes is not written as \n or \t"#
        }
        "trailing characters" => "there is more after the last }",
        "invalid number" | "number out of range" => "a number does not read as one",
        other => other,
    }
}

/// A value of the wrong kind in plain words. Messages the config's own
/// types give are plain already and stay as they are.
fn plain_data(message: &str) -> String {
    let (out_of_range, rest) = match message.strip_prefix("invalid value: ") {
        Some(rest) => (true, Some(rest)),
        None => (false, message.strip_prefix("invalid type: ")),
    };
    if let Some((got, want)) = rest.and_then(|rest| rest.rsplit_once(", expected ")) {
        let kind = match whole_range(want) {
            Some((low, high)) if out_of_range => format!("a whole number from {low} to {high}"),
            _ => plain_kind(want).to_owned(),
        };
        return format!("expected {kind}, not {}", plain_value(got));
    }
    if let Some(rest) = message.strip_prefix("unknown field ") {
        return format!("unknown key {rest}");
    }
    if let Some(rest) = message.strip_prefix("unknown variant ") {
        return format!("unknown value {rest}");
    }
    if let Some(name) = message.strip_prefix("missing field ") {
        return format!("{name} is missing");
    }
    if let Some(name) = message.strip_prefix("duplicate field ") {
        return format!("{name} is there twice");
    }
    message.to_owned()
}

/// The lowest and highest value a whole number type holds.
fn whole_range(want: &str) -> Option<(i128, i128)> {
    Some(match want {
        "u8" => (0, u8::MAX.into()),
        "u16" => (0, u16::MAX.into()),
        "u32" => (0, u32::MAX.into()),
        "u64" | "usize" => (0, u64::MAX.into()),
        "i8" => (i8::MIN.into(), i8::MAX.into()),
        "i16" => (i16::MIN.into(), i16::MAX.into()),
        "i32" => (i32::MIN.into(), i32::MAX.into()),
        "i64" | "isize" => (i64::MIN.into(), i64::MAX.into()),
        _ => return None,
    })
}

/// What a value should have been, for a person rather than a programmer.
fn plain_kind(want: &str) -> &str {
    match want {
        "u8" | "u16" | "u32" | "u64" | "usize" => "a whole number from 0",
        "i8" | "i16" | "i32" | "i64" | "isize" => "a whole number",
        "f32" | "f64" => "a number",
        "a boolean" => "true or false",
        "a string" | "a borrowed string" | "a character" => "text in double quotes",
        "a sequence" => "a list in [ ]",
        "a map" => "an object in { }",
        w if w.starts_with("struct ") => "an object in { }",
        w => w,
    }
}

/// The value that was there instead, as it is written in the file.
fn plain_value(got: &str) -> String {
    let quoted = |prefix: &str| {
        got.strip_prefix(prefix)
            .and_then(|v| v.strip_prefix('`'))
            .and_then(|v| v.strip_suffix('`'))
            .map(str::to_owned)
    };
    if let Some(text) = got.strip_prefix("string ") {
        return text.to_owned();
    }
    quoted("integer ")
        .or_else(|| quoted("floating point "))
        .or_else(|| quoted("boolean "))
        .unwrap_or_else(|| {
            match got {
                "map" => "an object",
                "sequence" => "a list",
                "unit value" => "null",
                other => other,
            }
            .to_owned()
        })
}

object_only!(Account, StopAt, Border, OwnColours, Hotkeys, Fleet);

/// Whether `path` holds a character no Windows path can, which JSON makes of
/// a single backslash before b, f, n, r or t.
fn single_backslash(path: &Path) -> bool {
    path.to_string_lossy().chars().any(|c| c < ' ')
}

/// The text of `path`, empty for none.
fn written(path: Option<&Path>) -> String {
    path.map_or_else(String::new, |p| p.to_string_lossy().into_owned())
}

/// The line of `text`, from 1, on which `key` has `value`.
fn line_of(text: &str, key: &str, value: &str) -> Option<usize> {
    let quoted = format!("\"{key}\"");
    text.match_indices(&quoted).find_map(|(at, _)| {
        let rest = text[at + quoted.len()..].trim_start().strip_prefix(':')?;
        let read = serde_json::Deserializer::from_str(rest)
            .into_iter::<String>()
            .next()?
            .ok()?;
        let start = text.len() - rest.trim_start().len();
        (read == value).then(|| text[..start].matches('\n').count() + 1)
    })
}

/// Whether a path in `command` was pasted with single backslashes. A tab or
/// line break may be meant in a command, but not right after a drive, where
/// every pasted path that JSON takes has one: `C:\tools`, never `C:\src`.
/// With three lines or more a line break there is meant too: `D:` changes the drive.
fn single_backslash_after_drive(command: &str) -> bool {
    let chars: Vec<char> = std::iter::once(' ').chain(command.chars()).collect();
    let lines = command.lines().count();
    chars.windows(4).any(|w| {
        matches!(w, [before, drive, ':', after]
            if !before.is_alphanumeric()
                && drive.is_ascii_alphabetic()
                && *after < ' '
                && (lines < 3 || !matches!(after, '\n' | '\r')))
    })
}

/// Reads `accounts`, refusing a name written twice, which a map would keep only the last of.
fn unique_accounts<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Account>, D::Error> {
    struct Accounts;
    impl<'de> serde::de::Visitor<'de> for Accounts {
        type Value = BTreeMap<String, Account>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a map")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut accounts = BTreeMap::new();
            while let Some((name, account)) = map.next_entry::<String, Account>()? {
                if accounts.contains_key(&name) {
                    return Err(serde::de::Error::custom(format!(
                        "account `{}`: two accounts have this name",
                        one_line(&name)
                    )));
                }
                accounts.insert(name, account);
            }
            Ok(accounts)
        }
    }
    deserializer.deserialize_map(Accounts)
}

/// A config's top level, an object only: a derived struct reads `[]` as the default config.
struct TopLevel(Config);

impl<'de> Deserialize<'de> for TopLevel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = Config;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("struct Config")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Config, A::Error> {
                Config::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(Object).map(Self)
    }
}

impl Config {
    /// Reads and validates a config file's text. An empty or whitespace-only
    /// file is the default config. A byte order mark, which Notepad and other
    /// Windows editors may write, is skipped.
    ///
    /// # Errors
    ///
    /// When the JSON does not parse or [`Config::validate`] fails.
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let config = if text.trim().is_empty() {
            Self::default()
        } else {
            serde_json::from_str::<TopLevel>(text)
                .map_err(|e| ConfigError::Parse(plain_json_error(&e)))?
                .0
        };
        config.validate().map_err(|e| match e {
            ConfigError::SingleBackslash {
                place, key, value, ..
            } => ConfigError::SingleBackslash {
                line: line_of(text, key, &value),
                place,
                key,
                value,
            },
            other => other,
        })?;
        Ok(config)
    }

    /// Checks everything a type cannot: unique names, counts in range, every
    /// monitor a keyword or a device name, every area on its monitor, every
    /// fleet opened with another one in the file, every hotkey parses and
    /// none is bound twice.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(0..=1000).contains(&self.gaps.outer) || !(0..=1000).contains(&self.gaps.inner) {
            return Err(ConfigError::Size("gaps must be 0 to 1000 pixels".into()));
        }
        if !(0..=64).contains(&self.border.width) {
            return Err(ConfigError::Size(
                "border width must be 1 to 64 pixels; set enabled to false for no border".into(),
            ));
        }
        // Past this a border's bitmap grows without bound, and near the end
        // of the integer range its size wraps.
        if !(-64..=64).contains(&self.border.offset) {
            return Err(ConfigError::Size(
                "border offset must be -64 to 64 pixels".into(),
            ));
        }
        let mut names = BTreeSet::new();
        for fleet in &self.fleets {
            if fleet.name.trim().is_empty() {
                return Err(ConfigError::UnnamedFleet);
            }
            if !names.insert(fleet.name.to_ascii_lowercase()) {
                return Err(ConfigError::DuplicateFleet(fleet.name.clone()));
            }
            if !(1..=MAX_FLEET).contains(&fleet.count) {
                return Err(ConfigError::Count {
                    name: fleet.name.clone(),
                    count: fleet.count,
                });
            }
            // Windows names every monitor `\\.\DISPLAYn`. Anything else is a
            // misspelt keyword, which would open the fleet on the primary
            // monitor without a word.
            if let MonitorPick::Device(text) = &fleet.monitor
                && !text.starts_with(r"\\.\")
            {
                return Err(ConfigError::Monitor {
                    name: fleet.name.clone(),
                    text: text.clone(),
                });
            }
            if fleet.priority.is_some() && fleet.command.is_none() {
                return Err(ConfigError::PriorityWithoutCommand(fleet.name.clone()));
            }
            if fleet.resume && fleet.command.is_none() {
                return Err(ConfigError::ResumeWithoutCommand(fleet.name.clone()));
            }
            if let Some(reason) = fleet.area.part().problem() {
                return Err(ConfigError::Area {
                    name: fleet.name.clone(),
                    reason,
                });
            }
            for (key, path) in [("directory", &fleet.directory), ("backlog", &fleet.backlog)] {
                if path.as_deref().is_some_and(single_backslash) {
                    return Err(ConfigError::SingleBackslash {
                        place: format!("fleet `{}`", fleet.name),
                        key,
                        value: written(path.as_deref()),
                        line: None,
                    });
                }
            }
            if fleet
                .command
                .as_deref()
                .is_some_and(single_backslash_after_drive)
            {
                return Err(ConfigError::SingleBackslash {
                    place: format!("fleet `{}`", fleet.name),
                    key: "command",
                    value: fleet.command.clone().unwrap_or_default(),
                    line: None,
                });
            }
            if fleet.backlog.as_deref().is_some_and(|b| !b.is_absolute()) {
                return Err(ConfigError::Backlog(fleet.name.clone()));
            }
            if let Some(account) = &fleet.account
                && self.account(account).is_none()
            {
                return Err(ConfigError::UnknownAccount {
                    name: fleet.name.clone(),
                    account: account.clone(),
                });
            }
        }
        self.validate_accounts()?;
        for fleet in &self.fleets {
            for other in &fleet.with {
                let reason = if other.eq_ignore_ascii_case(&fleet.name) {
                    "itself"
                } else if self.fleet(other).is_none() {
                    "not a fleet in the file"
                } else {
                    continue;
                };
                return Err(ConfigError::With {
                    name: fleet.name.clone(),
                    other: other.clone(),
                    reason,
                });
            }
        }
        let mut bound = BTreeMap::new();
        for (place, text) in self.all_hotkeys() {
            let key = text.parse().map_err(|e| ConfigError::Hotkey {
                text: text.0.clone(),
                reason: e.to_string(),
            })?;
            if let Some(first) = bound.insert(key, place.clone()) {
                return Err(ConfigError::DuplicateHotkey {
                    key: key.to_string(),
                    first,
                    second: place,
                });
            }
        }
        Ok(())
    }

    /// Every account has a name of its own in any case, at least one folder,
    /// and only full paths: a relative one would be read from whatever
    /// folder the terminal starts in.
    fn validate_accounts(&self) -> Result<(), ConfigError> {
        let mut names = BTreeSet::new();
        // Each variable's folder, as written in any case and with or
        // without a separator at the end: two accounts in one folder are
        // one sign-in.
        let mut folders = BTreeSet::new();
        for (name, account) in &self.accounts {
            let problem = |reason: &str| ConfigError::Account {
                name: name.clone(),
                reason: reason.to_owned(),
            };
            if name.trim().is_empty() {
                return Err(problem("an account needs a name"));
            }
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(problem("two accounts have this name"));
            }
            let variables = account.variables();
            if variables.is_empty() {
                return Err(problem("name a folder for claude, codex or both"));
            }
            if account.warn.is_some_and(|w| !(1..=100).contains(&w)) {
                return Err(problem("warn is a percentage from 1 to 100"));
            }
            if let Some(reason) = account.stop_at.iter().find_map(StopAt::problem) {
                return Err(problem(&reason));
            }
            for (variable, folder) in variables {
                if !folders.insert((variable, folder_key(folder))) {
                    return Err(ConfigError::Account {
                        name: name.clone(),
                        reason: format!("`{}` is another account's folder too", folder.display()),
                    });
                }
                if !folder.is_absolute() {
                    return Err(ConfigError::Account {
                        name: name.clone(),
                        reason: format!(
                            "`{}` is not a full path, write it from the drive, such as C:\\Users\\you\\.claude-work",
                            folder.display()
                        ),
                    });
                }
            }
            for (key, path) in [("claude", &account.claude), ("codex", &account.codex)] {
                if path.as_deref().is_some_and(single_backslash) {
                    return Err(ConfigError::SingleBackslash {
                        place: format!("account `{name}`"),
                        key,
                        value: written(path.as_deref()),
                        line: None,
                    });
                }
            }
        }
        Ok(())
    }

    /// An account by name, ignoring case.
    #[must_use]
    pub fn account(&self, name: &str) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, a)| a)
    }

    /// The account `fleet` signs in with, `None` for the one in the profile.
    #[must_use]
    pub fn account_of(&self, fleet: &Fleet) -> Option<&Account> {
        fleet.account.as_deref().and_then(|a| self.account(a))
    }

    /// The account whose Claude Code folder is `folder`, in any case and
    /// with or without a separator at the end, with its name.
    #[must_use]
    pub fn account_in(&self, folder: &Path) -> Option<(&str, &Account)> {
        let key = folder_key(folder);
        self.accounts
            .iter()
            .find(|(_, a)| a.claude.as_deref().is_some_and(|c| folder_key(c) == key))
            .map(|(n, a)| (n.as_str(), a))
    }

    /// Every hotkey in the file, with where it is bound.
    fn all_hotkeys(&self) -> impl Iterator<Item = (String, &HotkeyText)> {
        let global = [
            ("next_waiting", &self.hotkeys.next_waiting),
            ("snap", &self.hotkeys.snap),
            ("close", &self.hotkeys.close),
        ];
        let global = global
            .into_iter()
            .filter_map(|(name, key)| Some((format!("`{name}` under hotkeys"), key.as_ref()?)));
        let fleets = self
            .fleets
            .iter()
            .filter_map(|f| Some((format!("fleet `{}`", f.name), f.hotkey.as_ref()?)));
        global.chain(fleets)
    }

    /// A fleet by name, ignoring case.
    #[must_use]
    pub fn fleet(&self, name: &str) -> Option<&Fleet> {
        self.fleets
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(name))
    }

    /// The JSON schema editors validate the file against.
    #[must_use]
    pub fn schema() -> String {
        let schema = schemars::schema_for!(Config);
        serde_json::to_string_pretty(&schema).unwrap_or_default() + "\n"
    }
}

/// A folder's path parts, each letter lowered on its own: `C:\Users\Me` and `c:\users\me` match.
#[must_use]
pub fn folder_key(folder: &Path) -> Vec<String> {
    folder
        .components()
        .map(|c| {
            c.as_os_str()
                .to_string_lossy()
                .chars()
                .flat_map(char::to_lowercase)
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fleet of an opening of `n`, with the one at `late` late: each
    /// one opened, in order, whether held, and which one is named late.
    fn opening(n: usize, late: Option<usize>) -> (Vec<(usize, bool)>, Option<usize>) {
        let fleets: Vec<usize> = (0..n).collect();
        let mut opened = Vec::new();
        let said = open_until_late(&fleets, |&f, held| {
            opened.push((f, held));
            !held && Some(f) == late
        });
        (opened, said)
    }

    #[test]
    fn nothing_starts_after_a_fleet_whose_terminal_was_late() {
        for n in 1..=4 {
            for late in 0..n {
                let (opened, said) = opening(n, Some(late));
                let want: Vec<(usize, bool)> = (0..n).map(|f| (f, f > late)).collect();
                assert_eq!(opened, want, "{n} fleets, {late} late");
                assert_eq!(said, Some(late));
            }
            let (opened, said) = opening(n, None);
            assert_eq!(opened, (0..n).map(|f| (f, false)).collect::<Vec<_>>());
            assert_eq!(said, None);
        }
    }

    #[test]
    fn the_daemon_rights_are_checked_from_either_terminal_and_only_against_a_config_that_reads() {
        for asked in [None, Some(false), Some(true)] {
            for daemon in [false, true] {
                for terminal in [false, true] {
                    // An elevated daemon refuses a terminal that is not.
                    let refused = daemon && !terminal;
                    let status = (!refused).then_some(daemon);
                    let said = rights_as_asked(asked, status, refused, terminal);
                    let want = asked.map(|a| a == daemon);
                    assert_eq!(
                        said, want,
                        "asked {asked:?}, daemon {daemon}, terminal {terminal}"
                    );
                }
            }
        }
        // No answer, or from an administrator terminal a pipe that is someone else's.
        for (refused, terminal) in [(false, false), (false, true), (true, true)] {
            assert_eq!(rights_as_asked(Some(false), None, refused, terminal), None);
            assert_eq!(daemon_elevated(None, refused, terminal), None);
        }
    }

    #[test]
    fn doctor_names_the_logs_of_the_daemon_that_runs() {
        for wants in [false, true] {
            for daemon in [false, true] {
                for terminal in [false, true] {
                    let refused = daemon && !terminal;
                    let status = (!refused).then_some(daemon);
                    assert_eq!(
                        logs_elevated(wants, status, refused, terminal),
                        daemon,
                        "wants {wants}, daemon {daemon}, terminal {terminal}"
                    );
                }
            }
            // No answer that tells: the daemon the config asks for.
            assert_eq!(logs_elevated(wants, None, false, false), wants);
            assert_eq!(logs_elevated(wants, None, true, true), wants);
        }
    }

    #[test]
    fn the_limits_allow_for_the_largest_opening_and_the_keys_behind_it() {
        let show = |terminals: u32| SHOW_TIMEOUT * terminals;
        let one = Config::from_json(r#"{"fleets":[{"name":"crew","count":2}]}"#).unwrap();
        // Never less than one full fleet, as before.
        assert!(run_limit(&one) > show(MAX_FLEET));
        assert!(busy_limit(&one) >= run_limit(&one));
        let three = Config::from_json(
            r#"{"fleets":[
                {"name":"crew","count":16,"hotkey":null},
                {"name":"site","count":16,"hotkey":null},
                {"name":"lead","count":16,"with":["crew","site"]},
                {"name":"solo","count":16,"hotkey":"ctrl + alt + 9"}
            ]}"#,
        )
        .unwrap();
        assert!(run_limit(&three) > show(48), "{:?}", run_limit(&three));
        // A key for `solo` pressed while `lead` opens waits behind it.
        assert!(busy_limit(&three) > show(64), "{:?}", busy_limit(&three));
        assert!(busy_limit(&three) >= run_limit(&three));
    }

    #[test]
    fn the_late_fleet_and_the_ones_left_are_named() {
        assert_eq!(
            left_unopened("crew", &["lead", "site"]),
            "a terminal of crew may still show, so lead, site did not open"
        );
    }

    #[test]
    fn a_folder_with_a_letter_outside_ascii_is_one_folder_in_either_case() {
        // Windows tells folders apart without regard to case, for every letter
        // and not only the ASCII ones, so two spellings of one folder have to
        // come out as one key here as well.
        assert_eq!(
            folder_key(Path::new("C:/Users/M\u{00dc}LLER/.claude")),
            folder_key(Path::new("C:/Users/m\u{00fc}ller/.claude"))
        );
        assert_eq!(
            folder_key(Path::new("C:/Users/Caf\u{00e9}/.claude")),
            folder_key(Path::new("C:/Users/CAF\u{00c9}/.claude"))
        );
    }

    #[test]
    fn a_folder_ending_in_the_final_small_sigma_is_not_the_one_in_capitals() {
        // Windows keeps these two apart, and takes the other small sigma for the capital one.
        let capitals = folder_key(Path::new("C:/\u{039f}\u{0394}\u{039f}\u{03a3}/.claude"));
        assert_eq!(
            folder_key(Path::new("C:/\u{03bf}\u{03b4}\u{03bf}\u{03c3}/.claude")),
            capitals
        );
        assert_ne!(
            folder_key(Path::new("C:/\u{03bf}\u{03b4}\u{03bf}\u{03c2}/.claude")),
            capitals
        );
    }

    #[test]
    fn every_monitor_keyword_parses_to_its_own_pick() {
        assert_eq!(
            "portrait".parse::<MonitorPick>().unwrap(),
            MonitorPick::Portrait
        );
        assert_eq!(
            "landscape".parse::<MonitorPick>().unwrap(),
            MonitorPick::Landscape
        );
        assert_eq!(
            "primary".parse::<MonitorPick>().unwrap(),
            MonitorPick::Primary
        );
        assert_eq!(
            "secondary".parse::<MonitorPick>().unwrap(),
            MonitorPick::Secondary
        );
        assert_eq!(
            "cursor".parse::<MonitorPick>().unwrap(),
            MonitorPick::Cursor
        );
        assert_eq!(
            "DISPLAY9".parse::<MonitorPick>().unwrap(),
            MonitorPick::Device("DISPLAY9".into())
        );
    }

    #[test]
    fn the_schema_describes_monitors_and_colours() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let defs = &schema["$defs"];
        assert!(defs["MonitorPick"]["anyOf"].is_array());
        // Any other string is a misspelt keyword, which editors should flag.
        assert_eq!(defs["MonitorPick"]["anyOf"][1]["pattern"], r"^\\\\\.\\");
        assert_eq!(defs["Colour"]["pattern"], "^#?[0-9a-fA-F]{6}$");
    }

    /// Whether `text` matches `pattern`, a pattern as [`any_case`] writes
    /// it: alternatives of one bracketed class per letter.
    fn matches_any_case(pattern: &str, text: &str) -> bool {
        let inner = pattern
            .strip_prefix("^(")
            .and_then(|p| p.strip_suffix(")$"))
            .unwrap();
        inner.split('|').any(|alternative| {
            let classes: Vec<&str> = alternative
                .split(']')
                .filter(|c| !c.is_empty())
                .map(|c| c.strip_prefix('[').unwrap())
                .collect();
            classes.len() == text.chars().count()
                && classes.iter().zip(text.chars()).all(|(c, t)| c.contains(t))
        })
    }

    #[test]
    fn the_schema_takes_every_monitor_word_the_loader_takes() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let pattern = schema["$defs"]["MonitorPick"]["anyOf"][2]["pattern"]
            .as_str()
            .unwrap();
        for text in [
            "Portrait",
            "mouse",
            "MOUSE",
            "Cursor",
            "landscape",
            "SECONDARY",
        ] {
            let json = format!(r#"{{"fleets":[{{"name":"a","monitor":"{text}"}}]}}"#);
            assert!(Config::from_json(&json).is_ok(), "the loader takes {text}");
            assert!(matches_any_case(pattern, text), "the schema takes {text}");
        }
        for text in ["sideways", "Wide", "DISPLAY2", "portraits", "mous"] {
            assert!(!matches_any_case(pattern, text), "{text}");
        }
        for word in MONITOR_WORDS {
            assert!(
                !matches!(word.parse::<MonitorPick>(), Ok(MonitorPick::Device(_))),
                "{word} is a keyword to the loader"
            );
        }
    }

    #[test]
    fn zero_gaps_are_allowed() {
        assert!(Config::from_json(r#"{"gaps":{"outer":0,"inner":0}}"#).is_ok());
        assert!(Config::from_json(r#"{"gaps":{"outer":0,"inner":-1}}"#).is_err());
    }

    #[test]
    fn no_file_is_one_fleet_of_six_claudes_on_the_portrait_monitor_with_the_users_rights() {
        let c = Config::from_json("").unwrap();
        assert!(!c.elevated);
        assert_eq!(c.fleets.len(), 1);
        let f = &c.fleets[0];
        assert_eq!(
            (f.count, f.admin, f.command.as_deref()),
            (6, false, Some("claude"))
        );
        assert_eq!(f.monitor, MonitorPick::Portrait);
    }

    #[test]
    fn elevation_is_asked_for_by_one_top_level_key() {
        assert!(Config::from_json(r#"{"elevated": true}"#).unwrap().elevated);
        assert!(
            !Config::from_json(r#"{"elevated": false}"#)
                .unwrap()
                .elevated
        );
        assert!(Config::from_json(r#"{"elevated": "yes"}"#).is_err());
        // An administrator fleet alone does not ask for it.
        let admin = Config::from_json(r#"{"fleets":[{"name":"a","admin":true}]}"#).unwrap();
        assert!(admin.fleets[0].admin && !admin.elevated);
    }

    #[test]
    fn a_utf16_file_reads_like_a_utf8_one() {
        let text = "{\"fleets\":[{\"name\":\"ä\"}]}";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        for bytes in [le, be, text.as_bytes().to_vec()] {
            let c = Config::from_json(&decode(&bytes).unwrap()).unwrap();
            assert_eq!(c.fleets[0].name, "ä");
        }
        assert!(decode(&[0xC3]).is_err());
    }

    #[test]
    fn a_file_in_another_encoding_says_which_line_in_plain_words() {
        let ansi = b"{\"fleets\": [\n  {\"name\": \"Gr\xfcezi\"}\n]}";
        let said = decode(ansi).unwrap_err().to_string();
        assert_eq!(said, "line 2 is not UTF-8 text: save the file as UTF-8");
        let mut lone = vec![0xFF, 0xFE];
        lone.extend(0xD800u16.to_le_bytes());
        let said = decode(&lone).unwrap_err().to_string();
        assert_eq!(said, "the file is not whole UTF-16 text: save it as UTF-8");
    }

    #[test]
    fn a_byte_order_mark_is_skipped() {
        let c = Config::from_json("\u{feff}{\"fleets\":[{\"name\":\"a\"}]}").unwrap();
        assert_eq!(c.fleets[0].name, "a");
        assert!(Config::from_json("\u{feff}").is_ok());
    }

    #[test]
    fn an_empty_object_is_the_default_too() {
        assert_eq!(Config::from_json("{}").unwrap(), Config::default());
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        let c = Config::default();
        assert!(!c.sound && !c.elevated);
        assert!(c.border.enabled && c.border.pulse && c.border.state_widths);
        let f = &c.fleets[0];
        assert!(!f.admin && !f.no_profile && !f.resume);
    }

    #[test]
    fn a_list_at_the_top_is_refused_as_the_wrong_type() {
        for text in ["[]", "[ ]", "\n  [\n  ]\n", r#"["x"]"#, r#"[{"name":"a"}]"#] {
            let e = Config::from_json(text).unwrap_err();
            let ConfigError::Parse(message) = &e else {
                panic!("{text}: {e}");
            };
            assert!(
                message.starts_with("expected an object in { }, not a list at line "),
                "{text}: {message}"
            );
        }
        let other = Config::from_json(r#""x""#).unwrap_err().to_string();
        assert!(
            other.contains("expected an object in { }, not \"x\" at line "),
            "{other}"
        );
    }

    #[test]
    fn an_empty_or_blank_file_and_an_empty_object_still_load() {
        for text in ["", "   ", " \r\n\t\n", "{}", " { } "] {
            assert_eq!(
                Config::from_json(text).unwrap(),
                Config::default(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_example_in_the_module_docs_parses() {
        let text = r#"{
          "$schema": "https://portfolio-izanagi.vercel.app/get/daifuku/schema.json",
          "fleets": [
            { "name": "agents", "count": 6, "monitor": "portrait", "hotkey": "ctrl + alt + return" },
            { "name": "mochi", "count": 4, "directory": "C:\\src\\Mochi", "hotkey": "ctrl + alt + m" }
          ]
        }"#;
        let c = Config::from_json(text).unwrap();
        assert_eq!(c.fleet("MOCHI").unwrap().count, 4);
        assert_eq!(c.fleet("mochi").unwrap().command.as_deref(), Some("claude"));
    }

    #[test]
    fn a_config_that_links_the_old_schema_address_still_loads() {
        let text = r#"{
          "$schema": "https://get-daifuku.vercel.app/schema.json",
          "fleets": [{ "name": "agents", "count": 3 }]
        }"#;
        let c = Config::from_json(text).unwrap();
        assert_eq!(
            c.schema.as_deref(),
            Some("https://get-daifuku.vercel.app/schema.json")
        );
        assert_eq!(c.fleet("agents").unwrap().count, 3);
    }

    #[test]
    fn the_site_address_is_the_portfolio_route() {
        assert_eq!(SITE, "https://portfolio-izanagi.vercel.app/get/daifuku");
    }

    #[test]
    fn a_null_command_means_a_plain_shell() {
        let c = Config::from_json(r#"{"fleets":[{"name":"x","command":null}]}"#).unwrap();
        assert_eq!(c.fleets[0].command, None);
    }

    #[test]
    fn a_typo_in_a_key_is_an_error_not_a_silent_default() {
        let e = Config::from_json(r#"{"fleets":[{"name":"x","cuont":3}]}"#).unwrap_err();
        assert!(matches!(e, ConfigError::Parse(_)), "{e}");
    }

    #[test]
    fn a_file_that_does_not_parse_says_why_in_plain_words() {
        let cases = [
            (
                r#"{"fleets":[{"name":"a","count":"four"}]}"#,
                "a whole number",
            ),
            (r#"{"fleets":[{"name":"a","count":-1}]}"#, "a whole number"),
            (r#"{"border":{"width":1.5}}"#, "a whole number"),
            (r#"{"fleets":["a"]}"#, "an object"),
            (r#"{"border":{"pulse":"yes"}}"#, "true or false"),
            ("{\n  \"fleets\": [{ \"name\": \"a\" }\n", "ends before"),
            ("{\n  // mine\n  \"fleets\": []\n}", "comments"),
            (r#"{"fleets":[{"name":"C:\work"}]}"#, "backslash"),
            (r#"{"fleets":[{"name":"a" "count":2}]}"#, "comma"),
        ];
        for (text, words) in cases {
            let message = Config::from_json(text).unwrap_err().to_string();
            assert!(message.contains(words), "{text}: {message}");
            assert!(message.contains(" at line "), "{text}: {message}");
            for tell in [
                "u32",
                "i32",
                "EOF",
                "invalid type",
                "invalid value",
                "struct",
                "must be a string",
                "floating point",
                "integer `",
                "string \"",
            ] {
                assert!(!message.contains(tell), "{text}: {message}");
            }
        }
    }

    #[test]
    fn a_path_pasted_with_single_backslashes_is_refused_whatever_comes_after_them() {
        let read = |path: &str| {
            Config::from_json(&format!(
                r#"{{"fleets":[{{"name":"agents","directory":"{path}"}}]}}"#
            ))
        };
        for path in [
            r"C:\\src\\app",
            r"C:\\temp\\new",
            "C:/temp/new",
            r"C:\\src\\Zürich",
        ] {
            assert!(read(path).is_ok(), "{path}");
        }
        // The first is no JSON, the others are, with a tab or the like inside.
        for path in [
            r"C:\src\app",
            r"C:\temp",
            r"C:\repos\trading",
            r"D:\bot",
            r"C:\new\front",
        ] {
            let message = read(path).unwrap_err().to_string();
            assert!(
                message.contains("a backslash must be written twice"),
                "{message}"
            );
        }
        let backlog = r#"{"fleets":[{"name":"a","backlog":"C:\temp\\TASKS.md"}]}"#;
        let account = if cfg!(windows) {
            r#"{"accounts":{"work":{"claude":"C:\\Users\\me\new"}}}"#
        } else {
            r#"{"accounts":{"work":{"claude":"/home/me\new"}}}"#
        };
        for (text, place) in [
            (backlog, "fleet `a`: `backlog`"),
            (account, "account `work`: `claude`"),
        ] {
            let message = Config::from_json(text).unwrap_err().to_string();
            assert!(message.starts_with(place), "{message}");
        }
    }

    #[test]
    fn a_single_backslash_is_refused_with_its_line() {
        let text = concat!(
            "{\r\n  \"fleets\": [\r\n",
            r#"    { "name": "a", "directory": "C:\\work" },"#,
            "\r\n    {\r\n      \"name\": \"b\",\r\n",
            r#"      "directory": "C:\temp""#,
            "\r\n    }\r\n  ]\r\n}"
        );
        assert_eq!(
            Config::from_json(text).unwrap_err().to_string(),
            r#"fleet `b`: `directory` has a single backslash on line 6, but a backslash must be written twice, as in "C:\\work""#
        );
        let command = "{\"fleets\":[\n{\"name\":\"a\",\n\"command\":\n\"C:\\tools\\\\new.bat\"}]}";
        let message = Config::from_json(command).unwrap_err().to_string();
        assert!(
            message.starts_with("fleet `a`: `command` has a single backslash on line 4"),
            "{message}"
        );
    }

    #[test]
    fn a_command_with_a_path_pasted_with_single_backslashes_is_refused() {
        let read = |command: &str| {
            Config::from_json(&format!(
                r#"{{"fleets":[{{"name":"agents","command":"{command}"}}]}}"#
            ))
        };
        for command in [
            r"C:\tools\new.bat",
            r"& 'C:\tools\new.bat'",
            r"claude --add-dir D:\bot",
            r"claude --add-dir=c:\new\front",
        ] {
            let message = read(command).unwrap_err().to_string();
            assert!(
                message.starts_with("fleet `agents`: `command`"),
                "{message}"
            );
        }
        for command in [
            r"C:\\tools\\new.bat",
            "C:/tools/new.bat",
            r"cd web\nclaude",
            r"D:\ncd bot\nclaude",
            r"D:\r\ncd bot\r\nclaude",
            r"claude\t--continue",
            r"claude 'Do this:\n1. test'",
            r"$env:\tX",
            r"claude agent-{n}",
        ] {
            assert!(read(command).is_ok(), "{command}");
        }
    }

    #[test]
    fn every_whole_number_type_has_its_own_range() {
        let cases: [(&str, i128, i128); 10] = [
            ("u8", 0, 255),
            ("u16", 0, 65_535),
            ("u32", 0, 4_294_967_295),
            ("u64", 0, 18_446_744_073_709_551_615),
            ("usize", 0, 18_446_744_073_709_551_615),
            ("i8", -128, 127),
            ("i16", -32_768, 32_767),
            ("i32", -2_147_483_648, 2_147_483_647),
            ("i64", -9_223_372_036_854_775_808, 9_223_372_036_854_775_807),
            (
                "isize",
                -9_223_372_036_854_775_808,
                9_223_372_036_854_775_807,
            ),
        ];
        for (want, low, high) in cases {
            assert_eq!(whole_range(want), Some((low, high)), "{want}");
        }
        assert_eq!(whole_range("f64"), None);
    }

    #[test]
    fn a_read_error_keeps_the_words_without_the_error_number() {
        let e = std::io::Error::from_raw_os_error(2);
        let reason = io_reason(&e);
        assert!(!reason.is_empty(), "{e}");
        assert!(e.to_string().starts_with(&reason), "{e}: {reason}");
        assert!(!reason.contains("os error"), "{reason}");
        let other = std::io::Error::other("the share is offline");
        assert_eq!(io_reason(&other), "the share is offline");
    }

    #[test]
    fn a_failure_names_what_failed_and_why_without_the_error_number() {
        let e = std::io::Error::from_raw_os_error(2);
        let said = failed("could not remove C:\\x", &e);
        assert!(said.starts_with("could not remove C:\\x: "), "{said}");
        assert!(!said.contains("os error"), "{said}");
    }

    #[test]
    fn a_chain_of_errors_drops_the_error_number_of_the_io_error_in_it() {
        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("could not remove the data folder")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let outer = Outer(std::io::Error::from_raw_os_error(2));
        let said = reason_chain(&outer);
        assert!(
            said.starts_with("could not remove the data folder: "),
            "{said}"
        );
        assert!(!said.contains("os error"), "{said}");
    }

    #[test]
    fn a_number_out_of_range_names_the_range() {
        let cases = [
            (
                r#"{"fleets":[{"name":"a","count":5000000000}]}"#,
                "expected a whole number from 0 to 4294967295, not 5000000000",
            ),
            (
                r#"{"accounts":{"me":{"warn":300}}}"#,
                "expected a whole number from 0 to 255, not 300",
            ),
            (
                r#"{"border":{"width":3000000000}}"#,
                "expected a whole number from -2147483648 to 2147483647, not 3000000000",
            ),
            (
                r#"{"fleets":[{"name":"a","count":"four"}]}"#,
                "expected a whole number from 0, not \"four\"",
            ),
        ];
        for (text, words) in cases {
            let message = Config::from_json(text).unwrap_err().to_string();
            assert!(message.contains(words), "{text}: {message}");
        }
    }

    #[test]
    fn a_misspelt_choice_says_so_in_plain_words() {
        let cases = [
            (
                r#"{"border":{"palette":"catpuccin"}}"#,
                "unknown value `catpuccin`, expected `catppuccin` or `colorblind`",
            ),
            (
                r#"{"accounts":{"me":{"stop_at":[{"share":90,"window":"five_hours"}]}}}"#,
                "unknown value `five_hours`, expected `five_hour` or `seven_day`",
            ),
        ];
        for (text, words) in cases {
            let message = Config::from_json(text).unwrap_err().to_string();
            assert!(message.contains(words), "{text}: {message}");
            assert!(!message.contains("variant"), "{text}: {message}");
        }
    }

    #[test]
    fn an_unclosed_quote_names_its_own_line() {
        for text in [
            "{\n  \"fleets\": [{ \"name\": \"a\" }],\n  \"sound\": \"yes\n}",
            "{\r\n  \"fleets\": [{ \"name\": \"a\" }],\r\n  \"sound\": \"yes\r\n}",
        ] {
            let message = Config::from_json(text).unwrap_err().to_string();
            assert!(
                message.contains(r#"a closing " is missing"#),
                "{text:?}: {message}"
            );
            assert!(message.contains(" line 3"), "{text:?}: {message}");
            assert!(!message.contains("line 4"), "{text:?}: {message}");
        }
    }

    #[test]
    fn rejects_duplicate_fleet_names_ignoring_case() {
        let e = Config::from_json(
            r#"{"fleets":[{"name":"a","hotkey":null},{"name":"A","hotkey":null}]}"#,
        );
        assert_eq!(e, Err(ConfigError::DuplicateFleet("A".into())));
    }

    #[test]
    fn rejects_counts_out_of_range() {
        for count in [0, 17] {
            let text = format!(r#"{{"fleets":[{{"name":"a","count":{count}}}]}}"#);
            assert!(matches!(
                Config::from_json(&text),
                Err(ConfigError::Count { .. })
            ));
        }
    }

    #[test]
    fn a_fleet_takes_up_to_16_terminals() {
        let text = r#"{"fleets":[{"name":"a","count":16}]}"#;
        assert_eq!(Config::from_json(text).unwrap().fleets[0].count, 16);
    }

    #[test]
    fn rejects_a_hotkey_bound_twice_in_any_spelling() {
        let text = r#"{"hotkeys":{"snap":"alt + ctrl + enter"}}"#;
        assert_eq!(
            Config::from_json(text),
            Err(ConfigError::DuplicateHotkey {
                key: "ctrl + alt + return".into(),
                first: "`snap` under hotkeys".into(),
                second: "fleet `agents`".into(),
            })
        );
    }

    #[test]
    fn a_hotkey_bound_twice_names_both_keys() {
        let e = Config::from_json(r#"{"fleets":[{"name":"a"},{"name":"b"}]}"#).unwrap_err();
        assert_eq!(
            e.to_string(),
            "`ctrl + alt + return` is bound twice, by fleet `a` and fleet `b`"
        );
        let e = Config::from_json(r#"{"hotkeys":{"snap":"ctrl + alt + n"}}"#).unwrap_err();
        assert_eq!(
            e.to_string(),
            "`ctrl + alt + n` is bound twice, by `next_waiting` under hotkeys and `snap` under hotkeys"
        );
        let e = Config::from_json(r#"{"hotkeys":{"close":"ctrl + alt + backspace"}}"#).unwrap_err();
        assert_eq!(
            e.to_string(),
            "`ctrl + alt + backspace` is bound twice, by `snap` under hotkeys and `close` under hotkeys"
        );
    }

    #[test]
    fn rejects_a_hotkey_that_does_not_parse() {
        let e = Config::from_json(r#"{"hotkeys":{"snap":"ctrl + banana"}}"#).unwrap_err();
        assert!(matches!(e, ConfigError::Hotkey { .. }), "{e}");
    }

    #[test]
    fn the_close_key_is_on_f4_until_turned_off() {
        let key = Config::default().hotkeys.close.unwrap().parse().unwrap();
        assert_eq!(key.to_string(), "ctrl + alt + f4");
        let c = Config::from_json(r#"{"hotkeys":{"close":null}}"#).unwrap();
        assert_eq!(c.hotkeys.close, None);
    }

    #[test]
    fn colours_parse_with_or_without_the_hash_and_print_canonically() {
        assert_eq!(
            "#FFBBDF".parse::<Colour>().unwrap(),
            Colour::new(0xff, 0xbb, 0xdf)
        );
        assert_eq!("ffbbdf".parse::<Colour>().unwrap().to_hex(), "#ffbbdf");
        for bad in ["#fff", "#gggggg", "#ffbbdf00", "#ffbbd\u{e9}"] {
            assert!(bad.parse::<Colour>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_colour_takes_hex_digits_only_as_the_schema_does() {
        for bad in ["#+f+0+0", "+fffff", "ff+fff", "#-f-0-0", "# fffff"] {
            assert!(bad.parse::<Colour>().is_err(), "{bad}");
            let json = format!(r#"{{"border":{{"colours":{{"waiting":"{bad}"}}}}}}"#);
            assert!(Config::from_json(&json).is_err(), "{bad}");
        }
    }

    #[test]
    fn monitor_picks_round_trip() {
        for s in [
            "portrait",
            "landscape",
            "primary",
            "secondary",
            "cursor",
            r"\\.\DISPLAY2",
        ] {
            let pick: MonitorPick = s.parse().unwrap();
            assert_eq!(pick.to_string(), s);
        }
        assert_eq!("Mouse".parse::<MonitorPick>().unwrap(), MonitorPick::Cursor);
    }

    #[test]
    fn a_misspelt_monitor_is_an_error_not_the_primary_monitor() {
        for text in ["sideways", "Wide", "DISPLAY2"] {
            let json = format!(r#"{{"fleets":[{{"name":"a","monitor":"{text}"}}]}}"#);
            assert_eq!(
                Config::from_json(&json),
                Err(ConfigError::Monitor {
                    name: "a".into(),
                    text: text.into()
                }),
                "{text}"
            );
        }
        for text in ["Portrait", "mouse", r"\\\\.\\DISPLAY2", r"\\\\.\\display2"] {
            let json = format!(r#"{{"fleets":[{{"name":"a","monitor":"{text}"}}]}}"#);
            assert!(Config::from_json(&json).is_ok(), "{text}");
        }
    }

    fn area_of(area: &str) -> Result<Area, ConfigError> {
        let json = format!(r#"{{"fleets":[{{"name":"a","area":{area}}}]}}"#);
        Config::from_json(&json).map(|c| c.fleets[0].area)
    }

    fn part(x: f64, y: f64, width: f64, height: f64) -> Area {
        Area::Part(Part {
            x,
            y,
            width,
            height,
        })
    }

    #[test]
    fn a_fleet_fills_its_whole_monitor_unless_told_otherwise() {
        let c = Config::from_json(r#"{"fleets":[{"name":"a"}]}"#).unwrap();
        assert_eq!(c.fleets[0].area, Area::Full);
        assert_eq!(Fleet::default().area, Area::Full);
    }

    #[test]
    fn every_area_name_parses_in_any_case() {
        for (text, area) in [
            ("full", Area::Full),
            ("left", Area::Left),
            ("Right", Area::Right),
            ("TOP", Area::Top),
            ("bottom", Area::Bottom),
        ] {
            assert_eq!(area_of(&format!(r#""{text}""#)), Ok(area), "{text}");
        }
    }

    #[test]
    fn an_area_of_fractions_parses_whole_numbers_too() {
        assert_eq!(
            area_of(r#"{ "x": 0.5, "y": 0, "width": 0.5, "height": 1 }"#),
            Ok(part(0.5, 0.0, 0.5, 1.0))
        );
    }

    #[test]
    fn areas_round_trip_as_written() {
        for (area, text) in [
            (Area::Full, r#""full""#),
            (Area::Left, r#""left""#),
            (Area::Right, r#""right""#),
            (Area::Top, r#""top""#),
            (Area::Bottom, r#""bottom""#),
            (
                part(0.25, 0.0, 0.5, 1.0),
                r#"{"x":0.25,"y":0.0,"width":0.5,"height":1.0}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&area).unwrap(), text);
            assert_eq!(area_of(text), Ok(area), "{text}");
        }
    }

    #[test]
    fn the_halves_are_the_fractions_they_name() {
        assert_eq!(
            Area::Full.part(),
            Part {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0
            }
        );
        assert_eq!(
            Area::Left.part(),
            Part {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 1.0
            }
        );
        assert_eq!(
            Area::Right.part(),
            Part {
                x: 0.5,
                y: 0.0,
                width: 0.5,
                height: 1.0
            }
        );
        assert_eq!(
            Area::Top.part(),
            Part {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 0.5
            }
        );
        assert_eq!(
            Area::Bottom.part(),
            Part {
                x: 0.0,
                y: 0.5,
                width: 1.0,
                height: 0.5
            }
        );
    }

    #[test]
    fn a_misspelt_area_name_is_an_error_that_names_it() {
        for text in ["middle", "half", "sideways", "", "left half"] {
            let e = area_of(&format!(r#""{text}""#)).unwrap_err();
            let ConfigError::Parse(message) = &e else {
                panic!("{text}: {e}");
            };
            assert!(
                message.contains(&format!("`{text}` is not an area")),
                "{message}"
            );
        }
    }

    #[test]
    fn an_area_of_the_wrong_shape_is_an_error() {
        for text in [
            r#"{ "x": 0.5, "y": 0, "width": 0.5 }"#,
            r#"{ "x": 0.5, "y": 0, "width": 0.5, "height": 1, "z": 0 }"#,
            r#"{ "x": "half", "y": 0, "width": 0.5, "height": 1 }"#,
            "0.5",
            "true",
            "[0.5, 0, 0.5, 1]",
            "null",
        ] {
            assert!(
                matches!(area_of(text), Err(ConfigError::Parse(_))),
                "{text}"
            );
        }
    }

    #[test]
    fn an_area_of_the_wrong_type_says_what_an_area_is() {
        let e = area_of("5").unwrap_err();
        assert!(
            e.to_string().contains(
                "expected full, left, right, top, bottom, or an object with x, y, width and height"
            ),
            "{e}"
        );
    }

    #[test]
    fn an_area_covers_its_part_of_the_work_area() {
        let work = Rect::new(100, 0, 300, 50);
        assert_eq!(Area::Full.within(work), work);
        assert_eq!(Area::Right.within(work), Rect::new(200, 0, 300, 50));
        assert_eq!(
            part(0.25, 0.2, 0.5, 0.6).within(work),
            Rect::new(150, 10, 250, 40)
        );
    }

    #[test]
    fn an_area_off_its_monitor_is_an_error_that_names_the_fleet() {
        for (text, says) in [
            (
                r#"{ "x": -0.1, "y": 0, "width": 0.5, "height": 1 }"#,
                "0 to 1",
            ),
            (
                r#"{ "x": 0, "y": 1.5, "width": 0.5, "height": 0.5 }"#,
                "0 to 1",
            ),
            (r#"{ "x": 0, "y": 0, "width": 2, "height": 1 }"#, "0 to 1"),
            (r#"{ "x": 0, "y": 0, "width": 1, "height": -1 }"#, "0 to 1"),
            (
                r#"{ "x": 0, "y": 0, "width": 0, "height": 1 }"#,
                "more than 0",
            ),
            (
                r#"{ "x": 0, "y": 0, "width": 1, "height": 0 }"#,
                "more than 0",
            ),
            (
                r#"{ "x": 0.6, "y": 0, "width": 0.5, "height": 1 }"#,
                "right edge",
            ),
            (
                r#"{ "x": 0, "y": 0.5, "width": 1, "height": 0.75 }"#,
                "bottom edge",
            ),
        ] {
            let e = area_of(text).unwrap_err();
            assert!(
                matches!(&e, ConfigError::Area { name, reason } if name == "a" && reason.contains(says)),
                "{text}: {e}"
            );
            assert!(e.to_string().starts_with("fleet `a`: area "), "{e}");
        }
    }

    #[test]
    fn an_area_may_end_on_the_far_edges() {
        for text in [
            r#"{ "x": 0, "y": 0, "width": 1, "height": 1 }"#,
            r#"{ "x": 0.7, "y": 0.3, "width": 0.3, "height": 0.7 }"#,
            r#"{ "x": 0.6667, "y": 0, "width": 0.3333, "height": 1 }"#,
            r#"{ "x": 0.1, "y": 0.2, "width": 0.9, "height": 0.8 }"#,
            r#"{ "x": 0.999, "y": 0.999, "width": 0.001, "height": 0.001 }"#,
        ] {
            assert!(area_of(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn an_edge_one_slack_past_the_monitor_still_ends_on_it() {
        let edge = 1.0 + Part::SLACK;
        let across = Part {
            x: edge - 0.5,
            y: 0.0,
            width: 0.5,
            height: 1.0,
        };
        assert_eq!(across.x + across.width, edge);
        assert_eq!(across.problem(), None);
        let down = Part {
            x: 0.0,
            y: edge - 0.5,
            width: 1.0,
            height: 0.5,
        };
        assert_eq!(down.y + down.height, edge);
        assert_eq!(down.problem(), None);
    }

    #[test]
    fn the_schema_takes_every_area_name_the_loader_takes() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let area = &schema["$defs"]["Area"]["anyOf"];
        assert_eq!(area[0]["enum"], serde_json::json!(AREA_WORDS));
        let pattern = area[1]["pattern"].as_str().unwrap();
        for text in ["full", "Left", "RIGHT", "Top", "bottom"] {
            assert!(
                area_of(&format!(r#""{text}""#)).is_ok(),
                "the loader takes {text}"
            );
            assert!(matches_any_case(pattern, text), "the schema takes {text}");
        }
        for text in ["middle", "fulls", "half", "lefts"] {
            assert!(!matches_any_case(pattern, text), "{text}");
            assert!(text.parse::<Area>().is_err(), "{text}");
        }
        let object = &area[2];
        assert_eq!(
            object["required"],
            serde_json::json!(["x", "y", "width", "height"])
        );
        assert_eq!(object["additionalProperties"], false);
        assert_eq!(
            schema["$defs"]["Fleet"]["properties"]["area"]["default"],
            "full"
        );
    }

    #[test]
    fn a_fleet_opens_others_with_it_by_name_in_any_case() {
        let c = Config::from_json(
            r#"{"fleets":[{"name":"lead","with":["CREW"]},{"name":"crew","hotkey":null}]}"#,
        )
        .unwrap();
        assert_eq!(c.fleets[0].with, ["CREW"]);
        assert!(c.fleets[1].with.is_empty());
        let text = serde_json::to_string(&c.fleets[1]).unwrap();
        assert!(!text.contains("with"), "{text}");
    }

    #[test]
    fn a_fleet_cannot_open_itself_or_one_that_is_not_there() {
        for (with, reason) in [("Lead", "itself"), ("crow", "not a fleet in the file")] {
            let json = format!(
                r#"{{"fleets":[{{"name":"lead","with":["{with}"]}},{{"name":"crew","hotkey":null}}]}}"#
            );
            assert_eq!(
                Config::from_json(&json),
                Err(ConfigError::With {
                    name: "lead".into(),
                    other: with.into(),
                    reason
                })
            );
        }
        let e = Config::from_json(r#"{"fleets":[{"name":"lead","with":["crow"]}]}"#).unwrap_err();
        assert_eq!(
            e.to_string(),
            "fleet `lead` opens `crow` with it, which is not a fleet in the file"
        );
    }

    #[test]
    fn a_priority_is_one_of_three_words() {
        for p in [Priority::Idle, Priority::BelowNormal, Priority::Normal] {
            assert_eq!(p.name().parse::<Priority>(), Ok(p));
            let text = format!(r#"{{"fleets":[{{"name":"a","priority":"{}"}}]}}"#, p.name());
            assert_eq!(
                Config::from_json(&text).unwrap().fleets[0].priority,
                Some(p)
            );
        }
        assert_eq!("IDLE".parse::<Priority>(), Ok(Priority::Idle));
        let any_case = Config::from_json(r#"{"fleets":[{"name":"a","priority":"Below-Normal"}]}"#);
        assert_eq!(
            any_case.unwrap().fleets[0].priority,
            Some(Priority::BelowNormal)
        );
        assert_eq!(
            Config::from_json(r#"{"fleets":[{"name":"a","priority":"idle","command":null}]}"#),
            Err(ConfigError::PriorityWithoutCommand("a".into()))
        );
        assert_eq!(
            Config::from_json(r#"{"fleets":[{"name":"a","resume":true,"command":null}]}"#),
            Err(ConfigError::ResumeWithoutCommand("a".into()))
        );
        assert!(
            Config::from_json(r#"{"fleets":[{"name":"a","resume":true}]}"#)
                .unwrap()
                .fleets[0]
                .resume
        );
        assert!("low".parse::<Priority>().is_err());
        assert!(matches!(
            Config::from_json(r#"{"fleets":[{"name":"a","priority":"low"}]}"#),
            Err(ConfigError::Parse(_))
        ));
        assert_eq!(Fleet::default().priority, None);
    }

    #[test]
    fn the_schema_takes_every_priority_the_loader_takes() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let priority = schema["$defs"]["Priority"]["anyOf"].as_array().unwrap();
        let pattern = priority.iter().find_map(|s| s["pattern"].as_str()).unwrap();
        for text in ["idle", "IDLE", "Below-Normal", "Normal"] {
            assert!(text.parse::<Priority>().is_ok(), "the loader takes {text}");
            assert!(matches_any_case(pattern, text), "the schema takes {text}");
        }
        for text in ["low", "below normal", "belownormal", "idles"] {
            assert!(text.parse::<Priority>().is_err(), "{text}");
            assert!(!matches_any_case(pattern, text), "{text}");
        }
    }

    #[test]
    fn the_schema_says_what_each_priority_means() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let named: Vec<(&str, &str)> = schema["$defs"]["Priority"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| Some((s["const"].as_str()?, s["description"].as_str()?)))
            .collect();
        assert_eq!(
            named,
            [
                (
                    "idle",
                    "Only when nothing else wants the processor, as a build should run\nwhile someone plays or listens to music."
                ),
                ("below-normal", "Below other programs."),
                ("normal", "As any other program."),
            ]
        );
    }

    #[test]
    fn every_state_has_its_own_width() {
        let b = Border::default();
        let widths: Vec<_> = AgentState::ALL.iter().map(|&s| b.width_for(s)).collect();
        assert_eq!(
            widths,
            vec![2, 4, 6, 8],
            "done, working, failed, waiting at width 4"
        );
        let flat = Border {
            state_widths: false,
            ..Border::default()
        };
        assert!(AgentState::ALL.iter().all(|&s| flat.width_for(s) == 4));
        for width in 1..=64 {
            let b = Border {
                width,
                ..Border::default()
            };
            let widths: Vec<_> = AgentState::ALL.iter().map(|&s| b.width_for(s)).collect();
            assert!(widths[0] >= 1, "width {width}: {widths:?}");
            assert!(
                widths.windows(2).all(|w| w[0] < w[1]),
                "width {width}: {widths:?}"
            );
        }
        let b = Border {
            width: 1,
            ..Border::default()
        };
        let widths: Vec<_> = AgentState::ALL.iter().map(|&s| b.width_for(s)).collect();
        assert_eq!(widths, vec![1, 2, 3, 4], "a thin border keeps four widths");
    }

    #[test]
    fn a_width_of_0_draws_as_1() {
        for state_widths in [false, true] {
            let zero = Border {
                width: 0,
                state_widths,
                ..Border::default()
            };
            let one = Border { width: 1, ..zero };
            for &s in &AgentState::ALL {
                assert_eq!(zero.width_for(s), one.width_for(s), "{s:?}, {state_widths}");
            }
        }
    }

    #[test]
    fn palettes_keep_four_distinct_colours_and_your_own_win() {
        for p in [Palette::Catppuccin, Palette::Colorblind] {
            let c = p.colours();
            let all = [c.working, c.waiting, c.done, c.failed];
            for (i, a) in all.iter().enumerate() {
                assert!(all[i + 1..].iter().all(|b| b != a), "{p:?}");
            }
        }
        let c = Config::from_json(r#"{"border":{"palette":"colorblind"}}"#).unwrap();
        assert_eq!(c.border.colours().waiting.to_hex(), "#e69f00");
        let own = Config::from_json(
            r##"{"border":{"palette":"colorblind","colours":{"waiting":"#ffffff"}}}"##,
        )
        .unwrap();
        assert_eq!(own.border.colours().waiting.to_hex(), "#ffffff");
        // The states left out keep the colour-blind palette.
        assert_eq!(own.border.colours().working.to_hex(), "#56b4e9");
        assert_eq!(own.border.colours().done.to_hex(), "#009e73");
        assert_eq!(own.border.colours().failed.to_hex(), "#d55e00");
        let text = serde_json::to_string(&own).unwrap();
        assert_eq!(Config::from_json(&text).unwrap(), own);
    }

    #[test]
    fn negative_gaps_and_absurd_borders_are_rejected() {
        assert!(Config::from_json(r#"{"gaps":{"outer":-1,"inner":0}}"#).is_err());
        assert!(Config::from_json(r#"{"border":{"width":100}}"#).is_err());
        assert!(Config::from_json(r#"{"border":{"offset":3000}}"#).is_err());
        assert!(Config::from_json(r#"{"border":{"offset":-65}}"#).is_err());
        assert!(Config::from_json(r#"{"border":{"offset":-8}}"#).is_ok());
        assert!(Config::from_json(r#"{"gaps":{"outer":2147483647,"inner":0}}"#).is_err());
    }

    #[test]
    fn size_limits_include_their_ends() {
        for text in [
            r#"{"border":{"offset":64}}"#,
            r#"{"border":{"offset":-64}}"#,
            r#"{"gaps":{"outer":1000,"inner":1000}}"#,
            r#"{"border":{"width":0}}"#,
            r#"{"border":{"width":1}}"#,
            r#"{"border":{"width":64}}"#,
        ] {
            assert!(Config::from_json(text).is_ok(), "{text}");
        }
        for text in [
            r#"{"border":{"offset":65}}"#,
            r#"{"border":{"offset":-65}}"#,
            r#"{"gaps":{"outer":1001,"inner":0}}"#,
            r#"{"gaps":{"outer":0,"inner":1001}}"#,
            r#"{"border":{"width":-1}}"#,
            r#"{"border":{"width":65}}"#,
        ] {
            assert!(
                matches!(Config::from_json(text), Err(ConfigError::Size(_))),
                "{text}"
            );
        }
    }

    #[test]
    fn a_fleet_named_only_spaces_has_no_name() {
        assert_eq!(
            Config::from_json(r#"{"fleets":[{"name":"  "}]}"#),
            Err(ConfigError::UnnamedFleet)
        );
    }

    #[test]
    fn the_default_config_serialises_and_reads_back_identical() {
        let text = serde_json::to_string(&Config::default()).unwrap();
        assert_eq!(Config::from_json(&text).unwrap(), Config::default());
    }

    // Windows only: account folders are C:\ paths, not absolute off Windows.
    #[cfg(windows)]
    #[test]
    fn a_fleet_signs_in_with_the_account_it_names() {
        let c = Config::from_json(
            r#"{"accounts":{"Work":{"claude":"C:\\Users\\me\\.claude-work"}},
                "fleets":[{"name":"crew","account":"work"},{"name":"home","hotkey":"ctrl + alt + h"}]}"#,
        )
        .unwrap();
        let work = c.account_of(&c.fleets[0]).unwrap();
        assert_eq!(
            work.variables(),
            vec![("CLAUDE_CONFIG_DIR", Path::new(r"C:\Users\me\.claude-work"))]
        );
        assert!(c.account_of(&c.fleets[1]).is_none());
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(Config::from_json(&text).unwrap(), c);
        let plain = serde_json::to_string(&Config::default()).unwrap();
        assert!(!plain.contains("account"), "{plain}");
    }

    #[test]
    fn an_account_names_both_folders_in_a_fixed_order() {
        let a = Account {
            codex: Some(PathBuf::from(r"D:\codex")),
            claude: Some(PathBuf::from(r"D:\claude")),
            warn: None,
            stop_at: Vec::new(),
        };
        let names: Vec<_> = a.variables().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["CLAUDE_CONFIG_DIR", "CODEX_HOME"]);
    }

    #[test]
    fn a_fleet_naming_a_missing_account_is_rejected() {
        assert_eq!(
            Config::from_json(r#"{"fleets":[{"name":"crew","account":"work"}]}"#),
            Err(ConfigError::UnknownAccount {
                name: "crew".into(),
                account: "work".into()
            })
        );
    }

    #[test]
    fn an_account_name_written_twice_is_refused_not_read_as_the_last() {
        let (a, b) = if cfg!(windows) {
            (r"C:\\a", r"C:\\b")
        } else {
            ("/a", "/b")
        };
        let once = format!(
            r#"{{"accounts":{{"work":{{"claude":"{a}","warn":80}},"home":{{"claude":"{b}"}}}}}}"#
        );
        assert!(Config::from_json(&once).is_ok());
        let twice = format!(
            r#"{{"accounts":{{"work":{{"claude":"{a}","warn":80}},"work":{{"claude":"{b}"}}}}}}"#
        );
        let got = Config::from_json(&twice);
        assert!(
            matches!(&got, Err(e) if e.to_string().contains("account `work`: two accounts have this name at line 1")),
            "{got:?}"
        );
    }

    // Windows only: C:\ paths and case-insensitive folders are Windows rules.
    #[cfg(windows)]
    #[test]
    fn accounts_need_a_name_a_folder_and_full_paths() {
        for (text, name) in [
            (r#"{"accounts":{"work":{}}}"#, "work"),
            (r#"{"accounts":{" ":{"claude":"C:\\a"}}}"#, " "),
            (r#"{"accounts":{"work":{"claude":".claude-work"}}}"#, "work"),
            (r#"{"accounts":{"work":{"codex":"codex"}}}"#, "work"),
            (
                r#"{"accounts":{"Work":{"claude":"C:\\a"},"work":{"claude":"C:\\b"}}}"#,
                "work",
            ),
            (
                r#"{"accounts":{"a":{"claude":"C:\\x"},"b":{"claude":"c:\\X\\"}}}"#,
                "b",
            ),
        ] {
            assert!(
                matches!(Config::from_json(text), Err(ConfigError::Account { name: n, .. }) if n == name),
                "{text}"
            );
        }
        assert!(
            Config::from_json(r#"{"accounts":{"work":{"claude":"C:\\a","shell":"x"}}}"#).is_err()
        );
        for warn in ["0", "101"] {
            let text = format!(r#"{{"accounts":{{"work":{{"claude":"C:\\a","warn":{warn}}}}}}}"#);
            assert!(
                matches!(Config::from_json(&text), Err(ConfigError::Account { reason, .. }) if reason.contains("warn")),
                "{text}"
            );
        }
    }

    // Windows only: folder names ignore case only on Windows.
    #[cfg(windows)]
    #[test]
    fn an_account_is_found_by_its_folder_in_any_case() {
        let c = Config::from_json(
            r#"{"accounts":{"work":{"claude":"C:\\Users\\Me\\.claude-work","warn":77},
                "codex-only":{"codex":"C:\\Users\\Me\\.claude"}}}"#,
        )
        .unwrap();
        let (name, work) = c
            .account_in(Path::new(r"c:\users\me\.CLAUDE-WORK\"))
            .unwrap();
        assert_eq!((name, work.warn), ("work", Some(77)));
        // Only Claude Code's folder counts: the status line is Claude Code's.
        assert!(c.account_in(Path::new(r"C:\Users\Me\.claude")).is_none());
    }

    #[test]
    fn the_schema_is_valid_json_naming_every_top_level_key() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        for key in ["gaps", "border", "hotkeys", "fleets", "accounts"] {
            assert!(schema["properties"][key].is_object(), "{key}");
        }
    }

    #[test]
    fn the_schema_bounds_each_number_as_the_loader_does() {
        let schema: serde_json::Value = serde_json::from_str(&Config::schema()).unwrap();
        let bounds = |def: &str, key: &str| {
            let p = &schema["$defs"][def]["properties"][key];
            (p["minimum"].as_i64(), p["maximum"].as_i64())
        };
        assert_eq!(
            bounds("Fleet", "count"),
            (Some(1), Some(i64::from(MAX_FLEET)))
        );
        assert_eq!(bounds("Account", "warn"), (Some(1), Some(100)));
        assert_eq!(bounds("StopAt", "share"), (Some(1), Some(100)));
        assert_eq!(bounds("StopAt", "last_minutes"), (Some(1), Some(10_080)));
        assert_eq!(bounds("Gaps", "outer"), (Some(0), Some(1000)));
        assert_eq!(bounds("Gaps", "inner"), (Some(0), Some(1000)));
        assert_eq!(bounds("Border", "width"), (Some(0), Some(64)));
        assert_eq!(bounds("Border", "offset"), (Some(-64), Some(64)));
        let fleet = |key: &str, n: i64| {
            Config::from_json(&format!(r#"{{"fleets":[{{"name":"a","{key}":{n}}}]}}"#)).is_ok()
        };
        assert!(
            !fleet("count", 0) && fleet("count", 1) && fleet("count", 16) && !fleet("count", 17)
        );
        let top = |key: &str, inner: &str| {
            Config::from_json(&format!(r#"{{"{key}":{{{inner}}}}}"#)).is_ok()
        };
        assert!(top("gaps", r#""outer":0,"inner":1000"#) && !top("gaps", r#""outer":-1"#));
        assert!(!top("gaps", r#""inner":1001"#));
        assert!(
            top("border", r#""width":0,"offset":-64"#)
                && top("border", r#""width":64,"offset":64"#)
        );
        assert!(!top("border", r#""width":65"#) && !top("border", r#""offset":-65"#));
    }

    // Windows only, as the tests that call it: off Windows it is never used.
    #[cfg(windows)]
    fn rules(json: &str) -> Result<Config, ConfigError> {
        Config::from_json(&format!(
            r#"{{"accounts":{{"work":{{"claude":"C:\\w","stop_at":{json}}}}}}}"#
        ))
    }

    // Windows only: its fixtures name C:\ account folders.
    #[cfg(windows)]
    #[test]
    fn stop_rules_parse_and_bad_ones_name_their_problem() {
        let c = rules(
            r#"[{"share":90,"window":"five_hour","last_minutes":60},{"share":75,"days":"mon-fri","hours":"9-17"},{"share":95}]"#,
        )
        .unwrap();
        let stop = &c.account("work").unwrap().stop_at;
        assert_eq!(stop.len(), 3);
        assert_eq!(stop[0].window, Some(LimitWindow::FiveHour));
        for (json, says) in [
            (r#"[{"share":0}]"#, "1 to 100"),
            (r#"[{"share":101}]"#, "1 to 100"),
            (r#"[{"share":50,"days":"mon-fry"}]"#, "`fry`"),
            (r#"[{"share":50,"hours":"8"}]"#, "such as 8-18"),
            (r#"[{"share":50,"hours":"8-25"}]"#, "such as 8-18"),
            (r#"[{"share":50,"hours":"0-24"}]"#, "no time at all"),
            (r#"[{"share":50,"last_minutes":0}]"#, "a week"),
        ] {
            let e = rules(json).unwrap_err().to_string();
            assert!(e.contains(says), "{json}: {e}");
        }
        assert!(rules(r#"[{"share":50,"day":"mon"}]"#).is_err());
    }

    #[test]
    fn a_stop_rule_takes_both_ends_of_its_ranges() {
        let rule = |json: &str| serde_json::from_str::<StopAt>(json).unwrap().problem();
        assert_eq!(rule(r#"{"share":100,"last_minutes":10080}"#), None);
        assert_eq!(rule(r#"{"share":1,"last_minutes":1}"#), None);
    }

    #[test]
    fn day_names_are_taken_in_any_case() {
        let rule = |json: &str| serde_json::from_str::<StopAt>(json).unwrap();
        let weekend = rule(r#"{"share":50,"days":"Sat-SUN"}"#);
        assert_eq!(weekend.problem(), None);
        let five = LimitWindow::FiveHour;
        assert!(weekend.holds(five, 1_000_000 + 7200, at(6, 10)));
        assert!(!weekend.holds(five, 1_000_000 + 7200, at(4, 10)));
    }

    #[test]
    fn a_warning_takes_a_share_of_100() {
        let folder = if cfg!(windows) { r"C:\\a" } else { "/a" };
        let text = format!(r#"{{"accounts":{{"work":{{"claude":"{folder}","warn":100}}}}}}"#);
        assert_eq!(
            Config::from_json(&text).unwrap().accounts["work"].warn,
            Some(100)
        );
    }

    #[test]
    fn hours_take_digits_only() {
        for text in ["+8-18", "8-+18", "+8-+18", " +8 - 18"] {
            let e = hour_span(text).unwrap_err();
            assert_eq!(
                e,
                format!("hours: `{text}` is not two hours 0 to 24, such as 8-18")
            );
        }
        assert_eq!(hour_span("8 - 18"), Ok((8, 18)));
        assert_eq!(hour_span(" 22-6 "), Ok((22, 6)));
    }

    #[test]
    fn hours_that_start_where_they_end_are_no_time() {
        for text in ["8-8", "0-24", "24-0"] {
            assert_eq!(
                hour_span(text),
                Err(format!(
                    "hours: `{text}` is no time at all; leave hours out for all day"
                ))
            );
        }
        assert_eq!(hour_span("24-8"), Ok((0, 8)));
    }

    fn at(weekday: u8, hour: u16) -> LocalTime {
        LocalTime {
            now: 1_000_000,
            weekday,
            minute: hour * 60 + 30,
        }
    }

    #[test]
    fn a_rule_holds_on_its_days_in_its_hours_and_for_its_window() {
        let rule = |json: &str| serde_json::from_str::<StopAt>(json).unwrap();
        let work = rule(r#"{"share":75,"window":"five_hour","days":"mon-fri","hours":"9-17"}"#);
        let five = LimitWindow::FiveHour;
        let reset = 1_000_000 + 7200;
        assert!(work.holds(five, reset, at(0, 9)));
        assert!(!work.holds(five, reset, at(0, 8)));
        assert!(work.holds(five, reset, at(4, 16)));
        assert!(!work.holds(five, reset, at(4, 17)));
        assert!(!work.holds(five, reset, at(5, 10)));
        assert!(!work.holds(LimitWindow::SevenDay, reset, at(0, 10)));
        let night = rule(r#"{"share":50,"days":"sat,sun","hours":"22-6"}"#);
        assert!(night.holds(five, reset, at(6, 22)));
        assert!(night.holds(five, reset, at(6, 23)));
        assert!(night.holds(five, reset, at(5, 5)));
        assert!(!night.holds(five, reset, at(5, 6)));
        let round = rule(r#"{"share":50,"days":"fri-mon"}"#);
        assert!(round.holds(five, reset, at(6, 1)) && round.holds(five, reset, at(0, 1)));
        assert!(!round.holds(five, reset, at(1, 1)));
    }

    #[test]
    fn a_last_minutes_rule_holds_only_that_close_to_the_reset() {
        let rule: StopAt = serde_json::from_str(r#"{"share":90,"last_minutes":60}"#).unwrap();
        let w = LimitWindow::FiveHour;
        assert!(rule.holds(w, 1_000_000 + 3600, at(0, 9)));
        assert!(!rule.holds(w, 1_000_000 + 3601, at(0, 9)));
        assert!(!rule.holds(w, 1_000_000, at(0, 9)), "a reset window");
    }

    // Windows only: C:\ paths are not absolute off Windows.
    #[cfg(windows)]
    #[test]
    fn a_backlog_is_a_full_path() {
        let c =
            Config::from_json(r#"{"fleets":[{"name":"crew","backlog":"C:\\work\\BACKLOG.md"}]}"#)
                .unwrap();
        assert_eq!(
            c.fleets[0].backlog.as_deref(),
            Some(Path::new(r"C:\work\BACKLOG.md"))
        );
        assert!(matches!(
            Config::from_json(r#"{"fleets":[{"name":"crew","backlog":"BACKLOG.md"}]}"#),
            Err(ConfigError::Backlog(name)) if name == "crew"
        ));
    }
}
