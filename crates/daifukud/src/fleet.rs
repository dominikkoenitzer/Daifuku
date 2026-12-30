//! Opening fleets and keeping their terminals in their cells.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use daifuku_core::Rect;
use daifuku_core::config::{Area, Config, Fleet, MonitorPick};
use daifuku_core::grid::{Grid, Shape};
use daifuku_core::monitor::{MonitorInfo, pick};
use daifuku_core::peer::{Cell, Spawn, resume_command};
use daifuku_win::process::Proc;
use daifuku_win::terminal::{self, Launch, WINDOW_CLASS};
use daifuku_win::{monitor, window};

pub use daifuku_core::config::SHOW_TIMEOUT;

/// A fleet that is open.
#[derive(Debug, Clone)]
pub struct OpenFleet {
    /// The config's name for it.
    pub name: String,
    /// The monitor it opened on, as picked then.
    pub monitor: String,
    /// One slot per cell, in cell order: the terminal in it, or `None` when
    /// that terminal was closed. A slot keeps its place, so a terminal that is
    /// opened again lands in the cell, and gets the `{n}`, of the one it
    /// replaces, while every other terminal stays where it is.
    pub slots: Vec<Option<u64>>,
    /// The folder each terminal this daemon opened for the fleet started
    /// in, by its window: the one its agent's sessions belong to.
    pub folders: Vec<(u64, PathBuf)>,
}

impl OpenFleet {
    /// A fleet with no terminals yet.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            monitor: String::new(),
            slots: Vec::new(),
            folders: Vec::new(),
        }
    }

    /// Empties the slots whose windows no longer exist or stopped being
    /// terminals (a handle reused by some other window).
    pub fn prune(&mut self) {
        for slot in &mut self.slots {
            if slot.is_some_and(|w| !(window::exists(w) && window::class(w) == WINDOW_CLASS)) {
                *slot = None;
            }
        }
    }

    /// The terminals that are open, in cell order.
    pub fn windows(&self) -> impl Iterator<Item = u64> + '_ {
        self.slots.iter().flatten().copied()
    }

    /// Forgets a window that was destroyed.
    pub fn forget(&mut self, w: u64) {
        for slot in &mut self.slots {
            if *slot == Some(w) {
                *slot = None;
            }
        }
    }
}

/// What the daemon does on the desktop to open fleets and peers, so its
/// tests can stand in for Windows Terminal and its windows.
pub trait Desk {
    /// Opens a fleet, as [`open`] does.
    fn open(
        &mut self,
        fleet: &Fleet,
        config: &Config,
        open_fleets: &[String],
        record: &mut OpenFleet,
        elevated: bool,
        kept: &[usize],
    ) -> anyhow::Result<String>;

    /// Where a peer goes, as [`spot`] finds it.
    ///
    /// # Errors
    ///
    /// When there is no monitor.
    fn spot(
        &mut self,
        base: &Fleet,
        config: &Config,
        open_fleets: &[String],
        spawn: &Spawn,
        beside: bool,
        record: &mut OpenFleet,
    ) -> anyhow::Result<Option<Spot>>;

    /// Puts an open fleet's terminals back in their cells, as [`snap`] does
    /// without restoring them.
    fn snap(
        &mut self,
        fleet: &Fleet,
        config: &Config,
        open_fleets: &[String],
        record: &mut OpenFleet,
    ) -> anyhow::Result<()>;

    /// Opens one peer, as [`spawn`] does.
    fn spawn(
        &mut self,
        base: &Fleet,
        config: &Config,
        spawn: &Spawn,
        elevated: bool,
        taken: &[u64],
        spot: &Spot,
    ) -> anyhow::Result<u64>;

    /// Brings window `w` to the front, as [`window::focus`] does.
    fn focus(&mut self, w: u64) -> bool;

    /// Sets the marker that keeps window managers off terminal `w` when
    /// `on`, as [`window::mark`] does, and takes it off otherwise.
    fn mark(&mut self, w: u64, on: bool);

    /// Whether process `pid` runs in the terminal that is window `w`, `None`
    /// when that cannot be told.
    fn runs_in(&self, pid: u32, w: u64) -> Option<bool>;

    /// Whether process `pid` is known to run in the terminal that is window
    /// `w`.
    fn holds(&self, pid: u32, w: u64) -> bool {
        self.runs_in(pid, w) == Some(true)
    }

    /// Every terminal window there is.
    fn terminals(&self) -> Vec<u64>;

    /// The shells Windows Terminal runs, each with its process mark.
    fn shells(&self) -> Vec<(u32, String)>;

    /// The shells in terminal `w` that are not of `chain`, each with when it
    /// started: see [`crate::daemon::other_shells`].
    fn other_shells(&self, w: u64, chain: &[(u32, u64)]) -> Vec<(Proc, u64)>;
}

/// Why a terminal that was started is not one yet: its window did not show
/// in time, and still may.
#[derive(Debug)]
pub struct Late;

impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "Windows Terminal did not show the terminal in time; close it if it shows up late",
        )
    }
}

impl std::error::Error for Late {}

/// Why a fleet that was opened has no terminal: the first one started did not
/// show in time, and still may.
#[derive(Debug)]
pub struct NoneShown(String);

impl std::fmt::Display for NoneShown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoneShown {}

/// The real desktop.
pub struct Live;

impl Desk for Live {
    fn open(
        &mut self,
        fleet: &Fleet,
        config: &Config,
        open_fleets: &[String],
        record: &mut OpenFleet,
        elevated: bool,
        kept: &[usize],
    ) -> anyhow::Result<String> {
        open(fleet, config, open_fleets, record, elevated, kept)
    }

    fn spot(
        &mut self,
        base: &Fleet,
        config: &Config,
        open_fleets: &[String],
        spawn: &Spawn,
        beside: bool,
        record: &mut OpenFleet,
    ) -> anyhow::Result<Option<Spot>> {
        spot(base, config, open_fleets, spawn, beside, record)
    }

    fn snap(
        &mut self,
        fleet: &Fleet,
        config: &Config,
        open_fleets: &[String],
        record: &mut OpenFleet,
    ) -> anyhow::Result<()> {
        snap(fleet, config, open_fleets, record, false)
    }

    fn spawn(
        &mut self,
        base: &Fleet,
        config: &Config,
        spawn: &Spawn,
        elevated: bool,
        taken: &[u64],
        spot: &Spot,
    ) -> anyhow::Result<u64> {
        self::spawn(base, config, spawn, elevated, taken, spot)
    }

    fn focus(&mut self, w: u64) -> bool {
        window::focus(w)
    }

    fn mark(&mut self, w: u64, on: bool) {
        if on && !window::mark(w) {
            tracing::warn!(window = w, "could not mark the terminal");
        } else if !on {
            window::unmark(w);
        }
    }

    fn runs_in(&self, pid: u32, w: u64) -> Option<bool> {
        crate::daemon::in_terminal(pid, w)
    }

    fn terminals(&self) -> Vec<u64> {
        terminals().into_iter().collect()
    }

    fn other_shells(&self, w: u64, chain: &[(u32, u64)]) -> Vec<(Proc, u64)> {
        use daifuku_win::process;
        let all = process::snapshot();
        let here = |pid| self.runs_in(pid, w);
        crate::daemon::other_shells(&all, process::started, chain, window::pid(w), here)
    }

    fn shells(&self) -> Vec<(u32, String)> {
        use daifuku_win::{clock, process};
        crate::daemon::shells_in(&process::snapshot())
            .into_iter()
            .filter_map(|pid| {
                let at = process::started(pid)?;
                let mark = daifuku_core::saved::process_mark(pid, at, clock::boot_id());
                Some((pid, mark))
            })
            .collect()
    }
}

/// Where a fleet's cells are right now, with the monitor recomputed so a fleet
/// follows a monitor that was unplugged and plugged back.
///
/// `stay_on` is the monitor the fleet is on, when it is already open. A fleet
/// that opens where the cursor is stays on that monitor afterwards: snapping
/// it back must not carry it to wherever the cursor happens to be now.
fn cells(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    stay_on: Option<&str>,
) -> anyhow::Result<(MonitorInfo, Vec<Rect>)> {
    plan(
        fleet,
        config,
        open_fleets,
        stay_on,
        &monitor::monitors(),
        monitor::cursor(),
    )
    .ok_or_else(|| anyhow!("no monitor"))
}

/// Where a fleet's cells are on `monitors` with the cursor at `cursor`, as
/// [`cells`] works them out.
fn plan(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    stay_on: Option<&str>,
    monitors: &[MonitorInfo],
    cursor: (i32, i32),
) -> Option<(MonitorInfo, Vec<Rect>)> {
    let m = pick(monitors, &home_pick(&fleet.monitor, stay_on), cursor)?.clone();
    let (before, total, shape) = shared_grid(fleet, config, open_fleets);
    let cells = Grid::plan(total, fleet.area.within(m.work), config.gaps, shape)
        .into_iter()
        .skip(before as usize)
        .take(fleet.count as usize)
        .collect();
    Some((m, cells))
}

/// The grid `fleet` shares with every other fleet of `config` that is open,
/// named in `open_fleets`, and [`shares_grid`] with it, so they tile it
/// together instead of each filling all of it on top of the others: how many
/// of its cells come before `fleet`'s, how many there are, and its shape.
/// The fleets take their cells in config order, each all of its count, so a
/// terminal closed in an open fleet keeps its cell. A fleet open alone fills
/// the grid it would have to itself, so the others are snapped again when
/// one opens or closes.
fn shared_grid(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
) -> (u32, u32, Option<Shape>) {
    let alone = (0, fleet.count, fleet.shape);
    if !shares_grid(fleet, fleet, config) {
        return alone;
    }
    let is_open = |f: &Fleet| open_fleets.iter().any(|n| n.eq_ignore_ascii_case(&f.name));
    let mut before = 0;
    let mut total = 0;
    let mut shape = None;
    for f in config
        .fleets
        .iter()
        .filter(|f| shares_grid(f, fleet, config) && (*f == fleet || is_open(f)))
    {
        if f == fleet {
            before = total;
        }
        total += f.count;
        shape = shape.or(f.shape);
    }
    (before, total, shape)
}

/// Whether fleets `a` and `b` of `config` go on the same monitor and fill
/// the same area of it, and so share a grid while both are open. A fleet
/// that goes where the cursor is shares with none, as where the others'
/// cursor was is not known, and neither does one that is not in the config
/// as it stands, such as the one-terminal fleet a peer is placed by.
pub fn shares_grid(a: &Fleet, b: &Fleet, config: &Config) -> bool {
    a.monitor != MonitorPick::Cursor
        && a.monitor == b.monitor
        && a.area == b.area
        && config.fleets.contains(a)
        && config.fleets.contains(b)
}

/// Whether the monitors going from `before` to `now` moved an open fleet's
/// cells, or changed the scale of the monitor they are on, which makes
/// Windows resize its terminals. A change anywhere else, such as a taskbar
/// coming back on another monitor, leaves the fleet as it is.
pub fn moved(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &OpenFleet,
    before: &[MonitorInfo],
    now: &[MonitorInfo],
    cursor: (i32, i32),
) -> bool {
    let on = |monitors: &[MonitorInfo]| {
        plan(
            fleet,
            config,
            open_fleets,
            Some(&record.monitor),
            monitors,
            cursor,
        )
        .map(|(m, cells)| (m.dpi, cells))
    };
    on(before) != on(now)
}

/// The monitor to look for: a fleet that opened where the cursor was stays on
/// `stay_on`, the monitor it is on; any other goes where its config says.
fn home_pick(choice: &MonitorPick, stay_on: Option<&str>) -> MonitorPick {
    match (choice, stay_on) {
        (MonitorPick::Cursor, Some(device)) if !device.is_empty() => {
            MonitorPick::Device(device.to_owned())
        }
        (choice, _) => choice.clone(),
    }
}

/// Every Windows Terminal window on the desktop right now.
fn terminals() -> BTreeSet<u64> {
    window::top_level()
        .into_iter()
        .filter(|&w| window::class(w) == WINDOW_CLASS)
        .collect()
}

/// Opens `fleet`, or brings back the one that is open: missing terminals are
/// opened again, and all of them go back to their cells.
///
/// Nothing starts in the cells in `kept`, counted from 0, which wait for a
/// session of their own.
///
/// `record` is the fleet's record, empty when it is not open yet. It holds
/// every terminal opened so far even when this fails part way, so none is
/// lost. Returns a line for the person who asked.
pub fn open(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &mut OpenFleet,
    elevated: bool,
    kept: &[usize],
) -> anyhow::Result<String> {
    record.prune();
    // Terminals past a lowered count are let go first, so they do not keep
    // the fleet on their monitor.
    record
        .slots
        .truncate(usize::try_from(fleet.count).unwrap_or(usize::MAX));
    let stay_on = record.windows().next().map(|_| record.monitor.clone());
    let (m, cells) = cells(fleet, config, open_fleets, stay_on.as_deref())?;
    settle(fleet, record, &m, cells.len());
    let (kept, empty): (Vec<usize>, Vec<usize>) = (0..cells.len())
        .filter(|&i| record.slots[i].is_none())
        .partition(|i| kept.contains(i));

    if !empty.is_empty() {
        if fleet.admin && !elevated {
            return Err(needs_elevation(fleet));
        }
        let wt = terminal::find().context(NO_TERMINAL)?;
        // One terminal at a time, each waited for and put in its own cell:
        // Windows Terminal shows windows in no promised order, so opening them
        // all at once could give a terminal the cell, and the `{n}`, meant
        // for another.
        for &slot in &empty {
            let n = slot + 1;
            let folder = directory(fleet, n, as_user(fleet, elevated));
            let launch = Launch {
                directory: Some(folder.clone()),
                profile: fleet.profile.clone(),
                command: fleet
                    .command
                    .as_ref()
                    .map(|c| c.replace("{n}", &n.to_string())),
                title: Some(format!("{} {}", fleet.name, n)),
                clean: fleet.no_profile,
                group: group_for(fleet.priority)?,
                environment: environment(fleet, config),
            };
            match start_one(&wt, &launch, fleet.admin, elevated, record)? {
                Some(w) => {
                    record.slots[slot] = Some(w);
                    let slots = &record.slots;
                    record.folders.retain(|(w, _)| slots.contains(&Some(*w)));
                    record.folders.push((w, folder));
                    window::place(w, cells[slot]);
                }
                None => break,
            }
        }
    }

    place_all(record, &cells, true);
    let said = outcome(
        &fleet.name,
        &m.device,
        cells.len() - kept.len(),
        !empty.is_empty(),
        record.windows().count(),
    )?;
    let numbers = empty.iter().map(|slot| slot + 1);
    Ok(
        match missing_folder(fleet, numbers, as_user(fleet, elevated)) {
            Some(missing) => format!("{said}; {missing}"),
            None => said,
        },
    )
}

/// What to say when a folder `fleet` asks for is not there for one of its
/// terminals `numbers`, which then started where [`directory`] says.
fn missing_folder(
    fleet: &Fleet,
    mut numbers: impl Iterator<Item = usize>,
    as_user: bool,
) -> Option<String> {
    let folder = fleet.directory.as_ref()?;
    let n = numbers.find(|&n| !folder_exists(&numbered(folder, n), as_user))?;
    Some(format!(
        "there is no folder {}, so {} {n} started in {}",
        numbered(folder, n).display(),
        fleet.name,
        directory(fleet, n, as_user).display()
    ))
}

/// Why nothing opens without Windows Terminal, and how to get it.
const NO_TERMINAL: &str = "Windows Terminal is not installed, and every fleet opens in it: get it with `winget install Microsoft.WindowsTerminal` or from the Microsoft Store";

/// Why administrator fleet `fleet` cannot open from a daemon with the user's
/// own rights, and the two ways out.
fn needs_elevation(fleet: &Fleet) -> anyhow::Error {
    anyhow!(
        "fleet `{}` opens administrator terminals, and this daemon runs with your own rights. Either set \"admin\": false for the fleet, or set \"elevated\": true at the top of the config and {}",
        fleet.name,
        daifuku_core::config::TWO_INSTALLS
    )
}

/// Starts one terminal for `launch`, as administrator when `admin` is set
/// and as the desktop user otherwise, and waits for its window: a new one
/// that is in none of `record`'s slots.
fn start_one(
    wt: &Path,
    launch: &Launch,
    admin: bool,
    elevated: bool,
    record: &OpenFleet,
) -> anyhow::Result<Option<u64>> {
    let before = terminals();
    // A plain shell without variables runs in no group, whatever was asked.
    let grouped =
        launch.group.is_some() && (launch.command.is_some() || !launch.environment.is_empty());
    let shells = grouped.then(|| crate::daemon::shells_in(&daifuku_win::process::snapshot()));
    let r = if admin || !elevated {
        terminal::open(wt, launch)
    } else {
        terminal::open_unelevated(wt, launch)
    };
    r.with_context(|| format!("could not start Windows Terminal at {}", wt.display()))?;
    // The launch above runs at the daemon's level for an administrator
    // terminal and as the desktop user otherwise, which is elevated too when
    // UAC is turned off.
    let expect = if admin || !elevated {
        elevated
    } else {
        daifuku_win::process::shell_is_elevated().unwrap_or(false)
    };
    Ok(wait_for_new(&before, record, expect, shells))
}

/// Opens one peer as `spawn` asks, from the fleet `base`: its command,
/// profile and administrator setting. `taken` are the terminals Daifuku
/// already knows, none of which can be the new one. `spot` is where it goes,
/// as [`spot`] found it: in a cell, it is numbered as that cell's terminal
/// of the fleet. Returns its window.
pub fn spawn(
    base: &Fleet,
    config: &Config,
    spawn: &Spawn,
    elevated: bool,
    taken: &[u64],
    spot: &Spot,
) -> anyhow::Result<u64> {
    if base.admin && !elevated {
        return Err(needs_elevation(base));
    }
    let cell = match *spot {
        Spot::Cell { slot, .. } => Some(slot),
        Spot::Area { .. } | Spot::Loose => None,
    };
    let n = cell.map_or(1, |slot| slot + 1);
    let command = base
        .command
        .as_ref()
        .map(|c| c.replace("{n}", &n.to_string()));
    let command = match (command, &spawn.resume) {
        (Some(c), Some(id)) => Some(resume_command(&c, id)),
        (None, Some(_)) => {
            return Err(anyhow!(
                "fleet `{}` opens a plain shell, which has no session to resume",
                base.name
            ));
        }
        (c, None) => c,
    };
    let launch = Launch {
        directory: Some(spawn.directory.clone()),
        profile: base.profile.clone(),
        command,
        title: spawn
            .label
            .clone()
            .or_else(|| cell.map(|_| format!("{} {n}", base.name))),
        clean: base.no_profile,
        group: group_for(spawn.priority.or(base.priority))?,
        environment: environment(base, config),
    };
    let wt = terminal::find().context(NO_TERMINAL)?;
    let mut known = OpenFleet::new("");
    known.slots = taken.iter().copied().map(Some).collect();
    let w = start_one(&wt, &launch, base.admin, elevated, &known)?.ok_or(Late)?;
    if let Spot::Cell { rect, .. } | Spot::Area { rect, .. } = *spot {
        window::place(w, rect);
    }
    Ok(w)
}

/// Where a spawned peer goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    /// A cell of its fleet's grid: the slot it takes and where that is.
    Cell { slot: usize, rect: Rect },
    /// An area of a monitor, outside the grid.
    Area {
        device: String,
        area: Area,
        rect: Rect,
    },
    /// Where Windows Terminal opens it.
    Loose,
}

/// Where a peer `spawn` asks for goes, from fleet `base`, whose record is
/// `record`, empty when the fleet is not open. `beside` is set for a peer
/// that asks for a cell and opens beside the grid when every cell is taken,
/// rather than not at all. `None` when it asks for a cell and none is free.
/// A peer that takes a cell gets its slot in `record`.
///
/// # Errors
///
/// When there is no monitor.
pub fn spot(
    base: &Fleet,
    config: &Config,
    open_fleets: &[String],
    spawn: &Spawn,
    beside: bool,
    record: &mut OpenFleet,
) -> anyhow::Result<Option<Spot>> {
    record.prune();
    spot_on(
        base,
        config,
        open_fleets,
        spawn,
        beside,
        record,
        &monitor::monitors(),
        monitor::cursor(),
    )
}

/// [`spot`] on `monitors` with the cursor at `cursor`, for a record whose
/// closed terminals are pruned already.
#[allow(clippy::too_many_arguments)]
pub fn spot_on(
    base: &Fleet,
    config: &Config,
    open_fleets: &[String],
    spawn: &Spawn,
    beside: bool,
    record: &mut OpenFleet,
    monitors: &[MonitorInfo],
    cursor: (i32, i32),
) -> anyhow::Result<Option<Spot>> {
    let open = record.windows().next().is_some();
    let cell = spawn
        .cell
        .or_else(|| (open && !spawn.placed()).then_some(Cell::Free));
    if let Some(cell) = cell {
        match plan_cell(base, config, open_fleets, record, cell, monitors, cursor)? {
            Some((slot, rect)) => return Ok(Some(Spot::Cell { slot, rect })),
            None if spawn.cell.is_some() && !beside => return Ok(None),
            None => {}
        }
    }
    let Some(fleet) = placement(base, spawn, !config.fleets.is_empty()) else {
        return Ok(Some(Spot::Loose));
    };
    let stay_on = (open && spawn.monitor.is_none()).then_some(record.monitor.as_str());
    let (m, cells) = plan(&fleet, config, open_fleets, stay_on, monitors, cursor)
        .ok_or_else(|| anyhow!("no monitor"))?;
    let Some(&rect) = cells.first() else {
        return Ok(Some(Spot::Loose));
    };
    Ok(Some(Spot::Area {
        device: m.device,
        area: fleet.area,
        rect,
    }))
}

/// The slot of `slots` a peer that asks for `cell` takes: the one it names
/// when that is free, else the first one free; `None` when all are taken.
fn free_slot(slots: &[Option<u64>], cell: Cell) -> Option<usize> {
    let named = cell
        .number()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| n.checked_sub(1))
        .filter(|&i| slots.get(i).is_some_and(Option::is_none));
    named.or_else(|| slots.iter().position(Option::is_none))
}

/// A cell of `fleet`'s grid for a peer that asks for `cell`, in `record`,
/// the fleet's record, empty when the fleet is not open: its slot and where
/// it is, or `None` when every cell has a terminal in it. The record is
/// brought in line with the fleet's terminals, count and monitor first, as
/// opening the fleet would. Its closed terminals are pruned already.
///
/// # Errors
///
/// When there is no monitor.
fn plan_cell(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &mut OpenFleet,
    cell: Cell,
    monitors: &[MonitorInfo],
    cursor: (i32, i32),
) -> anyhow::Result<Option<(usize, Rect)>> {
    record
        .slots
        .truncate(usize::try_from(fleet.count).unwrap_or(usize::MAX));
    let stay_on = record.windows().next().map(|_| record.monitor.clone());
    let (m, cells) = plan(
        fleet,
        config,
        open_fleets,
        stay_on.as_deref(),
        monitors,
        cursor,
    )
    .ok_or_else(|| anyhow!("no monitor"))?;
    settle(fleet, record, &m, cells.len());
    Ok(free_slot(&record.slots, cell).map(|slot| (slot, cells[slot])))
}

/// Puts terminal `w`, a peer that was in cell `cell` of `fleet`, counted
/// from 1, back in that cell of `record`, the fleet's record, empty when the
/// daemon did not take the fleet back. Only while the cell is still in the
/// grid and free: the terminal is there already, so a snap or a close then
/// treats it as one of the fleet's. Says whether it went back.
///
/// # Errors
///
/// When there is no monitor.
pub fn rejoin(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &mut OpenFleet,
    w: u64,
    cell: u32,
) -> anyhow::Result<bool> {
    record.prune();
    rejoin_on(
        fleet,
        config,
        open_fleets,
        record,
        w,
        cell,
        &monitor::monitors(),
        monitor::cursor(),
    )
}

/// [`rejoin`] on `monitors` with the cursor at `cursor`, for a record whose
/// closed terminals are pruned already.
#[allow(clippy::too_many_arguments)]
fn rejoin_on(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &mut OpenFleet,
    w: u64,
    cell: u32,
    monitors: &[MonitorInfo],
    cursor: (i32, i32),
) -> anyhow::Result<bool> {
    let own = usize::try_from(cell).ok().and_then(|n| n.checked_sub(1));
    match plan_cell(
        fleet,
        config,
        open_fleets,
        record,
        Cell::At(cell),
        monitors,
        cursor,
    )? {
        Some((slot, _)) if Some(slot) == own => {
            record.slots[slot] = Some(w);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// What a peer that asked for a cell of fleet `name`, whose `cells` all have
/// a terminal in them, is told.
pub fn no_free_cell(name: &str, cells: usize) -> String {
    format!(
        "every cell of fleet `{name}` has a terminal in it ({}); close one, or spawn without --cell",
        terminals_count(cells)
    )
}

/// The `daifuku.exe` a terminal at `priority` runs its shell in, next to
/// this daemon, so an installed daemon only ever starts an installed binary.
/// `None` for no priority.
fn group_for(
    priority: Option<daifuku_core::config::Priority>,
) -> anyhow::Result<Option<(PathBuf, daifuku_core::config::Priority)>> {
    let Some(priority) = priority else {
        return Ok(None);
    };
    let exe = std::env::current_exe()
        .ok()
        .map(|d| d.with_file_name("daifuku.exe"))
        .filter(|e| e.is_file())
        .ok_or_else(|| {
            anyhow!("a terminal with a priority runs in daifuku.exe, and there is none next to the daemon")
        })?;
    Ok(Some((exe, priority)))
}

/// The variables that point a fleet's agents at its account, so a terminal
/// started again for it, or for a peer it spawns, signs in the same way.
fn environment(fleet: &Fleet, config: &Config) -> Vec<(String, String)> {
    config
        .account_of(fleet)
        .map(|a| {
            a.variables()
                .into_iter()
                .map(|(name, folder)| (name.to_owned(), folder.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// A fleet of one with the monitor and area a peer asked for: the base
/// fleet's monitor when it named only an area, the whole monitor when it
/// named only a monitor, and the base fleet's monitor and area when it named
/// neither. `None` when it named neither and the config has no fleet, so it
/// stays where Windows Terminal opens it.
fn placement(base: &Fleet, spawn: &Spawn, has_fleet: bool) -> Option<Fleet> {
    let area = match (&spawn.monitor, spawn.area) {
        (_, Some(area)) => area,
        (Some(_), None) => Area::Full,
        (None, None) if has_fleet => base.area,
        (None, None) => return None,
    };
    Some(Fleet {
        count: 1,
        monitor: spawn
            .monitor
            .clone()
            .unwrap_or_else(|| base.monitor.clone()),
        area,
        shape: None,
        ..base.clone()
    })
}

/// What opening fleet `name` with `cells` cells on `device` says, with
/// `open` of its terminals open now and whether any had to be `started`.
/// No terminal at all is a failure, so a key that opened nothing says so.
/// A terminal that shows after its wait is not the fleet's, and opening the
/// fleet again would start another in its place: the message says so.
fn outcome(
    name: &str,
    device: &str,
    cells: usize,
    started: bool,
    open: usize,
) -> anyhow::Result<String> {
    const LATE: &str = "close any that show up late, they are not part of the fleet";
    if !started {
        return Ok(format!("brought back {name} ({})", terminals_count(open)));
    }
    if open == 0 {
        return Err(NoneShown(format!(
            "Windows Terminal did not show a terminal for {name} in time; {LATE}"
        ))
        .into());
    }
    if open < cells {
        return Ok(format!(
            "opened {open} of {} for {name}: Windows Terminal did not show the rest in time; {LATE}",
            terminals_count(cells)
        ));
    }
    Ok(format!(
        "opened {name} ({} on {device})",
        terminals_count(open)
    ))
}

/// Brings a record in line with where its fleet is now.
///
/// The config's count may have changed since the fleet opened: slots past it
/// are let go (their terminals stay open, unmanaged), missing ones added. A
/// fleet that opened where the cursor was keeps that monitor as its home
/// while it is gone, so it returns there when the monitor comes back.
fn settle(fleet: &Fleet, record: &mut OpenFleet, m: &MonitorInfo, count: usize) {
    let home_gone = fleet.monitor == MonitorPick::Cursor
        && record.windows().next().is_some()
        && !record.monitor.is_empty()
        && !record.monitor.eq_ignore_ascii_case(&m.device);
    if !home_gone {
        record.monitor.clone_from(&m.device);
    }
    record.slots.resize(count, None);
}

/// Waits for the terminal window a launch `elevated` or not opens, as
/// [`launched`] tells it, until it takes messages, so it is placed and
/// measured like any other window rather than by a queued move. One that runs
/// its shell in a group is told from a window a person opens meanwhile, by the
/// shells `group` that ran before it: see [`Whose`].
fn wait_for_new(
    before: &BTreeSet<u64>,
    record: &OpenFleet,
    elevated: bool,
    group: Option<Vec<u32>>,
) -> Option<u64> {
    let elevation = |w| daifuku_win::process::is_elevated(window::pid(w));
    let shown = window::is_shown;
    match group {
        None => wait_among(
            terminals,
            before,
            record,
            elevated,
            shown,
            elevation,
            Duration::ZERO,
            |_, _| Whose::Unknown,
        ),
        Some(before_it) => wait_among(
            terminals,
            before,
            record,
            elevated,
            shown,
            elevation,
            PROOF_WAIT,
            whose_since(before_it),
        ),
    }
}

/// How long a new window may stay unproven before it is taken as the one
/// waited for, as every new one is where nothing can be proven.
const PROOF_WAIT: Duration = Duration::from_secs(1);

/// Whose a new terminal window is, as the shells in it say: a launch that runs
/// its shell in a group starts `daifuku.exe` in the window, and no window a
/// person opens does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// The launch's.
    Ours,
    /// Someone else's, or not known while the launch's own shell runs: that
    /// one is asked for its window until it says.
    Other,
    /// Nothing tells, and the launch's own shell does not run yet.
    Unknown,
}

impl Whose {
    /// Told by where each group's shell that came with the launch or after it
    /// runs, in this window or another one, `None` while it does not say, and
    /// by whether another shell does run in this window.
    fn of(groups: &[Option<bool>], other: bool) -> Self {
        if groups.contains(&Some(true)) {
            Self::Ours
        } else if other || !groups.is_empty() {
            Self::Other
        } else {
            Self::Unknown
        }
    }
}

/// The program that runs a terminal's shell in a group.
const GROUP: &str = "daifuku.exe";

/// Asks whose a window is, for a launch when the shells `before` ran. Which
/// window a shell is in takes a helper program to find out, so once it said
/// that is not asked again. The other shells are asked only where no group
/// runs yet after [`PROOF_WAIT`]: old ones too, as in a tab a person dragged
/// out.
fn whose_since(before: Vec<u32>) -> impl FnMut(u64, Duration) -> Whose {
    let mut said: BTreeMap<(u32, u64), bool> = BTreeMap::new();
    move |w, waited| {
        let all = daifuku_win::process::snapshot();
        let mut here = |pid: u32| match said.get(&(pid, w)) {
            Some(&here) => Some(here),
            None => {
                let here = crate::daemon::in_terminal(pid, w)?;
                said.insert((pid, w), here);
                Some(here)
            }
        };
        let (groups, others): (Vec<u32>, Vec<u32>) = crate::daemon::shells_in(&all)
            .into_iter()
            .partition(|pid| !before.contains(pid) && all[pid].name.eq_ignore_ascii_case(GROUP));
        let groups: Vec<Option<bool>> = groups.into_iter().map(&mut here).collect();
        let other = groups.is_empty()
            && waited >= PROOF_WAIT
            && others.into_iter().any(|pid| here(pid) == Some(true));
        Whose::of(&groups, other)
    }
}

/// Of new windows, each with whose it is and how long it has been there, the
/// one to take: the launch's own, else the first that is unproven for
/// `patience`, and never someone else's.
fn ours_of(new: &[(u64, Whose, Duration)], patience: Duration) -> Option<u64> {
    let first =
        |f: &dyn Fn(&(u64, Whose, Duration)) -> bool| new.iter().find(|n| f(n)).map(|&(w, _, _)| w);
    first(&|n| n.1 == Whose::Ours).or_else(|| first(&|n| n.1 == Whose::Unknown && n.2 >= patience))
}

/// [`wait_for_new`] over the windows `list` gives. The window it finds is
/// marked at once, before a window manager can take it.
#[allow(clippy::too_many_arguments)]
fn wait_among(
    list: impl Fn() -> BTreeSet<u64>,
    before: &BTreeSet<u64>,
    record: &OpenFleet,
    elevated: bool,
    shown: impl Fn(u64) -> bool,
    elevation: impl Fn(u64) -> Option<bool>,
    patience: Duration,
    mut whose: impl FnMut(u64, Duration) -> Whose,
) -> Option<u64> {
    let start = Instant::now();
    let mut seen: BTreeMap<u64, Instant> = BTreeMap::new();
    while start.elapsed() < SHOW_TIMEOUT {
        let new: Vec<(u64, Whose, Duration)> = list()
            .into_iter()
            .filter(|&w| launched(w, before, record, elevated, &shown, &elevation))
            .map(|w| {
                let waited = seen.entry(w).or_insert_with(Instant::now).elapsed();
                (w, whose(w, waited), waited)
            })
            .collect();
        if let Some(w) = ours_of(&new, patience) {
            Live.mark(w, true);
            while !window::answers(w) && start.elapsed() < SHOW_TIMEOUT {
                std::thread::sleep(Duration::from_millis(25));
            }
            return Some(w);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

/// Whether terminal window `w` can be the one a launch `elevated` or not
/// just opened: not there before, in none of the fleet's slots, shown, and
/// running as elevated as the launch. A terminal of the other kind that
/// shows meanwhile, such as one a person opens, is not taken for it.
fn launched(
    w: u64,
    before: &BTreeSet<u64>,
    record: &OpenFleet,
    elevated: bool,
    shown: impl Fn(u64) -> bool,
    elevation: impl Fn(u64) -> Option<bool>,
) -> bool {
    !before.contains(&w)
        && !record.slots.contains(&Some(w))
        && shown(w)
        && elevation(w) == Some(elevated)
}

/// Puts every terminal of the fleet in its cell. A minimised or maximised one
/// is restored into it only when `restore` is set, as it is when someone asks
/// for the fleet; otherwise it is left as they put it.
fn place_all(record: &OpenFleet, cells: &[Rect], restore: bool) {
    for (slot, &cell) in record.slots.iter().zip(cells) {
        if let Some(w) = *slot
            && (restore || !(window::is_minimised(w) || window::is_maximised(w)))
            && window::frame(w) != Some(cell)
        {
            window::place(w, cell);
        }
    }
}

/// Puts an open fleet's terminals back in their cells without opening
/// anything. A minimised or maximised terminal is restored into its cell
/// only when `restore` is set.
pub fn snap(
    fleet: &Fleet,
    config: &Config,
    open_fleets: &[String],
    record: &mut OpenFleet,
    restore: bool,
) -> anyhow::Result<()> {
    record.prune();
    record
        .slots
        .truncate(usize::try_from(fleet.count).unwrap_or(usize::MAX));
    let (m, cells) = cells(fleet, config, open_fleets, Some(&record.monitor))?;
    settle(fleet, record, &m, cells.len());
    place_all(record, &cells, restore);
    Ok(())
}

/// `1 terminal`, `4 terminals`.
pub fn terminals_count(n: usize) -> String {
    if n == 1 {
        "1 terminal".to_owned()
    } else {
        format!("{n} terminals")
    }
}

/// The folder a fleet starts in: its configured one, else the user's profile.
///
/// `{n}` in it becomes the terminal's number, so each agent can work in a
/// folder of its own: `C:\src\site-{n}` for one git worktree per agent. A
/// folder that does not exist falls back to the profile folder rather than
/// failing the whole fleet.
///
/// `as_user` is set for a terminal started as the desktop user from an
/// elevated daemon. Drive letters belong to a sign-in, and an elevated
/// process has one of its own, so a `subst` or mapped drive the user's
/// terminal sees may not exist for the daemon: the folder is looked for as
/// the user.
pub fn directory(fleet: &Fleet, n: usize, as_user: bool) -> PathBuf {
    fleet
        .directory
        .as_ref()
        .map(|d| numbered(d, n))
        .filter(|d| folder_exists(d, as_user))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| Path::new(r"C:\").to_path_buf())
}

/// Whether folder `dir` exists, looked for as the desktop user when
/// `as_user` is set, as for a terminal started as the user from an elevated
/// daemon: see [`directory`].
pub fn folder_exists(dir: &Path, as_user: bool) -> bool {
    if as_user {
        daifuku_win::process::as_shell_user(|| dir.is_dir()).unwrap_or_else(|_| dir.is_dir())
    } else {
        dir.is_dir()
    }
}

/// Whether a terminal of `fleet` starts as the desktop user from a daemon
/// that is `elevated`, and so sees the user's drive letters, not the
/// daemon's.
pub const fn as_user(fleet: &Fleet, elevated: bool) -> bool {
    elevated && !fleet.admin
}

/// A path with `{n}` replaced by `n`.
fn numbered(path: &Path, n: usize) -> PathBuf {
    PathBuf::from(path.to_string_lossy().replace("{n}", &n.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fleet_on_an_account_opens_its_terminals_pointed_at_it() {
        let config = Config::from_json(
            r#"{"accounts":{"work":{"claude":"C:\\Users\\me\\.claude-work","codex":"C:\\Users\\me\\.codex-work"}},
                "fleets":[{"name":"crew","account":"Work"},{"name":"home","hotkey":null}]}"#,
        )
        .unwrap();
        assert_eq!(
            environment(&config.fleets[0], &config),
            [
                (
                    "CLAUDE_CONFIG_DIR".to_owned(),
                    r"C:\Users\me\.claude-work".to_owned()
                ),
                (
                    "CODEX_HOME".to_owned(),
                    r"C:\Users\me\.codex-work".to_owned()
                ),
            ]
        );
        assert!(environment(&config.fleets[1], &config).is_empty());
    }

    #[test]
    fn a_numbered_directory_gives_each_terminal_its_own_folder() {
        assert_eq!(
            numbered(Path::new(r"C:\src\site-{n}"), 3),
            PathBuf::from(r"C:\src\site-3")
        );
        assert_eq!(
            numbered(Path::new(r"C:\src\site"), 3),
            PathBuf::from(r"C:\src\site")
        );
    }

    #[test]
    fn the_terminal_a_launch_opened_is_marked_and_no_other() {
        use crate::test_support::OwnWindow;
        let (old, new) = (OwnWindow::new(), OwnWindow::new());
        let found = wait_among(
            || BTreeSet::from([old.0, new.0]),
            &BTreeSet::from([old.0]),
            &OpenFleet::new("crew"),
            false,
            |_| true,
            |_| Some(false),
            Duration::ZERO,
            |_, _| Whose::Unknown,
        );
        assert_eq!(found, Some(new.0));
        assert!(window::is_marked(new.0));
        assert!(!window::is_marked(old.0), "never adopted");
        Live.mark(new.0, false);
        assert!(!window::is_marked(new.0), "released");
    }

    #[test]
    fn a_fleet_that_cannot_open_says_what_to_do() {
        let e = needs_elevation(&Fleet::default()).to_string();
        assert!(e.contains("\"admin\": false"), "{e}");
        assert!(e.contains("`daifuku install` twice"), "{e}");
        assert!(NO_TERMINAL.contains("`winget install Microsoft.WindowsTerminal`"));
    }

    #[test]
    fn opening_no_terminal_at_all_fails() {
        let d = r"\\.\DISPLAY1";
        assert!(outcome("agents", d, 6, true, 0).is_err());
        assert_eq!(
            outcome("agents", d, 6, true, 2).unwrap(),
            "opened 2 of 6 terminals for agents: Windows Terminal did not show the rest in time; close any that show up late, they are not part of the fleet"
        );
        assert_eq!(
            outcome("agents", d, 6, true, 6).unwrap(),
            r"opened agents (6 terminals on \\.\DISPLAY1)"
        );
        assert_eq!(
            outcome("agents", d, 1, false, 1).unwrap(),
            "brought back agents (1 terminal)"
        );
    }

    #[test]
    fn a_window_a_person_opens_meanwhile_is_not_taken_for_the_launch_s() {
        use Whose::{Other, Ours, Unknown};
        let now = Duration::ZERO;
        let later = PROOF_WAIT;
        // Theirs before, after and on both sides of ours.
        for new in [
            vec![(3, Other, later), (4, Ours, now)],
            vec![(4, Ours, now), (5, Other, now)],
            vec![(3, Other, later), (4, Ours, now), (5, Other, now)],
            vec![(3, Unknown, later), (4, Ours, now)],
        ] {
            assert_eq!(ours_of(&new, PROOF_WAIT), Some(4), "{new:?}");
        }
        // Ours is late: theirs is not taken in its place, however long it is
        // there.
        let theirs = [(3, Other, SHOW_TIMEOUT), (5, Other, SHOW_TIMEOUT)];
        assert_eq!(ours_of(&theirs, PROOF_WAIT), None);
        // One that says nothing is taken after a second, and at once where
        // no window can say anything.
        let silent = [(3, Unknown, now)];
        assert_eq!(ours_of(&silent, PROOF_WAIT), None);
        assert_eq!(ours_of(&[(3, Unknown, later)], PROOF_WAIT), Some(3));
        assert_eq!(ours_of(&silent, Duration::ZERO), Some(3));
    }

    #[test]
    fn a_window_is_the_launch_s_when_its_shell_runs_in_a_group() {
        assert_eq!(Whose::of(&[Some(true)], false), Whose::Ours);
        assert_eq!(Whose::of(&[Some(false), Some(true)], true), Whose::Ours);
        // Its shell runs, elsewhere or without a word yet: a window opened
        // through Windows' default terminal never gets a shell to ask.
        assert_eq!(Whose::of(&[Some(false)], false), Whose::Other);
        assert_eq!(Whose::of(&[None], false), Whose::Other);
        // It does not run yet.
        assert_eq!(Whose::of(&[], false), Whose::Unknown);
        assert_eq!(Whose::of(&[], true), Whose::Other, "a tab dragged out");
    }

    #[test]
    fn the_wait_goes_on_past_a_window_that_is_not_the_launch_s() {
        use crate::test_support::OwnWindow;
        let (theirs, ours) = (OwnWindow::new(), OwnWindow::new());
        let rounds = std::cell::Cell::new(0);
        let found = wait_among(
            || {
                rounds.set(rounds.get() + 1);
                let mut all = BTreeSet::from([theirs.0]);
                if rounds.get() > 3 {
                    all.insert(ours.0);
                }
                all
            },
            &BTreeSet::new(),
            &OpenFleet::new("crew"),
            false,
            |_| true,
            |_| Some(false),
            PROOF_WAIT,
            |w, _| {
                if w == ours.0 {
                    Whose::Ours
                } else {
                    Whose::Other
                }
            },
        );
        assert_eq!(found, Some(ours.0));
        assert!(!window::is_marked(theirs.0), "left alone");
        Live.mark(ours.0, false);
    }

    #[test]
    fn only_a_new_shown_terminal_of_the_launch_s_kind_is_taken() {
        let before = BTreeSet::from([1]);
        let r = record("", vec![Some(2), None]);
        let elevated = |w| match w {
            3..=5 => Some(true),
            6 => Some(false),
            _ => None,
        };
        let shown = |w| w != 4;
        let take = |w, admin| launched(w, &before, &r, admin, shown, elevated);
        assert!(take(3, true), "new, shown and elevated");
        assert!(!take(1, true), "there before");
        assert!(!take(2, true), "already in the fleet");
        assert!(!take(4, true), "not shown yet");
        assert!(!take(6, true), "a terminal of the user's own");
        assert!(take(6, false), "the user's, for an unelevated fleet");
        assert!(!take(3, false), "an administrator's");
        assert!(!take(7, false), "one that cannot be asked");
    }

    #[test]
    fn a_closed_terminal_leaves_its_slot_empty_and_the_rest_in_place() {
        let mut record = OpenFleet::new("agents");
        record.slots = vec![Some(1), Some(2), Some(3)];
        record.forget(2);
        assert_eq!(record.slots, vec![Some(1), None, Some(3)]);
        assert_eq!(record.windows().collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn a_missing_numbered_folder_falls_back_instead_of_failing() {
        let fleet = Fleet {
            directory: Some(r"C:\no\such\place-{n}".into()),
            ..Fleet::default()
        };
        assert!(directory(&fleet, 1, false).is_dir());
        assert!(directory(&fleet, 1, true).is_dir());
    }

    #[test]
    fn a_folder_that_is_not_there_is_said_with_where_the_terminal_went() {
        let fleet = Fleet {
            directory: Some(r"C:\no\such\place-{n}".into()),
            ..Fleet::default()
        };
        let said = missing_folder(&fleet, 2..=3, false).unwrap();
        assert!(
            said.starts_with(r"there is no folder C:\no\such\place-2, so agents 2 started in "),
            "{said}"
        );
        assert_eq!(missing_folder(&fleet, 0..0, false), None, "none started");
        let there = Fleet {
            directory: Some(std::env::temp_dir()),
            ..Fleet::default()
        };
        assert_eq!(missing_folder(&there, 1..=2, false), None);
        assert_eq!(missing_folder(&Fleet::default(), 1..=2, false), None);
    }

    #[test]
    fn only_a_terminal_without_administrator_rights_from_an_elevated_daemon_is_the_user_s() {
        let admin = Fleet {
            admin: true,
            ..Fleet::default()
        };
        let user = Fleet {
            admin: false,
            ..Fleet::default()
        };
        assert!(as_user(&user, true));
        assert!(!as_user(&admin, true));
        assert!(!as_user(&user, false));
        assert!(!as_user(&admin, false));
    }

    #[test]
    fn a_folder_is_looked_for_as_the_user_or_as_this_process() {
        let here = std::env::current_dir().unwrap();
        let missing = here.join("no-such-folder-here");
        for as_user in [false, true] {
            assert!(folder_exists(&here, as_user));
            assert!(!folder_exists(&missing, as_user));
        }
        // A drive only the user's sign-in has, as `subst` makes in an
        // ordinary terminal: there for the user, not for this elevated
        // process. Only where both exist, as in an administrator terminal.
        if let Some(drive) = crate::test_support::UserDrive::new(&here) {
            assert!(folder_exists(drive.root(), true), "the user's drive");
            assert!(!folder_exists(drive.root(), false), "seen elevated");
        }
    }

    #[test]
    fn a_folder_the_user_can_see_is_kept_when_looked_for_as_the_user() {
        let here = std::env::current_dir().unwrap();
        let fleet = Fleet {
            directory: Some(here.clone()),
            ..Fleet::default()
        };
        assert_eq!(directory(&fleet, 1, true), here);
        assert_eq!(directory(&fleet, 1, false), here);
    }

    fn on(device: &str) -> MonitorInfo {
        let r = Rect::new(0, 0, 1920, 1080);
        MonitorInfo {
            device: device.to_owned(),
            bounds: r,
            work: r,
            dpi: 96,
            primary: false,
        }
    }

    fn fleet_on(monitor: MonitorPick) -> Fleet {
        Fleet {
            monitor,
            ..Fleet::default()
        }
    }

    fn record(monitor: &str, slots: Vec<Option<u64>>) -> OpenFleet {
        OpenFleet {
            name: "agents".into(),
            monitor: monitor.into(),
            slots,
            folders: Vec::new(),
        }
    }

    #[test]
    fn a_cursor_fleet_keeps_its_home_while_that_monitor_is_gone() {
        let mut r = record(r"\\.\DISPLAY1", vec![Some(1), None]);
        settle(
            &fleet_on(MonitorPick::Cursor),
            &mut r,
            &on(r"\\.\DISPLAY2"),
            2,
        );
        assert_eq!(r.monitor, r"\\.\DISPLAY1");
    }

    #[test]
    fn a_cursor_fleet_with_no_terminals_or_no_home_takes_the_current_monitor() {
        let cursor = fleet_on(MonitorPick::Cursor);
        for mut r in [
            record(r"\\.\DISPLAY1", vec![None, None]),
            record(r"\\.\DISPLAY1", Vec::new()),
            record("", vec![Some(1)]),
        ] {
            settle(&cursor, &mut r, &on(r"\\.\DISPLAY2"), 2);
            assert_eq!(r.monitor, r"\\.\DISPLAY2", "{:?}", r.slots);
        }
    }

    #[test]
    fn a_fleet_on_any_other_monitor_takes_the_current_one() {
        for pick in [
            MonitorPick::Portrait,
            MonitorPick::Primary,
            MonitorPick::Device(r"\\.\DISPLAY1".into()),
        ] {
            let mut r = record(r"\\.\DISPLAY1", vec![Some(1)]);
            settle(&fleet_on(pick.clone()), &mut r, &on(r"\\.\DISPLAY2"), 1);
            assert_eq!(r.monitor, r"\\.\DISPLAY2", "{pick:?}");
        }
    }

    #[test]
    fn a_cursor_fleet_home_matches_its_monitor_whatever_the_case() {
        let mut r = record(r"\\.\display2", vec![Some(1)]);
        settle(
            &fleet_on(MonitorPick::Cursor),
            &mut r,
            &on(r"\\.\DISPLAY2"),
            1,
        );
        assert_eq!(
            r.monitor, r"\\.\DISPLAY2",
            "the same monitor, as spelled now"
        );
    }

    #[test]
    fn a_monitor_change_moves_only_the_fleets_it_touches() {
        let wide = Rect::new(0, 0, 2560, 1440);
        let tall = Rect::new(2560, 0, 3640, 1920);
        let left = |work| MonitorInfo {
            device: r"\\.\DISPLAY1".into(),
            bounds: wide,
            work,
            dpi: 96,
            primary: true,
        };
        let right = |work, dpi| MonitorInfo {
            device: r"\\.\DISPLAY2".into(),
            bounds: tall,
            work,
            dpi,
            primary: false,
        };
        let (left_bar, right_bar) = (Rect::new(0, 0, 2560, 1392), Rect::new(2560, 0, 3640, 1872));
        let both = [left(left_bar), right(right_bar, 96)];
        let config = Config::default();
        let on_right = record(r"\\.\DISPLAY2", vec![Some(1)]);
        let cursor = (100, 100);
        for pick in [
            MonitorPick::Portrait,
            MonitorPick::Cursor,
            MonitorPick::Device(r"\\.\DISPLAY2".into()),
        ] {
            let fleet = fleet_on(pick.clone());
            let moves = |before: &[MonitorInfo], now: &[MonitorInfo]| {
                moved(&fleet, &config, &[], &on_right, before, now, cursor)
            };
            assert!(
                !moves(&both, &[left(wide), right(right_bar, 96)]),
                "{pick:?}: the other monitor's taskbar went"
            );
            assert!(
                moves(&both, &[left(left_bar), right(tall, 96)]),
                "{pick:?}: its own taskbar went"
            );
            assert!(
                moves(&both, &[left(left_bar), right(right_bar, 144)]),
                "{pick:?}: its monitor's scale changed"
            );
            assert!(
                moves(&both, &[left(left_bar)]),
                "{pick:?}: its monitor went"
            );
            assert!(
                moves(&[left(left_bar)], &both),
                "{pick:?}: its monitor came back"
            );
        }
    }

    #[test]
    fn a_fleet_s_cells_fill_only_its_area_of_the_monitor() {
        use daifuku_core::config::Area;
        use daifuku_core::grid::Grid;
        let primary = MonitorInfo {
            device: r"\\.\DISPLAY1".into(),
            bounds: Rect::new(0, 0, 3840, 2160),
            work: Rect::new(0, 0, 3840, 2112),
            dpi: 144,
            primary: true,
        };
        // Turned on its side, left of the primary monitor and higher up.
        let side = MonitorInfo {
            device: r"\\.\DISPLAY2".into(),
            bounds: Rect::new(-1080, -600, 0, 1320),
            work: Rect::new(-1080, -600, 0, 1272),
            dpi: 96,
            primary: false,
        };
        let monitors = [primary.clone(), side.clone()];
        let config = Config::default();
        for (pick, m) in [
            (MonitorPick::Landscape, &primary),
            (MonitorPick::Portrait, &side),
        ] {
            for area in [Area::Full, Area::Right, Area::Bottom] {
                let fleet = Fleet {
                    count: 3,
                    monitor: pick.clone(),
                    area,
                    ..Fleet::default()
                };
                let (on, cells) = plan(&fleet, &config, &[], None, &monitors, (0, 0)).unwrap();
                assert_eq!(on.device, m.device);
                let part = area.within(m.work);
                assert_eq!(cells, Grid::plan(3, part, config.gaps, None), "{area:?}");
                assert!(
                    cells.iter().all(|c| part.contains(c.left, c.top)
                        && c.right <= part.right
                        && c.bottom <= part.bottom),
                    "{area:?} on {}",
                    m.device
                );
            }
        }
        // Full is the whole work area, as before areas existed.
        let fleet = fleet_on(MonitorPick::Landscape);
        let (_, cells) = plan(&fleet, &config, &[], None, &monitors, (0, 0)).unwrap();
        assert_eq!(cells, Grid::plan(6, primary.work, config.gaps, None));
    }

    #[test]
    fn a_lead_on_the_left_half_and_a_crew_of_three_stacked_on_the_right() {
        let text = r#"{"fleets":[
            {"name":"lead","count":1,"monitor":"landscape","area":"left","hotkey":"ctrl + alt + return"},
            {"name":"crew","count":3,"monitor":"landscape","area":"right",
             "shape":{"columns":1,"rows":3},"hotkey":"ctrl + alt + w"}
        ]}"#;
        let config = Config::from_json(text).unwrap();
        let monitors = [MonitorInfo {
            device: r"\\.\DISPLAY1".into(),
            bounds: Rect::new(0, 0, 3840, 2160),
            work: Rect::new(0, 0, 3840, 2112),
            dpi: 144,
            primary: true,
        }];
        let cells = |name| {
            let fleet = config.fleet(name).unwrap();
            plan(fleet, &config, &[], None, &monitors, (0, 0))
                .unwrap()
                .1
        };
        assert_eq!(cells("lead"), vec![Rect::new(24, 24, 1896, 2088)]);
        assert_eq!(
            cells("crew"),
            vec![
                Rect::new(1944, 24, 3816, 698),
                Rect::new(1944, 718, 3816, 1393),
                Rect::new(1944, 1413, 3816, 2088),
            ]
        );
    }

    /// Two fleets on the portrait monitor's whole area, one on the left of
    /// the landscape monitor and two that follow the cursor.
    fn shared_config() -> Config {
        let text = r#"{"fleets":[
            {"name":"agents","count":6,"monitor":"portrait","hotkey":"ctrl + alt + return"},
            {"name":"lead","count":1,"monitor":"landscape","area":"left","hotkey":null},
            {"name":"work","count":4,"monitor":"portrait","hotkey":null},
            {"name":"near","count":2,"monitor":"cursor","hotkey":null},
            {"name":"also","count":2,"monitor":"cursor","hotkey":null}
        ]}"#;
        Config::from_json(text).unwrap()
    }

    /// A landscape monitor and a portrait one right of it.
    fn landscape_and_portrait() -> [MonitorInfo; 2] {
        [
            MonitorInfo {
                device: r"\\.\DISPLAY1".into(),
                bounds: Rect::new(0, 0, 3840, 2160),
                work: Rect::new(0, 0, 3840, 2112),
                dpi: 144,
                primary: true,
            },
            MonitorInfo {
                device: r"\\.\DISPLAY2".into(),
                bounds: Rect::new(3840, -400, 4920, 1520),
                work: Rect::new(3840, -400, 4920, 1472),
                dpi: 96,
                primary: false,
            },
        ]
    }

    fn assert_apart(cells: &[Rect]) {
        for (i, a) in cells.iter().enumerate() {
            for b in &cells[i + 1..] {
                let apart = a.right <= b.left
                    || b.right <= a.left
                    || a.bottom <= b.top
                    || b.bottom <= a.top;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn two_fleets_on_one_monitor_and_area_share_one_grid_without_overlap() {
        let config = shared_config();
        let monitors = landscape_and_portrait();
        let [landscape, portrait] = monitors.clone();
        let open: Vec<String> = config.fleets.iter().map(|f| f.name.clone()).collect();
        let cells = |name| {
            let fleet = config.fleet(name).unwrap();
            plan(fleet, &config, &open, None, &monitors, (0, 0))
                .unwrap()
                .1
        };
        let shared = Grid::plan(10, portrait.work, config.gaps, None);
        assert_eq!(cells("agents"), shared[..6]);
        assert_eq!(cells("work"), shared[6..]);
        let all: Vec<Rect> = cells("agents").into_iter().chain(cells("work")).collect();
        assert_apart(&all);
        // Another area, and fleets that follow the cursor, keep their own grid.
        assert_eq!(
            cells("lead"),
            Grid::plan(1, Area::Left.within(landscape.work), config.gaps, None)
        );
        assert_eq!(
            cells("near"),
            Grid::plan(2, landscape.work, config.gaps, None)
        );
        // A one-off fleet built from a shared one, as a peer's placement is,
        // is not one of them.
        let alone = Fleet {
            count: 1,
            ..config.fleet("work").unwrap().clone()
        };
        assert_eq!(
            plan(&alone, &config, &open, None, &monitors, (0, 0))
                .unwrap()
                .1,
            Grid::plan(1, portrait.work, config.gaps, None)
        );
    }

    #[test]
    fn a_fleet_open_alone_gets_the_grid_it_would_have_on_its_own() {
        let config = shared_config();
        let monitors = landscape_and_portrait();
        let work_area = monitors[1].work;
        for (name, count) in [("agents", 6), ("work", 4)] {
            let fleet = config.fleet(name).unwrap();
            let open = [name.to_owned()];
            let (_, cells) = plan(fleet, &config, &open, None, &monitors, (0, 0)).unwrap();
            assert_eq!(
                cells,
                Grid::plan(count, work_area, config.gaps, fleet.shape),
                "{name}"
            );
        }
    }

    #[test]
    fn opening_a_second_fleet_on_the_same_grid_plans_both_again_without_overlap() {
        let config = shared_config();
        let monitors = landscape_and_portrait();
        let work_area = monitors[1].work;
        let cells = |name, open: &[String]| {
            let fleet = config.fleet(name).unwrap();
            plan(fleet, &config, open, None, &monitors, (0, 0))
                .unwrap()
                .1
        };
        let before = cells("work", &["work".to_owned()]);
        assert_eq!(before, Grid::plan(4, work_area, config.gaps, None));
        let both = ["work".to_owned(), "agents".to_owned()];
        let shared = Grid::plan(10, work_area, config.gaps, None);
        assert_eq!(cells("agents", &both), shared[..6]);
        assert_eq!(cells("work", &both), shared[6..]);
        assert_ne!(cells("work", &both), before);
        let all: Vec<Rect> = cells("agents", &both)
            .into_iter()
            .chain(cells("work", &both))
            .collect();
        assert_apart(&all);
    }

    #[test]
    fn a_partly_open_fleet_keeps_all_its_cells_in_the_shared_grid() {
        let config = shared_config();
        let monitors = landscape_and_portrait();
        let work_area = monitors[1].work;
        let agents = config.fleet("agents").unwrap();
        let work = config.fleet("work").unwrap();
        // `work` holds one terminal, as after `daifuku spawn --fleet work --cell 1`.
        let open = ["agents".to_owned(), "work".to_owned()];
        assert_eq!(shared_grid(agents, &config, &open), (0, 10, None));
        assert_eq!(shared_grid(work, &config, &open), (6, 10, None));
        let shared = Grid::plan(10, work_area, config.gaps, None);
        let (_, cells) = plan(agents, &config, &open, None, &monitors, (0, 0)).unwrap();
        assert_eq!(cells, shared[..6]);
        let (_, cells) = plan(work, &config, &open, None, &monitors, (0, 0)).unwrap();
        assert_eq!(cells, shared[6..]);
    }

    #[test]
    fn a_fleet_planned_while_closed_counts_the_open_ones_and_itself() {
        let config = shared_config();
        let agents = config.fleet("agents").unwrap();
        let work = config.fleet("work").unwrap();
        let open = ["agents".to_owned()];
        assert_eq!(shared_grid(agents, &config, &open), (0, 6, None));
        assert_eq!(shared_grid(work, &config, &open), (6, 10, None));
    }

    #[test]
    fn a_peer_is_placed_where_it_asks_else_on_its_fleet_s_monitor_and_area() {
        let base = Fleet {
            area: Area::Left,
            count: 4,
            shape: Some(daifuku_core::grid::Shape {
                columns: 2,
                rows: 2,
            }),
            ..fleet_on(MonitorPick::Landscape)
        };
        let at = |monitor, area| Spawn {
            monitor,
            area,
            ..Spawn::default()
        };
        assert!(placement(&base, &at(None, None), false).is_none());
        let own = placement(&base, &at(None, None), true).unwrap();
        assert_eq!(
            (own.count, own.monitor, own.area, own.shape),
            (1, MonitorPick::Landscape, Area::Left, None)
        );
        let one = placement(&base, &at(None, Some(Area::Right)), true).unwrap();
        assert_eq!(
            (one.count, one.monitor, one.area, one.shape),
            (1, MonitorPick::Landscape, Area::Right, None)
        );
        let whole = placement(&base, &at(Some(MonitorPick::Primary), None), true).unwrap();
        assert_eq!(
            (whole.monitor, whole.area),
            (MonitorPick::Primary, Area::Full)
        );
    }

    #[test]
    fn a_peer_takes_the_cell_it_names_when_free_else_the_first_free_one() {
        let slots = [Some(1), None, Some(3), None];
        assert_eq!(free_slot(&slots, Cell::Free), Some(1));
        assert_eq!(free_slot(&slots, Cell::At(4)), Some(3));
        assert_eq!(free_slot(&slots, Cell::At(2)), Some(1));
        // Taken, or past the grid: the first free one.
        assert_eq!(free_slot(&slots, Cell::At(3)), Some(1));
        assert_eq!(free_slot(&slots, Cell::At(9)), Some(1));
        assert_eq!(free_slot(&[Some(1), Some(2)], Cell::Free), None);
        assert_eq!(free_slot(&[Some(1), Some(2)], Cell::At(1)), None);
        assert_eq!(free_slot(&[], Cell::Free), None);
    }

    #[test]
    fn a_crew_of_three_on_the_right_half_takes_its_cells_one_peer_at_a_time() {
        let config = Config::from_json(
            r#"{"fleets":[{"name":"crew","count":3,"monitor":"landscape","area":"right",
                "shape":{"columns":1,"rows":3}}]}"#,
        )
        .unwrap();
        let crew = config.fleet("crew").unwrap();
        let monitors = [MonitorInfo {
            device: r"\\.\DISPLAY1".into(),
            bounds: Rect::new(0, 0, 3840, 2160),
            work: Rect::new(0, 0, 3840, 2112),
            dpi: 144,
            primary: true,
        }];
        let (_, all) = plan(crew, &config, &[], None, &monitors, (0, 0)).unwrap();
        let mut record = OpenFleet::new("crew");
        let take = |record: &mut OpenFleet, cell| {
            let got = plan_cell(crew, &config, &[], record, cell, &monitors, (0, 0));
            if let Ok(Some((slot, _))) = &got {
                record.slots[*slot] = Some(100 + u64::try_from(*slot).unwrap());
            }
            got.unwrap()
        };
        for (i, &rect) in all.iter().enumerate() {
            assert_eq!(take(&mut record, Cell::Free), Some((i, rect)));
        }
        assert_eq!(record.monitor, r"\\.\DISPLAY1");
        assert_eq!(take(&mut record, Cell::Free), None, "every cell is taken");
        assert_eq!(
            no_free_cell("crew", 3),
            "every cell of fleet `crew` has a terminal in it (3 terminals); close one, or spawn without --cell"
        );
        // The middle one closed: the next peer goes there, as one restored
        // into its own cell does.
        record.slots[1] = None;
        assert_eq!(take(&mut record, Cell::At(2)), Some((1, all[1])));
        record.slots[2] = None;
        assert_eq!(take(&mut record, Cell::At(1)), Some((2, all[2])));
        // A record from a larger count is cut down to the grid first.
        let mut wide = OpenFleet::new("crew");
        wide.slots = vec![None, None, None, Some(7)];
        assert_eq!(take(&mut wide, Cell::At(4)), Some((0, all[0])));
        assert_eq!(wide.slots.len(), 3);
    }

    fn crew_monitors() -> [MonitorInfo; 2] {
        [
            MonitorInfo {
                device: r"\\.\DISPLAY1".into(),
                bounds: Rect::new(0, 0, 3840, 2160),
                work: Rect::new(0, 0, 3840, 2112),
                dpi: 144,
                primary: true,
            },
            MonitorInfo {
                device: r"\\.\DISPLAY2".into(),
                bounds: Rect::new(-1080, -600, 0, 1320),
                work: Rect::new(-1080, -600, 0, 1272),
                dpi: 96,
                primary: false,
            },
        ]
    }

    fn crew_config(monitor: &str) -> Config {
        Config::from_json(&format!(
            r#"{{"fleets":[{{"name":"crew","count":3,"monitor":"{monitor}","area":"right",
                "shape":{{"columns":1,"rows":3}}}}]}}"#
        ))
        .unwrap()
    }

    fn right_half() -> Spot {
        Spot::Area {
            device: r"\\.\DISPLAY1".into(),
            area: Area::Right,
            rect: Rect::new(1944, 24, 3816, 2088),
        }
    }

    #[test]
    fn a_peer_without_a_cell_joins_its_open_fleet_in_a_free_cell() {
        let config = crew_config("landscape");
        let crew = config.fleet("crew").unwrap();
        let monitors = crew_monitors();
        let (_, all) = plan(crew, &config, &[], None, &monitors, (0, 0)).unwrap();
        let mut record = record(r"\\.\DISPLAY1", vec![Some(1), None, None]);
        let got = spot_on(
            crew,
            &config,
            &[],
            &Spawn::default(),
            false,
            &mut record,
            &monitors,
            (0, 0),
        );
        assert_eq!(
            got.unwrap(),
            Some(Spot::Cell {
                slot: 1,
                rect: all[1]
            })
        );
    }

    #[test]
    fn a_peer_without_a_cell_goes_on_its_fleet_s_area_when_the_fleet_is_full_or_closed() {
        let config = crew_config("landscape");
        let crew = config.fleet("crew").unwrap();
        let monitors = crew_monitors();
        let mut full = record(r"\\.\DISPLAY1", vec![Some(1), Some(2), Some(3)]);
        let got = spot_on(
            crew,
            &config,
            &[],
            &Spawn::default(),
            false,
            &mut full,
            &monitors,
            (0, 0),
        );
        assert_eq!(got.unwrap(), Some(right_half()), "full");
        assert_eq!(full.slots, vec![Some(1), Some(2), Some(3)]);
        let mut closed = OpenFleet::new("crew");
        let got = spot_on(
            crew,
            &config,
            &[],
            &Spawn::default(),
            false,
            &mut closed,
            &monitors,
            (0, 0),
        );
        assert_eq!(got.unwrap(), Some(right_half()), "closed");
        assert!(closed.slots.is_empty(), "a closed fleet is not opened");
    }

    #[test]
    fn a_full_fleet_on_the_cursor_s_monitor_keeps_its_peer_on_its_own_monitor() {
        let config = crew_config("cursor");
        let crew = config.fleet("crew").unwrap();
        let monitors = crew_monitors();
        let mut full = record(r"\\.\DISPLAY1", vec![Some(1), Some(2), Some(3)]);
        let elsewhere = (-500, 0);
        let got = spot_on(
            crew,
            &config,
            &[],
            &Spawn::default(),
            false,
            &mut full,
            &monitors,
            elsewhere,
        );
        assert_eq!(got.unwrap(), Some(right_half()));
    }

    #[test]
    fn a_monitor_or_an_area_a_peer_asks_for_wins_over_its_fleet() {
        let config = crew_config("landscape");
        let crew = config.fleet("crew").unwrap();
        let monitors = crew_monitors();
        let open = || record(r"\\.\DISPLAY1", vec![Some(1), None, None]);
        let left = Spawn {
            area: Some(Area::Left),
            ..Spawn::default()
        };
        let mut r = open();
        let got = spot_on(crew, &config, &[], &left, false, &mut r, &monitors, (0, 0));
        assert_eq!(
            got.unwrap(),
            Some(Spot::Area {
                device: r"\\.\DISPLAY1".into(),
                area: Area::Left,
                rect: Rect::new(24, 24, 1896, 2088),
            })
        );
        assert_eq!(r.slots, open().slots);
        let portrait = Spawn {
            monitor: Some(MonitorPick::Portrait),
            ..Spawn::default()
        };
        let mut r = open();
        let got = spot_on(
            crew,
            &config,
            &[],
            &portrait,
            false,
            &mut r,
            &monitors,
            (0, 0),
        );
        assert_eq!(
            got.unwrap(),
            Some(Spot::Area {
                device: r"\\.\DISPLAY2".into(),
                area: Area::Full,
                rect: Grid::plan(1, monitors[1].work, config.gaps, None)[0],
            })
        );
        assert_eq!(r.slots, open().slots);
    }

    #[test]
    fn a_peer_with_no_fleet_in_the_config_stays_where_windows_terminal_opens_it() {
        let config = Config::from_json(r#"{"fleets":[]}"#).unwrap();
        let mut r = OpenFleet::new("");
        let got = spot_on(
            &Fleet::default(),
            &config,
            &[],
            &Spawn::default(),
            false,
            &mut r,
            &crew_monitors(),
            (0, 0),
        );
        assert_eq!(got.unwrap(), Some(Spot::Loose));
    }

    #[test]
    fn a_peer_asking_for_a_cell_of_a_full_fleet_opens_beside_it_only_when_restored() {
        let config = crew_config("landscape");
        let crew = config.fleet("crew").unwrap();
        let monitors = crew_monitors();
        let cell = Spawn {
            cell: Some(Cell::Free),
            ..Spawn::default()
        };
        let mut full = record(r"\\.\DISPLAY1", vec![Some(1), Some(2), Some(3)]);
        let got = spot_on(
            crew,
            &config,
            &[],
            &cell,
            false,
            &mut full,
            &monitors,
            (0, 0),
        );
        assert_eq!(got.unwrap(), None);
        let got = spot_on(
            crew,
            &config,
            &[],
            &cell,
            true,
            &mut full,
            &monitors,
            (0, 0),
        );
        assert_eq!(got.unwrap(), Some(right_half()));
    }

    #[test]
    fn a_peer_goes_back_only_to_its_own_cell_while_it_is_free() {
        let config = Config::from_json(
            r#"{"fleets":[{"name":"crew","count":3,"monitor":"landscape","area":"right",
                "shape":{"columns":1,"rows":3}}]}"#,
        )
        .unwrap();
        let crew = config.fleet("crew").unwrap();
        let monitors = [MonitorInfo {
            device: r"\\.\DISPLAY1".into(),
            bounds: Rect::new(0, 0, 3840, 2160),
            work: Rect::new(0, 0, 3840, 2112),
            dpi: 144,
            primary: true,
        }];
        let back = |record: &mut OpenFleet, w, cell| {
            rejoin_on(crew, &config, &[], record, w, cell, &monitors, (0, 0)).unwrap()
        };
        // A fleet the daemon did not take back gets a record with the peer
        // in its own cell, on the fleet's monitor.
        let mut record = OpenFleet::new("crew");
        assert!(back(&mut record, 7, 2));
        assert_eq!(record.slots, vec![None, Some(7), None]);
        assert_eq!(record.monitor, r"\\.\DISPLAY1");
        assert!(back(&mut record, 8, 3));
        assert_eq!(record.slots, vec![None, Some(7), Some(8)]);
        // Its cell taken, or past a lowered count: it stays outside, and
        // takes no other cell.
        assert!(!back(&mut record, 9, 2));
        assert!(!back(&mut record, 9, 4));
        assert!(!back(&mut record, 9, 0));
        assert_eq!(record.slots, vec![None, Some(7), Some(8)]);
    }

    #[test]
    fn settling_fits_the_slots_to_the_count() {
        let fleet = fleet_on(MonitorPick::Portrait);
        let mut r = record("", vec![Some(1), None, Some(3)]);
        settle(&fleet, &mut r, &on(r"\\.\DISPLAY1"), 2);
        assert_eq!(r.slots, vec![Some(1), None]);
        settle(&fleet, &mut r, &on(r"\\.\DISPLAY1"), 4);
        assert_eq!(r.slots, vec![Some(1), None, None, None]);
    }

    #[test]
    fn only_a_cursor_fleet_with_a_home_looks_for_it() {
        let home = r"\\.\DISPLAY2";
        assert_eq!(
            home_pick(&MonitorPick::Cursor, Some(home)),
            MonitorPick::Device(home.into())
        );
        assert_eq!(
            home_pick(&MonitorPick::Cursor, Some("")),
            MonitorPick::Cursor
        );
        assert_eq!(home_pick(&MonitorPick::Cursor, None), MonitorPick::Cursor);
        assert_eq!(
            home_pick(&MonitorPick::Portrait, Some(home)),
            MonitorPick::Portrait
        );
        let own = MonitorPick::Device(r"\\.\DISPLAY1".into());
        assert_eq!(home_pick(&own, Some(home)), own);
    }
}
