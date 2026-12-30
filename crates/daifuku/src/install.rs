//! `daifuku install`, `daifuku uninstall` and `daifuku doctor`.
//!
//! Install, in order, each step safe to repeat:
//!
//! 1. Stop a running daemon, so its files can be replaced.
//! 2. Copy this program into `%ProgramFiles%\Daifuku` as `daifuku.exe`, and
//!    the daemon next to it: the one this program carries inside, as the
//!    `daifuku.exe` a release publishes on its own does, or else the
//!    `daifukud.exe` next to this program, as in the zip. Only
//!    administrators can change them there. The daemon runs elevated when
//!    the config asks for it, so a binary an ordinary process could swap
//!    would hand that process administrator rights at the next logon. Then
//!    list it in Settings > Apps > Installed apps, whose Uninstall runs
//!    `daifuku uninstall`.
//! 3. Add that folder to the machine `PATH`, so `daifuku` runs in any new
//!    terminal, and tell running programs the variable changed. A `PATH`
//!    that cannot be changed is reported and the install goes on: the
//!    commands still run by their full path.
//! 4. Lock `%ProgramData%\Daifuku` to administrators, for the same reason
//!    as the binaries, and write a starter config there if there is none. A
//!    folder there that an earlier install did not lock is removed first,
//!    config and all. The config is the installing user's to edit while the
//!    daemon runs with that user's rights, and administrators' alone when it
//!    asks for an elevated one. A config that user could write and that asks
//!    for elevation is only locked; the next install trusts it.
//! 5. Start the daemon. By default it runs with the user's own rights and is
//!    started on demand by the CLI or a hook, so no logon task is written and
//!    one an earlier install left is removed. When the config says
//!    `"elevated": true` the daemon needs rights a prompt-free start can only
//!    get at logon, so that install keeps a logon task and starts it. The one
//!    task per machine earlier installs registered goes when it is this user's.
//! 6. Add the hooks to Claude Code's settings and, if Codex is installed,
//!    to Codex's, leaving everything else in each file as it was.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use daifuku_core::agents::{self, Agent, CLAUDE, CODEX};
use daifuku_core::config;
use daifuku_core::config::Config;
use daifuku_core::path_list;
use daifuku_core::protocol::{Request, Response, Status, WAS_BUSY, from_line, to_line};
use daifuku_core::task::{LEGACY_TASK_NAME, task_name, task_users, xml};
use daifuku_win::apps::{self, Value};
use daifuku_win::pipe::{Pipe, send};
use daifuku_win::{environment, paths, process, setup, terminal};

use crate::local;
use crate::output::{Finding, Plan, PlanStep};
use crate::users;

const BINARIES: [&str; 2] = ["daifuku.exe", "daifukud.exe"];

/// `daifukud.exe`, inside the `daifuku.exe` a release publishes on its own
/// (see build.rs); `None` in every other build.
#[cfg(embedded_daemon)]
const CARRIED_DAEMON: Option<&[u8]> = Some(include_bytes!(env!("DAIFUKU_EMBEDDED_DAEMON")));
#[cfg(not(embedded_daemon))]
const CARRIED_DAEMON: Option<&[u8]> = None;

/// Where install takes `daifukud.exe` from.
#[derive(Clone)]
pub enum Daemon {
    /// The daemon this program carries inside.
    Carried(&'static [u8]),
    /// The file next to this program, as in the zip.
    Beside(PathBuf),
}

/// Where install takes the daemon from when this program is `exe` and
/// carries `carried`: what it carries, which was built and checked with it,
/// before a `daifukud.exe` next to it, which may be left from another
/// version. `None` when there is neither.
fn daemon_source(exe: &Path, carried: Option<&'static [u8]>) -> Option<Daemon> {
    if let Some(bytes) = carried {
        return Some(Daemon::Carried(bytes));
    }
    let beside = exe.with_file_name("daifukud.exe");
    beside.is_file().then_some(Daemon::Beside(beside))
}

/// Where install takes the daemon from when this program runs as `exe`.
pub fn daemon_for(exe: &Path) -> Option<Daemon> {
    daemon_source(exe, CARRIED_DAEMON)
}

/// Whether the daemon `installed` is missing, or another one than `source`
/// carries. One that lies beside its program came with it.
fn stale(source: Option<&Daemon>, installed: &Path) -> bool {
    match source {
        Some(Daemon::Carried(bytes)) => {
            std::fs::read(installed).map_or(true, |there| there != *bytes)
        }
        _ => !installed.is_file(),
    }
}

/// What `install` should skip.
pub struct Options {
    /// Leave Claude Code's and Codex's settings alone.
    pub no_hooks: bool,
    /// Register the task but do not start the daemon now.
    pub no_start: bool,
}

/// What install and uninstall find before they change anything. Read only,
/// so a dry run gathers the same facts the real command does.
pub struct Facts {
    /// Whether this terminal is elevated.
    pub elevated: bool,
    /// This program, under whatever name it was downloaded.
    pub exe: PathBuf,
    /// The folder this program runs from.
    pub from: PathBuf,
    /// `%ProgramFiles%\Daifuku`.
    pub to: PathBuf,
    /// `%ProgramData%\Daifuku`.
    pub data: PathBuf,
    /// `%LocalAppData%\Daifuku`, where a daemon with the user's own rights
    /// keeps its logs and state; `None` when it is not there.
    pub user_data: Option<PathBuf>,
    /// Where the daemon comes from; `None` when this program carries none
    /// and there is no `daifukud.exe` next to it.
    pub daemon: Option<Daemon>,
    /// Whether the installed `daifukud.exe` is missing or not the one this
    /// program carries, which only an install from the installed program
    /// itself looks at: any other one copies both.
    pub daemon_stale: bool,
    /// Whether the install folder is on the machine `PATH` already.
    pub on_path: bool,
    /// Whether the install folder exists.
    pub installed: bool,
    /// The data folder: `Some(true)` locked as an install leaves it,
    /// `Some(false)` there but not locked, `None` not there.
    pub data_locked: Option<bool>,
    /// Whether the data folder holds a config.
    pub config_exists: bool,
    /// Whether the config there is the one after the install as well: not
    /// when the folder was not locked and another account may have written it.
    pub config_kept: bool,
    /// Whether the data folder holds sessions, as an elevated daemon's does.
    pub sessions: bool,
    /// Whether the config kept could be written by someone other than
    /// administrators, as install leaves an ordinary daemon's for its user.
    pub config_open: bool,
    /// The config the daemon runs on after the install: the one kept, or
    /// the starter one. `None` when the one kept does not read.
    pub config: Option<Config>,
    /// This user's SID.
    pub sid: String,
    /// Whether this user's logon task is registered, or may be as Task
    /// Scheduler could not be asked.
    pub task: bool,
    /// Whether the task earlier installs shared runs for this user, or may
    /// as Task Scheduler could not be asked.
    pub legacy_task_ours: bool,
    /// Each agent's settings file and what install and uninstall would do
    /// to it.
    pub hooks: Vec<HookFacts>,
    /// Why the config did not read when `hooks` were found, so no account's
    /// folder is among them; `None` when it read.
    pub accounts_unread: Option<String>,
    /// Whether Windows Terminal is installed.
    pub terminal: bool,
    /// The bytes the two binaries take once installed.
    pub size: u64,
    /// Whether Settings > Apps lists Daifuku already.
    pub app_entry: bool,
    /// This user's profile folder.
    pub profile: PathBuf,
    /// Whether an install by this user is noted beside the programs.
    pub noted: bool,
    /// The settings files whose status line runs `daifuku status-line`.
    pub status_lines: Vec<PathBuf>,
    /// The profile folder of another user of this PC who still has Daifuku.
    pub other: Option<PathBuf>,
}

/// One agent's settings file, as [`Facts`] finds it.
pub struct HookFacts {
    pub agent: &'static Agent,
    /// The file in the profile, the one install writes.
    pub file: PathBuf,
    /// Whether the file exists.
    pub exists: bool,
    /// Whether the agent is installed: its folder exists, in the profile or
    /// where its variable points.
    pub agent_installed: bool,
    /// The file the agent reads instead, when its variable points elsewhere.
    pub instead: Option<PathBuf>,
    /// The account under `accounts` in the config the file belongs to;
    /// `None` for the one in the profile.
    pub account: Option<String>,
    /// Install's edit: hooks updated and added, or why the file stays as it is.
    pub install: Result<(usize, usize), String>,
    /// Uninstall's edit: hooks removed, or why the file stays as it is.
    pub uninstall: Result<usize, String>,
}

/// One step of an install or an uninstall, in the order they run.
pub enum Step {
    /// Stop a running daemon, so its files can be replaced or removed.
    StopDaemon,
    /// Copy `exe`, this program, into `to` as `daifuku.exe`, and put the
    /// daemon next to it.
    Binaries {
        exe: PathBuf,
        daemon: Option<Daemon>,
        to: PathBuf,
    },
    /// Write the daemon this installed program carries to `to`, where it is
    /// missing or another one.
    RepairDaemon { daemon: Option<Daemon>, to: PathBuf },
    /// List Daifuku in Settings > Apps with `values`.
    AppEntry { values: Vec<(&'static str, Value)> },
    /// Note in `file` that the user with this `profile` has Daifuku, so that
    /// another user's uninstall leaves the programs; `present` when it is
    /// there already.
    NoteUser {
        file: PathBuf,
        profile: PathBuf,
        present: bool,
    },
    /// Put `dir` on the machine `PATH`; `present` when it is there already.
    AddToPath { dir: PathBuf, present: bool },
    /// Lock the data folder to administrators; `found` as [`Facts::data_locked`].
    /// One that was not locked is set aside whole, never deleted, and with
    /// `config` its config is copied into the new one.
    DataFolder {
        dir: PathBuf,
        found: Option<bool>,
        config: bool,
    },
    /// Keep the config, or write the starter one when there is none, and
    /// let `writer`, a user's SID, write it as well as administrators.
    Config {
        file: PathBuf,
        write: bool,
        writer: Option<String>,
    },
    /// Register this user's logon task, which starts the daemon with
    /// administrator rights only when `elevated`.
    RegisterTask {
        name: String,
        daemon: PathBuf,
        sid: String,
        data: PathBuf,
        elevated: bool,
    },
    /// Remove the task earlier installs shared, which runs, or may run, for
    /// this user.
    RemoveLegacyTask { sid: String },
    /// Start the logon task now.
    StartTask { name: String },
    /// Start `daemon` now with the user's own rights, not the install's. The
    /// default install has no logon task: in later sessions the first
    /// command or hook starts it.
    StartDaemon { daemon: PathBuf },
    /// Add or update Daifuku's hooks in one agent's settings.
    Hooks {
        agent: &'static Agent,
        file: PathBuf,
        exe: String,
        instead: Option<PathBuf>,
        change: Result<(usize, usize), String>,
    },
    /// Remove this user's logon task.
    RemoveTask { name: String },
    /// Remove Daifuku's hooks from one agent's settings.
    RemoveHooks {
        agent: &'static Agent,
        file: PathBuf,
        change: Result<usize, String>,
    },
    /// Leave the status line in `file`, which the user set to
    /// `daifuku status-line`, and say so.
    LeaveStatusLine { file: PathBuf },
    /// Take `dir` off the machine `PATH`; `present` when it is on it.
    RemoveFromPath { dir: PathBuf, present: bool },
    /// Delete the binaries and their folder; `present` when it exists.
    RemoveBinaries { dir: PathBuf, present: bool },
    /// Take Daifuku out of Settings > Apps; `present` when it is listed.
    RemoveAppEntry { present: bool },
    /// Take the write install gave on the config kept in the data folder
    /// away again, leaving `owner`, the user's SID, its owner.
    LockKeptConfig { file: PathBuf, owner: String },
    /// Keep the binaries in `dir`, their `PATH` entry and the one in Windows
    /// Settings, as the user with the profile `other` still has Daifuku, and
    /// note that the user `sid` has it no more.
    KeepProgram {
        dir: PathBuf,
        sid: String,
        other: PathBuf,
    },
    /// Keep the data folder `dir`, which other users share, and with `purge`
    /// delete what is in it for the user `sid` alone.
    KeepShared {
        dir: PathBuf,
        sid: String,
        purge: bool,
    },
    /// Delete a data folder, which holds `what`.
    RemoveData { dir: PathBuf, what: &'static str },
    /// Keep a data folder, which holds `what`.
    KeepData { dir: PathBuf, what: &'static str },
}

/// What an uninstall says of a status line of Claude Code's that calls
/// Daifuku.
const STATUS_LINE_LEFT: &str =
    "its `statusLine`, which you set yourself, still calls daifuku; take it out";

/// Why an uninstall leaves the program, its `PATH` entry and the one in
/// Settings: the user whose profile is `other`, or whose file beside the
/// programs in `dir` it is, when that does not read.
fn program_kept(dir: &Path, other: &Path) -> String {
    if other.starts_with(dir.join(users::FOLDER)) {
        return format!(
            "{} does not read, so another user may still have Daifuku; delete it if none does",
            other.display()
        );
    }
    format!(
        "{} still has Daifuku; the last user to uninstall removes the program",
        other.display()
    )
}

/// What the data folder in ProgramData holds.
const DATA: &str = "config, logs and saved state";
/// What the one in the user's local app data holds.
const USER_DATA: &str = "logs and saved state";

impl Facts {
    /// Finds everything install and uninstall decide on, changing nothing.
    pub fn gather() -> anyhow::Result<Self> {
        let this = std::env::current_exe()?;
        let from = this
            .parent()
            .map(Path::to_path_buf)
            .context("no folder for this program")?;
        let to = paths::install_dir().context("no Program Files folder")?;
        let data = paths::data_dir().context("no ProgramData folder")?;
        let sid = setup::user_sid().context("could not read this user's SID")?;
        let on_path = environment::machine_path()
            .is_ok_and(|p| path_list::contains(&p, &to.to_string_lossy()));
        let data_locked = match setup::is_locked(&data) {
            Ok(locked) => Some(locked),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(false),
        };
        let task = setup::task_exists(&task_name(&sid)).unwrap_or(true);
        let legacy_task_ours = legacy_task_for(
            &setup::task_xml(LEGACY_TASK_NAME),
            &sid,
            this_account().as_deref(),
            this_machine().as_deref(),
        );
        let shell = !matches!(
            process::as_shell_user(|| ()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        );
        let profile = paths::profile_dir();
        let home = profile.clone().context("no profile folder for this user")?;
        let noted = users::noted(&users::note_of(&to, &sid)) == users::Noted::Has;
        let accounts = daifuku_win::accounts::profiles().unwrap_or_else(|_| users::accounts(&to));
        let other = users::other(&to, &sid, &home, &accounts, |sid| {
            setup::task_exists(&task_name(sid)).unwrap_or(false)
        });
        let exe = to.join("daifuku.exe").to_string_lossy().into_owned();
        let (files, accounts_unread) = hook_files();
        let status_lines = files
            .iter()
            .map(|f| &f.file)
            .filter(|f| {
                let calls = |s: &mut serde_json::Value| Ok(agents::calls_status_line(s).into());
                f.is_file() && predict_edit(f, shell, profile.as_deref(), calls) == Ok(1)
            })
            .cloned()
            .collect();
        let hooks = files
            .into_iter()
            .map(
                |HookFile {
                     agent,
                     file,
                     account,
                     instead,
                 }| {
                    let agent_installed = file.parent().is_some_and(Path::is_dir)
                        || instead
                            .as_deref()
                            .and_then(Path::parent)
                            .is_some_and(Path::is_dir);
                    let mut updated = 0;
                    let install = predict_edit(&file, shell, profile.as_deref(), |s| {
                        updated = agents::update_hooks(s, &exe);
                        agent.add_hooks(s, &exe).map_err(|e| anyhow!(e))
                    })
                    .map(|added| (updated, added));
                    let uninstall = if file.is_file() {
                        predict_edit(&file, shell, profile.as_deref(), |s| {
                            Ok(agents::remove_hooks(s))
                        })
                    } else {
                        Ok(0)
                    };
                    HookFacts {
                        agent,
                        exists: file.is_file(),
                        agent_installed,
                        instead,
                        account,
                        install,
                        uninstall,
                        file,
                    }
                },
            )
            .collect();
        let config_exists = data.join("daifuku.json").is_file();
        let locked = data_locked == Some(true);
        // Out of a folder that was not locked only one that nobody else may
        // change is carried over.
        let kept = config_exists && (locked || config_to_carry(&data).is_ok());
        // One that cannot be read counts as open, and so does one in a folder
        // where it could have been put.
        let config_open = kept && !config_locked(&data);
        let config = if kept {
            read_config(&data.join("daifuku.json")).ok()
        } else {
            Some(Config::default())
        };
        let daemon = daemon_for(&this);
        let daemon_stale = stale(daemon.as_ref(), &to.join("daifukud.exe"));
        let size = std::fs::metadata(&this).map_or(0, |m| m.len())
            + match &daemon {
                Some(Daemon::Carried(bytes)) => bytes.len() as u64,
                Some(Daemon::Beside(file)) => std::fs::metadata(file).map_or(0, |m| m.len()),
                None => 0,
            };
        Ok(Self {
            elevated: process::current_is_elevated(),
            daemon,
            daemon_stale,
            exe: this,
            installed: to.is_dir(),
            config_exists,
            config_kept: kept,
            sessions: sessions_file(&data, &sid).is_file(),
            config_open,
            config,
            terminal: terminal::find().is_some(),
            from,
            to,
            data,
            user_data: paths::user_data_dir().filter(|d| d.is_dir()),
            on_path,
            data_locked,
            sid,
            task,
            legacy_task_ours,
            hooks,
            accounts_unread,
            status_lines,
            size,
            app_entry: apps::exists(),
            profile: home,
            noted,
            other,
        })
    }
}

/// The arguments the Uninstall button in Settings > Apps starts the
/// installed `daifuku.exe` with.
pub const FROM_SETTINGS: &str = "uninstall --from-settings";

/// The values of the entry Settings > Apps > Installed apps lists Daifuku
/// by, for an install in `dir` whose binaries take `size` bytes. Its
/// Uninstall button runs [`FROM_SETTINGS`]; tools that remove apps without
/// a window run the plain `uninstall`.
fn app_entry(dir: &Path, size: u64) -> Vec<(&'static str, Value)> {
    let exe = dir.join("daifuku.exe");
    let exe = exe.display();
    vec![
        ("DisplayName", Value::Text("Daifuku".into())),
        (
            "DisplayVersion",
            Value::Text(env!("CARGO_PKG_VERSION").into()),
        ),
        ("Publisher", Value::Text("Daifuku".into())),
        ("InstallLocation", Value::Text(dir.display().to_string())),
        ("DisplayIcon", Value::Text(format!("{exe},0"))),
        (
            "EstimatedSize",
            Value::Number(u32::try_from(size.div_ceil(1024)).unwrap_or(u32::MAX)),
        ),
        ("NoModify", Value::Number(1)),
        ("NoRepair", Value::Number(1)),
        (
            "UninstallString",
            Value::Text(format!("\"{exe}\" {FROM_SETTINGS}")),
        ),
        (
            "QuietUninstallString",
            Value::Text(format!("\"{exe}\" uninstall")),
        ),
    ]
}

/// What [`edit_agent_file`] would do to `path`, worked out on a copy in
/// memory: the number `edit` returns, or why the file would stay as it is.
fn predict_edit(
    path: &Path,
    shell: bool,
    profile: Option<&Path>,
    edit: impl FnOnce(&mut serde_json::Value) -> anyhow::Result<usize>,
) -> Result<usize, String> {
    let profile = profile.ok_or("no profile folder")?;
    if !shell {
        return Err(format!(
            "{:#}",
            shell_refused(std::io::ErrorKind::NotFound.into(), path)
        ));
    }
    if !stays_inside(path, profile) {
        return Err(format!(
            "{} leads outside your profile, left untouched",
            path.display()
        ));
    }
    let text = match read_settings(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(e) => {
            return Err(format!(
                "could not read {}: {}",
                path.display(),
                config::io_reason(&e)
            ));
        }
    };
    let mut settings: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| format!("{} is not valid JSON, left untouched", path.display()))?;
    edit(&mut settings).map_err(|e| format!("{e:#}"))
}

/// The steps of an install, in order. Pure: the real install runs exactly
/// these, and `install --dry-run` prints them.
pub fn install_plan(facts: &Facts, options: &Options) -> Vec<Step> {
    let mut steps = vec![Step::StopDaemon];
    let mut data_folder = Some(Step::DataFolder {
        dir: facts.data.clone(),
        found: facts.data_locked,
        config: facts.config_kept,
    });
    // One to set aside comes first: should it not move, the old programs are
    // still in place. Not when the copy below will fail for want of a daemon.
    let copies = facts.from == facts.to || facts.daemon.is_some();
    if facts.data_locked == Some(false) && copies {
        steps.extend(data_folder.take());
    }
    if facts.from != facts.to {
        steps.push(Step::Binaries {
            exe: facts.exe.clone(),
            daemon: facts.daemon.clone(),
            to: facts.to.clone(),
        });
    } else if facts.daemon_stale {
        let step = Step::RepairDaemon {
            daemon: facts.daemon.clone(),
            to: facts.to.join("daifukud.exe"),
        };
        // Without one to write it fails, before anything is stopped.
        match &facts.daemon {
            Some(Daemon::Carried(_)) => steps.push(step),
            _ => steps.insert(0, step),
        }
    }
    steps.push(Step::AppEntry {
        values: app_entry(&facts.to, facts.size),
    });
    steps.push(Step::NoteUser {
        file: users::note_of(&facts.to, &facts.sid),
        profile: facts.profile.clone(),
        present: facts.noted,
    });
    steps.push(Step::AddToPath {
        dir: facts.to.clone(),
        present: facts.on_path,
    });
    steps.extend(data_folder);
    if setup_held(facts) {
        // The task starts the daemon as it was set up to; nothing here says
        // that it should change.
        if !options.no_start {
            steps.push(Step::StartTask {
                name: task_name(&facts.sid),
            });
        }
        if facts.legacy_task_ours {
            steps.push(Step::RemoveLegacyTask {
                sid: facts.sid.clone(),
            });
        }
        steps.extend(hook_steps(facts, options));
        return steps;
    }
    // A config that does not read asks for nothing.
    let asked = facts.config.as_ref().is_some_and(|c| c.elevated);
    steps.push(Step::Config {
        file: facts.data.join("daifuku.json"),
        write: !facts.config_kept,
        // The user may change what a daemon with their own rights starts,
        // never what an elevated one does.
        writer: (!asked).then(|| facts.sid.clone()),
    });
    // Any process of the user could have asked for elevation in a config
    // they could write. It is locked now, and the next install trusts it.
    let elevated = asked && !facts.config_open;
    let name = task_name(&facts.sid);
    if elevated {
        // An elevated daemon can only be started without a prompt at logon,
        // so it keeps its logon task.
        steps.push(Step::RegisterTask {
            name: name.clone(),
            daemon: facts.to.join("daifukud.exe"),
            sid: facts.sid.clone(),
            data: facts.data.clone(),
            elevated,
        });
        if !options.no_start {
            steps.push(Step::StartTask { name });
        }
    } else {
        // The default daemon runs with the user's own rights and the CLI
        // starts it on demand, so no logon task is written. Remove one an
        // earlier install left.
        if facts.task {
            steps.push(Step::RemoveTask { name });
        }
        // The command line starts no daemon for a config that asks for an
        // elevated one, and neither does install.
        if !options.no_start && !asked {
            steps.push(Step::StartDaemon {
                daemon: facts.to.join("daifukud.exe"),
            });
        }
    }
    if facts.legacy_task_ours {
        steps.push(Step::RemoveLegacyTask {
            sid: facts.sid.clone(),
        });
    }
    steps.extend(hook_steps(facts, options));
    steps
}

/// Whether an update leaves the logon task and the config with its access
/// list as they are: the config does not read, so it cannot say whether it
/// still asks for an elevated daemon, and the task and the lock say that it
/// did. Never for a config the user could write, which is not trusted with
/// administrator rights.
fn setup_held(facts: &Facts) -> bool {
    facts.config.is_none()
        && facts.config_exists
        && facts.data_locked == Some(true)
        && !facts.config_open
        && facts.task
}

/// What to say when [`setup_held`]: the mistake, and what shows it.
fn setup_held_note(facts: &Facts) -> Option<String> {
    let why = facts
        .accounts_unread
        .as_deref()
        .unwrap_or("it does not read");
    setup_held(facts).then(|| {
        format!(
            "The config has a mistake, so the logon task and the config stay as they are and the daemon runs on its defaults: {why}. `daifuku config validate` shows it"
        )
    })
}

/// The steps that add the hooks to the agents' settings files.
fn hook_steps(facts: &Facts, options: &Options) -> Vec<Step> {
    let mut steps = Vec::new();
    if !options.no_hooks {
        let exe = facts.to.join("daifuku.exe").to_string_lossy().into_owned();
        for h in &facts.hooks {
            // Codex only if it is installed, and an account's folder only
            // once the agent has made it, signing in.
            if (h.agent.name == CODEX.name || h.account.is_some()) && !h.agent_installed {
                continue;
            }
            steps.push(Step::Hooks {
                agent: h.agent,
                file: h.file.clone(),
                exe: exe.clone(),
                instead: h.instead.clone(),
                change: h.install.clone(),
            });
        }
    }
    steps
}

/// The steps of an uninstall, in order. Pure: the real uninstall runs
/// exactly these, and `uninstall --dry-run` prints them.
pub fn uninstall_plan(facts: &Facts, purge: bool) -> Vec<Step> {
    let mut steps = vec![Step::StopDaemon];
    if facts.task {
        steps.push(Step::RemoveTask {
            name: task_name(&facts.sid),
        });
    }
    if facts.legacy_task_ours {
        steps.push(Step::RemoveLegacyTask {
            sid: facts.sid.clone(),
        });
    }
    for h in facts.hooks.iter().filter(|h| h.exists) {
        steps.push(Step::RemoveHooks {
            agent: h.agent,
            file: h.file.clone(),
            change: h.uninstall.clone(),
        });
    }
    for file in &facts.status_lines {
        steps.push(Step::LeaveStatusLine { file: file.clone() });
    }
    let other = facts.other.clone().filter(|_| facts.installed);
    let shared = other.is_some();
    if let Some(other) = other {
        steps.push(Step::KeepProgram {
            other,
            dir: facts.to.clone(),
            sid: facts.sid.clone(),
        });
    } else {
        steps.push(Step::RemoveFromPath {
            dir: facts.to.clone(),
            present: facts.on_path,
        });
        steps.push(Step::RemoveBinaries {
            dir: facts.to.clone(),
            present: facts.installed,
        });
        steps.push(Step::RemoveAppEntry {
            present: facts.app_entry,
        });
    }
    // Kept, it stays the user's, so the next install trusts no elevation in it.
    if (shared || !purge) && facts.config_open {
        steps.push(Step::LockKeptConfig {
            file: facts.data.join("daifuku.json"),
            owner: facts.sid.clone(),
        });
    }
    let mut data = facts.data_locked.is_some().then_some((&facts.data, DATA));
    if shared && let Some((dir, _)) = data.take() {
        steps.push(Step::KeepShared {
            dir: dir.clone(),
            sid: facts.sid.clone(),
            purge,
        });
    }
    let folders = data
        .into_iter()
        .chain(facts.user_data.iter().map(|d| (d, USER_DATA)));
    for (dir, what) in folders {
        let dir = dir.clone();
        steps.push(if purge {
            Step::RemoveData { dir, what }
        } else {
            Step::KeepData { dir, what }
        });
    }
    steps
}

impl Step {
    /// What the step would do, for a dry run: one entry per change, none
    /// for a step that would change nothing.
    pub fn describe(&self) -> Vec<PlanStep> {
        fn at(action: &'static str, target: &Path, detail: Option<String>) -> PlanStep {
            PlanStep {
                action,
                target: target.display().to_string(),
                detail,
            }
        }
        fn named(action: &'static str, target: &str, detail: Option<String>) -> PlanStep {
            PlanStep {
                action,
                target: target.to_owned(),
                detail,
            }
        }
        match self {
            Self::StopDaemon => vec![named(
                "stop_daemon",
                "daifukud",
                Some("if it runs, so its files can be replaced".into()),
            )],
            Self::Binaries { exe, daemon, to } => vec![
                at(
                    "copy",
                    &to.join("daifuku.exe"),
                    Some(format!("from {}", exe.display())),
                ),
                at(
                    "copy",
                    &to.join("daifukud.exe"),
                    Some(match daemon {
                        Some(Daemon::Carried(_)) => format!("carried inside {}", exe.display()),
                        Some(Daemon::Beside(file)) => format!("from {}", file.display()),
                        None => format!("missing next to {}", exe.display()),
                    }),
                ),
            ],
            Self::RepairDaemon { daemon, to } => vec![at(
                "copy",
                to,
                Some(match daemon {
                    Some(Daemon::Carried(_)) => "carried inside the installed daifuku.exe".into(),
                    _ => "missing, and the installed daifuku.exe carries none, so the install would stop here".into(),
                }),
            )],
            Self::AppEntry { values } => vec![named(
                "add_app_entry",
                &format!(r"HKLM\{}", apps::KEY),
                Some(format!(
                    "Settings > Apps > Installed apps lists {} {}",
                    text_of(values, "DisplayName"),
                    text_of(values, "DisplayVersion")
                )),
            )],
            Self::NoteUser { file, present, .. } => {
                if *present {
                    Vec::new()
                } else {
                    vec![at(
                        "note_user",
                        file,
                        Some("so another user's uninstall leaves the program".into()),
                    )]
                }
            }
            Self::KeepProgram { dir, other, .. } => {
                vec![at("keep_program", dir, Some(program_kept(dir, other)))]
            }
            Self::KeepShared { dir, purge, .. } => vec![at(
                "keep_folder",
                dir,
                Some(if *purge {
                    "shared with another user; your own files in it go".into()
                } else {
                    "shared with another user".into()
                }),
            )],
            Self::AddToPath { dir, present: true } => vec![at(
                "keep_path",
                dir,
                Some("already on the machine PATH".into()),
            )],
            Self::AddToPath {
                dir,
                present: false,
            } => vec![at("add_to_path", dir, Some("the machine PATH".into()))],
            Self::DataFolder {
                dir,
                found: Some(true),
                ..
            } => vec![at(
                "keep_folder",
                dir,
                Some("locked to administrators already".into()),
            )],
            Self::DataFolder {
                dir,
                found: Some(false),
                config,
            } => vec![at(
                "set_aside_folder",
                dir,
                Some(format!(
                    "not locked to administrators, so it is renamed to {} and nothing in it is deleted",
                    set_aside_path(dir).display()
                )),
            ), at(
                "create_folder",
                dir,
                Some(if *config {
                    "locked to administrators, with your config copied from the old one"
                } else {
                    "locked to administrators"
                }.into()),
            )],
            Self::DataFolder { dir, found: None, .. } => vec![at(
                "create_folder",
                dir,
                Some("locked to administrators".into()),
            )],
            Self::Config {
                file,
                write,
                writer,
            } => {
                let who = if writer.is_some() {
                    "writable by you"
                } else {
                    "writable by administrators only"
                };
                if *write {
                    vec![at(
                        "write_config",
                        file,
                        Some(format!("the starter config, {who}")),
                    )]
                } else {
                    vec![at("keep_config", file, Some(who.into()))]
                }
            }
            Self::RegisterTask {
                name,
                daemon,
                elevated,
                ..
            } => vec![named(
                "register_task",
                name,
                Some(if *elevated {
                    format!(
                        "starts {} elevated at sign-in, as the config asks",
                        daemon.display()
                    )
                } else {
                    format!(
                        "starts {} at sign-in with your own rights",
                        daemon.display()
                    )
                }),
            )],
            Self::RemoveLegacyTask { .. } => vec![named(
                "remove_task",
                LEGACY_TASK_NAME,
                Some("of an earlier install".into()),
            )],
            Self::StartTask { name } => vec![named("start_task", name, None)],
            Self::StartDaemon { daemon } => vec![at(
                "start_daemon",
                daemon,
                Some("with your own rights, no logon task".into()),
            )],
            Self::Hooks {
                agent,
                file,
                change,
                ..
            } => vec![match change {
                Ok((0, 0)) => at("keep_hooks", file, Some(format!("{} has them", agent.name))),
                Ok((updated, added)) => at(
                    "add_hooks",
                    file,
                    Some(format!("{}: {added} added, {updated} updated", agent.name)),
                ),
                Err(why) => at("leave_hooks", file, Some(why.clone())),
            }],
            Self::RemoveTask { name } => vec![named("remove_task", name, None)],
            Self::RemoveHooks {
                agent,
                file,
                change,
            } => match change {
                Ok(0) => Vec::new(),
                Ok(n) => vec![at(
                    "remove_hooks",
                    file,
                    Some(format!("{}: {n}", agent.name)),
                )],
                Err(why) => vec![at("leave_hooks", file, Some(why.clone()))],
            },
            Self::LeaveStatusLine { file } => {
                vec![at("leave_status_line", file, Some(STATUS_LINE_LEFT.into()))]
            }
            Self::RemoveFromPath { dir, present } => {
                if *present {
                    vec![at("remove_from_path", dir, Some("the machine PATH".into()))]
                } else {
                    Vec::new()
                }
            }
            Self::RemoveBinaries { dir, present } => {
                if *present {
                    vec![at("remove_folder", dir, Some("the program".into()))]
                } else {
                    Vec::new()
                }
            }
            Self::RemoveAppEntry { present } => {
                if *present {
                    vec![named(
                        "remove_app_entry",
                        &format!(r"HKLM\{}", apps::KEY),
                        Some("Settings > Apps > Installed apps".into()),
                    )]
                } else {
                    Vec::new()
                }
            }
            Self::LockKeptConfig { file, .. } => vec![at(
                "keep_config",
                file,
                Some("no longer writable by you".into()),
            )],
            Self::RemoveData { dir, what } => {
                vec![at("remove_folder", dir, Some((*what).into()))]
            }
            Self::KeepData { dir, what } => vec![at(
                "keep_folder",
                dir,
                Some(format!("{what}; --purge removes them")),
            )],
        }
    }
}

/// The text value `name` has in `values`, empty when it has none.
fn text_of<'a>(values: &'a [(&str, Value)], name: &str) -> &'a str {
    values
        .iter()
        .find_map(|(n, v)| match v {
            Value::Text(t) if *n == name => Some(t.as_str()),
            _ => None,
        })
        .unwrap_or_default()
}

/// A line for each account folder install leaves alone because its agent
/// has not signed in there yet.
fn unsigned_accounts(facts: &Facts) -> Vec<String> {
    facts
        .hooks
        .iter()
        .filter(|h| !h.agent_installed)
        .filter_map(|h| {
            let account = h.account.as_deref()?;
            Some(format!(
                "{} has not signed in to account `{account}` yet: run `daifuku install` again once it has, for the hooks in {}",
                h.agent.name,
                h.file.display()
            ))
        })
        .collect()
}

/// The plan `install --dry-run` prints.
pub fn install_dry_run(options: &Options) -> anyhow::Result<Plan> {
    let facts = Facts::gather()?;
    refuse_a_single_backslash(&facts)?;
    let mut plan = Plan::new("install", facts.elevated);
    for step in install_plan(&facts, options) {
        plan.steps.extend(step.describe());
    }
    plan.notes = install_notes(&facts, options);
    Ok(plan)
}

/// The notes `install --dry-run` adds under its steps.
fn install_notes(facts: &Facts, options: &Options) -> Vec<String> {
    let mut notes = Vec::new();
    if !facts.elevated {
        notes.push("the real `daifuku install` needs an administrator terminal".into());
    }
    if facts.from != facts.to && facts.daemon.is_none() {
        notes.push(
            "daifukud.exe is missing next to this program, so the install would stop at the copy"
                .into(),
        );
    }
    if !options.no_hooks {
        notes.extend(unsigned_accounts(facts));
        for h in &facts.hooks {
            if let Some(other) = &h.instead
                && (h.agent.name != CODEX.name || h.agent_installed)
            {
                notes.push(format!(
                    "{} reads {} ({}), which install does not write: copy Daifuku's hooks there from {}",
                    h.agent.name,
                    other.display(),
                    folder_variable(h.agent),
                    h.file.display()
                ));
            }
        }
    }
    if !facts.terminal {
        notes.push(
            "Windows Terminal is not installed; fleets need it (winget install Microsoft.WindowsTerminal)".into(),
        );
    }
    if let Some(note) = facts.config.as_ref().and_then(admin_without_elevation) {
        notes.push(note);
    }
    if let Some(note) = elevation_held_back(facts) {
        notes.push(note.into());
    }
    notes.extend(setup_held_note(facts));
    notes.extend(loosened_note(facts));
    notes
}

/// What to say when `config` has fleets of administrator terminals but does
/// not ask for an elevated daemon, which they need; `None` when it is fine.
fn admin_without_elevation(config: &Config) -> Option<String> {
    let admin: Vec<String> = config
        .fleets
        .iter()
        .filter(|f| f.admin)
        .map(|f| format!("`{}`", f.name))
        .collect();
    (!config.elevated && !admin.is_empty()).then(|| {
        format!(
            "{} {} administrator terminals, which needs \"elevated\": true at the top of the config; without it the daemon runs with your own rights and refuses {}. To turn it on, set it and {}",
            admin.join(", "),
            if admin.len() == 1 { "opens" } else { "open" },
            if admin.len() == 1 { "it" } else { "them" },
            config::TWO_INSTALLS
        )
    })
}

/// What to say when the config asks for an elevated daemon but could be
/// written without administrator rights until this install locked it, so
/// the install starts no daemon; `None` when it does not.
fn elevation_held_back(facts: &Facts) -> Option<&'static str> {
    (facts.config_open && facts.config.as_ref().is_some_and(|c| c.elevated)).then_some(
        "the config asks for \"elevated\": true but could be changed without administrator rights, so this install, the first of two, only locks it to administrators and starts no daemon: check it with `daifuku config`, then run `daifuku install` again, which starts the elevated daemon",
    )
}

/// Where a data folder that was not locked goes: beside it, under a name no
/// other one has.
fn set_aside_path(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let mut to = dir.with_file_name(format!("{name}-set-aside"));
    let mut n = 1;
    // A link that leads nowhere counts as something there.
    while to.symlink_metadata().is_ok() {
        n += 1;
        to = dir.with_file_name(format!("{name}-set-aside-{n}"));
    }
    to
}

/// Renames the data folder `dir` to [`set_aside_path`]. A link is renamed, not
/// what it leads to.
fn set_aside(dir: &Path) -> std::io::Result<PathBuf> {
    let to = set_aside_path(dir);
    let start = Instant::now();
    loop {
        match std::fs::rename(dir, &to) {
            Ok(()) => return Ok(to),
            // The daemon that was just stopped may still hold a file in it.
            Err(e)
                if e.kind() != std::io::ErrorKind::NotFound
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Where an elevated daemon of user `sid` keeps its sessions in the data
/// folder.
fn sessions_file(data: &Path, sid: &str) -> PathBuf {
    data.join(format!("peers-{sid}.json"))
}

/// The config in `folder`, a data folder others may write, when it may go
/// into the new one, which every user may read: no other account may change
/// it, and neither it nor the folder is a link, which could lead to a private
/// file of this user's.
fn config_to_carry(folder: &Path) -> std::io::Result<Vec<u8>> {
    if folder.is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the folder is a link",
        ));
    }
    setup::read_config_itself(&folder.join("daifuku.json"))
}

/// The warning that comes before an install touches a data folder that
/// someone besides administrators may change; `None` for any other.
fn loosened_note(facts: &Facts) -> Option<String> {
    (facts.data_locked == Some(false)).then(|| {
        let config = match (facts.config_exists, facts.config_kept) {
            (true, true) => ", your config is copied into the new one",
            (true, false) => {
                ", and the config in it is not used, as another account may have written it or it is behind a link"
            }
            (false, _) => "",
        };
        format!(
            "{} can be changed without administrator rights, as when its owner or its access list was changed. It is renamed to {} and nothing in it is deleted; a new one, locked, takes its place{config}{}",
            facts.data.display(),
            set_aside_path(&facts.data).display(),
            if facts.sessions {
                ", and the sessions kept for `daifuku restore` stay in the old folder"
            } else {
                ""
            }
        )
    })
}

/// The config in `file`, as the daemon reads it.
fn read_config(file: &Path) -> Result<Config, String> {
    std::fs::read(file)
        .and_then(|b| config::decode(&b))
        .map_err(|e| config::io_reason(&e))
        .and_then(|t| Config::from_json(&t).map_err(|e| e.to_string()))
}

/// The plan `uninstall --dry-run` prints.
pub fn uninstall_dry_run(purge: bool) -> anyhow::Result<Plan> {
    let facts = Facts::gather()?;
    let mut plan = Plan::new("uninstall", facts.elevated);
    for step in uninstall_plan(&facts, purge) {
        plan.steps.extend(step.describe());
    }
    plan.notes = uninstall_notes(&facts);
    Ok(plan)
}

/// The notes `uninstall --dry-run` adds under its steps.
fn uninstall_notes(facts: &Facts) -> Vec<String> {
    let mut notes = Vec::new();
    if !facts.elevated {
        notes.push("the real `daifuku uninstall` needs an administrator terminal".into());
    }
    if daemon_out_of_reach() {
        notes.push("the real `daifuku uninstall` refuses here: Daifuku runs on the desktop you are signed in to, where this terminal cannot stop it".into());
    }
    notes.extend(account_hooks_warning(facts));
    notes
}

/// What uninstall says when the config did not read as the hooks were
/// found: the accounts it names were not visited, so their hooks stay. From
/// the facts, since a purge has deleted the config by the time it is said.
fn account_hooks_warning(facts: &Facts) -> Option<String> {
    facts.accounts_unread.as_ref().map(|e| {
        format!(
            "The config does not read, so hooks in the folders of its accounts stay: {e}; delete any hook that runs daifuku.exe in their settings.json or hooks.json by hand"
        )
    })
}

/// Installs, or updates in place, as [`install_plan`] lists it.
///
/// Returns whether Daifuku is set up: `false` when this install only locked a
/// config that asks for elevation and another one has to follow.
pub fn install(options: &Options) -> anyhow::Result<bool> {
    if !process::current_is_elevated() {
        bail!("{INSTALL_NEEDS}");
    }
    refuse_another_account(
        "sign in to Windows with an administrator account, or have this one made an administrator, and install again",
    )?;
    let facts = Facts::gather()?;
    refuse_a_single_backslash(&facts)?;
    if let Some(note) = loosened_note(&facts) {
        println!("Warning: {note}.\n");
    }
    // Until the new binaries are in place, no hook starts the old daemon.
    let installing = setup::installing();
    let mut started = true;
    for step in install_plan(&facts, options) {
        started &= run(&step)?;
    }
    drop(installing);
    if !options.no_hooks {
        for line in unsigned_accounts(&facts) {
            println!("hooks        {line}");
        }
    }

    let terminal = terminal::find().is_some();
    if !terminal {
        println!(
            "\nWindows Terminal is not installed; fleets need it (winget install Microsoft.WindowsTerminal)."
        );
    }
    let held_back = elevation_held_back(&facts);
    if let Some(note) = held_back
        .map(str::to_owned)
        .or_else(|| setup_held_note(&facts))
    {
        println!("\nNote: {note}.");
        return Ok(held_back.is_none());
    }
    // From the config on disk, which an update keeps, so the key named is
    // the one the daemon registers.
    let file = facts.data.join("daifuku.json");
    let kept = read_config(&file).map_err(|e| format!("{}: {e}", file.display()));
    if let Some(note) = kept.as_ref().ok().and_then(admin_without_elevation) {
        println!("\nNote: {note}.");
    }
    if let Some(line) = first_fleet_line(&kept, options.no_start, started, terminal) {
        println!("\n{line}");
    }
    Ok(true)
}

/// Stops an install before its first step when a path in the config has single
/// backslashes. Versions up to 0.4.9 took such a config, so their daemon runs
/// its fleets, and the new one would start on its defaults without them.
fn refuse_a_single_backslash(facts: &Facts) -> anyhow::Result<()> {
    if !facts.config_kept {
        return Ok(());
    }
    let file = facts.data.join("daifuku.json");
    let text = std::fs::read(&file).and_then(|b| config::decode(&b));
    match text.ok().and_then(|t| single_backslash_note(&file, &t)) {
        Some(note) => bail!("{note}"),
        None => Ok(()),
    }
}

/// What to mend in the config `text` of `file` before an update; `None` for
/// one without a single backslash in a path.
fn single_backslash_note(file: &Path, text: &str) -> Option<String> {
    match Config::from_json(text) {
        Err(e @ config::ConfigError::SingleBackslash { .. }) => Some(format!(
            "not installed, nothing was changed: {}, {e}",
            file.display()
        )),
        _ => None,
    }
}

/// The line that ends an install, from the config kept, `--no-start` and
/// whether the daemon started. `None` when there is no fleet to open.
fn first_fleet_line(
    kept: &Result<Config, String>,
    no_start: bool,
    started: bool,
    terminal: bool,
) -> Option<String> {
    let elevated_kept = matches!(kept, Ok(c) if c.elevated);
    let line = match kept.as_ref().map(how_to_open) {
        // An elevated daemon waits for the logon task at the next sign-in;
        // an ordinary one is started on demand by `daifuku open` or a hook.
        Ok(Some(how)) if no_start && elevated_kept => {
            format!("After your next sign-in, {how} to open your first fleet.")
        }
        // A key does nothing while the daemon that registers it is not running.
        Ok(Some(_)) if no_start || !started => {
            "Run `daifuku open` to start the daemon and your first fleet.".to_owned()
        }
        // The ordinary daemon has no logon task, so no key works before
        // something starts it.
        Ok(Some(how)) if !elevated_kept && how.starts_with("press ") => format!(
            "To open your first fleet, {how}.\nAfter you sign in to Windows again, run `daifuku open` once: the keys work from then on."
        ),
        Ok(Some(how)) => format!("To open your first fleet, {how}."),
        Ok(None) => return None,
        Err(e) => {
            return Some(format!(
                "The config does not read, so the daemon runs on its defaults: {e}"
            ));
        }
    };
    let line = if kept.as_ref().is_ok_and(asks_for_trust) {
        format!("{SET_A_FOLDER}\n{line}")
    } else {
        line
    };
    // No key and no command opens anything without it.
    Some(if terminal {
        line
    } else {
        format!("Install Windows Terminal first.\n{line}")
    })
}

/// What to do before a first fleet that [`asks_for_trust`].
const SET_A_FOLDER: &str = "Give your fleet a folder first: run `daifuku config` and set `\"directory\": \"C:\\\\src\\\\app\",` in the fleet, with your own folder and every backslash twice. Without one its terminals start in your profile folder, and Claude Code asks in each of them whether you trust it.";

/// Whether the first fleet runs Claude Code in the profile folder, the one
/// folder whose trust Claude Code does not remember.
fn asks_for_trust(config: &Config) -> bool {
    config.fleets.first().is_some_and(|f| {
        f.directory.is_none()
            && f.command
                .as_deref()
                .and_then(|c| c.split_whitespace().next())
                .is_some_and(|program| program.eq_ignore_ascii_case("claude"))
    })
}

/// Why an ordinary terminal cannot install, and the ways that ask for the
/// permission themselves first.
const INSTALL_NEEDS: &str = "installing needs administrator rights: double-click daifuku.exe, which asks Windows for them, or run this in an administrator terminal (press Win+X and choose Terminal (Admin), or Windows PowerShell (Admin) on Windows 10)";

/// [`INSTALL_NEEDS`] for uninstall.
const UNINSTALL_NEEDS: &str = "uninstalling needs administrator rights: uninstall Daifuku in Settings > Apps > Installed apps, which asks Windows for them, or run this in an administrator terminal (press Win+X and choose Terminal (Admin), or Windows PowerShell (Admin) on Windows 10)";

/// What uninstall says when [`daemon_out_of_reach`] finds one.
const ON_THE_DESKTOP: &str = "Daifuku runs on the desktop you are signed in to, where this terminal cannot stop it, as over SSH. Nothing was removed: uninstall from an administrator terminal on that desktop, or sign out there first";

/// Whether a daemon of this user runs in another Windows session. Its pipes
/// carry that session's number, so no request to stop reaches it from here,
/// and an uninstall would leave it running without its files.
fn daemon_out_of_reach() -> bool {
    let here = process::session();
    local::daemon_in(
        process::snapshot()
            .values()
            .map(|p| (p.pid, p.name.as_str())),
        |pid| {
            out_of_reach(process::session_of(pid), here, || {
                process::runs_as_this_user(pid)
            })
        },
    )
}

/// Whether a daemon in `session` is out of reach from the session `here` and
/// this user's, which `mine` says. Another user's stays theirs to run.
fn out_of_reach(session: Option<u32>, here: u32, mine: impl FnOnce() -> Option<bool>) -> bool {
    session.is_some_and(|s| s != here) && mine() == Some(true)
}

/// What [`refuse_another_account`] says, ending in `fix`.
fn another_account(fix: &str) -> String {
    format!(
        "Daifuku needs an account that is an administrator itself, and this runs as another account than the one signed in, as it does when a standard user's prompt takes an administrator's password, or under Windows Administrator protection, which Daifuku does not support: {fix}"
    )
}

/// Refuses to go on as another account than the one signed in, saying to do
/// `fix` instead.
///
/// A standard user's prompt answered with an administrator's password runs
/// this as the administrator: the task, the hooks and the settings would all
/// be theirs. An install would give the user at the desktop nothing, and an
/// uninstall would leave them a logon task and hooks that call a program
/// that is gone. Windows 11's Administrator protection does the same to
/// every administrator terminal: it runs as a hidden account of its own.
fn refuse_another_account(fix: &str) -> anyhow::Result<()> {
    if let Err(e) = process::as_shell_user(|| ())
        && e.kind() == std::io::ErrorKind::PermissionDenied
    {
        bail!(another_account(fix));
    }
    Ok(())
}

/// Runs one step of an install or an uninstall and says what it did; `false`
/// when it was to start the daemon and could not, or to remove hooks and left them.
fn run(step: &Step) -> anyhow::Result<bool> {
    match step {
        Step::StopDaemon => stop_daemon()?,
        Step::Binaries { exe, daemon, to } => {
            let daemon = daemon
                .as_ref()
                .context("daifukud.exe is missing next to this program")?;
            put_binaries(exe, daemon, to)?;
            println!("installed    {}", to.display());
        }
        Step::RepairDaemon { daemon, to } => {
            let Some(Daemon::Carried(bytes)) = daemon else {
                bail!(
                    "{} is missing, and this daifuku.exe carries none: run the downloaded daifuku.exe again",
                    to.display()
                );
            };
            retrying(to, || std::fs::write(to, bytes))?;
            println!("repaired     {}", to.display());
        }
        Step::AppEntry { values } => match apps::write(values) {
            Ok(()) => println!("listed       in Settings > Apps > Installed apps"),
            Err(e) => println!(
                "not listed   in Settings > Apps > Installed apps: {}",
                config::io_reason(&e)
            ),
        },
        Step::NoteUser { file, profile, .. } => {
            if let Err(e) = users::note(file, profile) {
                println!(
                    "not noted    that you have Daifuku, so another user's uninstall may remove it: {}",
                    config::io_reason(&e)
                );
            }
        }
        Step::KeepProgram { dir, sid, other } => {
            let note = users::note_of(dir, sid);
            if let Err(e) = users::leave(&note) {
                println!(
                    "left         {} ({})",
                    note.display(),
                    config::io_reason(&e)
                );
            }
            println!(
                "kept         {}: {}",
                dir.display(),
                program_kept(dir, other)
            );
        }
        Step::KeepShared { dir, sid, purge } => {
            if *purge {
                let gone = users::remove_own_files(dir, sid).map_err(|e| {
                    anyhow!(config::failed(
                        &format!("could not remove your files in {}", dir.display()),
                        &e
                    ))
                })?;
                if gone > 0 {
                    println!("removed      your saved state from {}", dir.display());
                }
            }
            println!("kept         {} (shared with another user)", dir.display());
        }
        Step::AddToPath { dir, .. } => match environment::add_to_machine_path(dir) {
            Ok(true) => {
                environment::broadcast_environment_change();
                println!("on PATH      {}", dir.display());
            }
            Ok(false) => println!("kept PATH    {}", dir.display()),
            Err(e) => println!(
                "PATH         {} not added: {}",
                dir.display(),
                config::io_reason(&e)
            ),
        },
        Step::DataFolder { dir, found, config } => {
            let aside = (*found == Some(false))
                .then(|| set_aside(dir))
                .transpose()
                .map_err(|e| {
                    anyhow!(
                        "{}; close what uses it and install again. The daemon is stopped, nothing else was changed",
                        config::failed(&format!("could not rename {}", dir.display()), &e)
                    )
                })?;
            if let Some(aside) = &aside {
                println!("set aside    {}", aside.display());
            }
            setup::harden_dir(dir).map_err(|e| {
                anyhow!(config::failed(
                    &format!("could not lock {}", dir.display()),
                    &e
                ))
            })?;
            if let Some(aside) = aside.filter(|_| *config) {
                // Asked again whose it is, of the file that is read.
                let copied = config_to_carry(&aside)
                    .and_then(|bytes| std::fs::write(dir.join("daifuku.json"), bytes));
                if let Err(e) = copied {
                    println!(
                        "config       not copied from {}: {}",
                        aside.display(),
                        config::io_reason(&e)
                    );
                }
            }
        }
        // Asked again: the folder may be a new one.
        Step::Config { file, writer, .. } => {
            if file.is_file() {
                println!("kept config  {}", file.display());
            } else {
                std::fs::write(file, starter_config()).map_err(|e| write_failed(file, &e))?;
                println!("wrote config {}", file.display());
            }
            if setup::others_may_write(file).unwrap_or(false) {
                println!(
                    "config       another account on this PC could change it until now: look through it with `daifuku config`, then run `daifuku install` again if it names accounts, for their hooks. Their Daifuku runs on the defaults from here on"
                );
            }
            match setup::secure_config(file, writer.as_deref()) {
                Ok(()) => {}
                // Only the right to edit it without a prompt is missing.
                Err(e) if writer.is_some() => println!(
                    "config       only administrators may change it ({}); `daifuku config` asks for permission",
                    config::io_reason(&e)
                ),
                Err(e) => {
                    return Err(anyhow!(config::failed(
                        &format!("could not lock {} to administrators", file.display()),
                        &e
                    )));
                }
            }
        }
        Step::RegisterTask {
            name,
            daemon,
            sid,
            data,
            elevated,
        } => {
            setup::create_task(name, &xml(&daemon.to_string_lossy(), sid, *elevated), data)
                .map_err(|e| anyhow!(config::failed("could not register the logon task", &e)))?;
            if *elevated {
                println!("logon task   {name}, elevated");
            } else {
                println!("logon task   {name}");
            }
        }
        Step::RemoveLegacyTask { sid } => remove_legacy_task(sid),
        Step::StartTask { name } => {
            setup::run_task(name)
                .map_err(|e| anyhow!(config::failed("could not start the daemon", &e)))?;
            println!("started      daifukud");
        }
        // Nothing is lost when this fails: the first command or hook starts
        // it, so the install carries on.
        Step::StartDaemon { daemon } => match process::start_detached(daemon) {
            Ok(()) => println!("started      daifukud"),
            Err(e) => {
                println!(
                    "not started  daifukud ({}); the first daifuku command or agent hook starts it",
                    config::io_reason(&e)
                );
                return Ok(false);
            }
        },
        Step::Hooks {
            agent,
            file,
            exe,
            instead,
            ..
        } => {
            if let Some(other) = instead {
                println!(
                    "hooks        {} reads {} ({}), which install does not write: copy Daifuku's hooks there from {}",
                    agent.name,
                    other.display(),
                    folder_variable(agent),
                    file.display()
                );
            }
            let mut updated = 0;
            let edited = edit_agent_file(file, |s| {
                updated = agents::update_hooks(s, exe);
                Ok(updated + agent.add_hooks(s, exe).map_err(|e| anyhow!(e))?)
            });
            match edited {
                Ok(0) => println!("hooks        {} already has them", agent.name),
                Ok(n) => {
                    if updated > 0 {
                        println!("hooks        updated {updated} in {}", file.display());
                    }
                    if n > updated {
                        println!("hooks        added {} to {}", n - updated, file.display());
                    }
                }
                Err(e) => println!(
                    "hooks        {} not changed: {}",
                    agent.name,
                    config::reason_chain(e.as_ref())
                ),
            }
        }
        Step::RemoveTask { name } => {
            let gone =
                |e: std::io::Error| anyhow!(config::failed("could not remove the logon task", &e));
            let was_there = setup::task_exists(name).map_err(gone)?;
            setup::delete_task(name).map_err(gone)?;
            if was_there {
                println!("removed      logon task");
            }
        }
        Step::RemoveHooks { agent, file, .. } => {
            if file.is_file() {
                match edit_agent_file(file, |s| Ok(agents::remove_hooks(s))) {
                    Ok(0) => {}
                    Ok(1) => println!("removed      1 hook from {}", file.display()),
                    Ok(n) => println!("removed      {n} hooks from {}", file.display()),
                    Err(e) => {
                        println!(
                            "hooks        {} not changed: {}",
                            agent.name,
                            config::reason_chain(e.as_ref())
                        );
                        return Ok(false);
                    }
                }
            }
        }
        Step::LeaveStatusLine { file } => {
            println!("left         {}: {STATUS_LINE_LEFT}", file.display());
        }
        Step::RemoveFromPath { dir, .. } => match environment::remove_from_machine_path(dir) {
            Ok(true) => {
                environment::broadcast_environment_change();
                println!("removed      {} from PATH", dir.display());
            }
            Ok(false) => {}
            Err(e) => println!(
                "left         {} on PATH ({})",
                dir.display(),
                config::io_reason(&e)
            ),
        },
        Step::RemoveBinaries { dir, .. } => {
            let (left, removed) = remove_binaries(dir, &std::env::temp_dir());
            match removed {
                Ok(()) => println!("removed      {}", dir.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    for file in &left {
                        println!("left         {}", file.display());
                    }
                    println!("left         {} ({})", dir.display(), config::io_reason(&e));
                }
            }
        }
        Step::RemoveAppEntry { .. } => match apps::remove() {
            Ok(true) => println!("removed      from Settings > Apps > Installed apps"),
            Ok(false) => {}
            Err(e) => println!(
                "left         in Settings > Apps > Installed apps ({})",
                config::io_reason(&e)
            ),
        },
        Step::LockKeptConfig { file, owner } => match setup::keep_config(file, owner) {
            Ok(()) => println!("config       {} no longer writable by you", file.display()),
            Err(e) => println!(
                "config       {} still writable by you ({})",
                file.display(),
                config::io_reason(&e)
            ),
        },
        Step::RemoveData { dir, .. } => {
            std::fs::remove_dir_all(dir).map_err(|e| {
                anyhow!(config::failed(
                    &format!("could not remove {}", dir.display()),
                    &e
                ))
            })?;
            println!("removed      {}", dir.display());
        }
        Step::KeepData { dir, what } => println!("kept         {}", kept_data(dir, what)),
    }
    Ok(true)
}

/// What a finished uninstall says of a data folder it kept: `daifuku` is gone
/// by then, so `--purge` is no way to remove it any more.
fn kept_data(dir: &Path, what: &str) -> String {
    format!(
        "{} ({what}; delete this folder to remove them)",
        dir.display()
    )
}

/// How to open the first fleet in `config`: its key, or the command when it
/// has none. `None` when there is no fleet.
fn how_to_open(config: &Config) -> Option<String> {
    let fleet = config.fleets.first()?;
    Some(match fleet.hotkey.as_ref().and_then(|h| h.parse().ok()) {
        Some(key) => format!("press {key}"),
        None => "run `daifuku open`".to_owned(),
    })
}

/// Uninstalls as [`uninstall_plan`] lists it. Returns whether the program is
/// gone: `false` when another user still has it.
pub fn uninstall(purge: bool) -> anyhow::Result<bool> {
    if !process::current_is_elevated() {
        bail!("{UNINSTALL_NEEDS}");
    }
    refuse_another_account("remove Daifuku signed in as the account that installed it")?;
    if daemon_out_of_reach() {
        bail!("{ON_THE_DESKTOP}");
    }
    let facts = Facts::gather()?;
    // No hook starts the daemon again from the folder being removed.
    let installing = setup::installing();
    let left = run_uninstall(&uninstall_plan(&facts, purge), run)?;
    drop(installing);
    if let Some(warning) = account_hooks_warning(&facts) {
        println!("\n{warning}");
    }
    let hooks = hooks_left(&left.hooks);
    if !hooks.is_empty() {
        println!("\n{}", hooks.join("\n"));
    }
    let shared = facts.installed && facts.other.is_some();
    // This program, moved aside because it runs, goes once it has exited.
    let moved = std::env::temp_dir().join(aside_name("daifuku.exe"));
    if !shared
        && moved.is_file()
        && let Some(system) = paths::system_dir()
        && let Some(args) = delete_after_exit(&moved, &system)
    {
        let cmd = system.join("cmd.exe");
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new(cmd)
            .raw_arg(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    if !left.data.is_empty() {
        bail!("{}", left.data.join("; "));
    }
    Ok(!shared)
}

/// What an uninstall's steps left for the user to take out by hand.
#[derive(Debug, Default)]
struct Left {
    /// The settings files whose hooks were not taken out.
    hooks: Vec<PathBuf>,
    /// Why each data folder that did not go stayed, with what to do.
    data: Vec<String>,
}

/// Runs an uninstall's `steps` with `run`; an error stops it, but for a data folder.
fn run_uninstall(
    steps: &[Step],
    mut run: impl FnMut(&Step) -> anyhow::Result<bool>,
) -> anyhow::Result<Left> {
    let mut left = Left::default();
    for step in steps {
        let done = match (run(step), step) {
            (Err(e), Step::RemoveData { .. }) => {
                left.data.push(format!("{e:#}; delete it by hand"));
                continue;
            }
            (done, _) => done?,
        };
        if let (false, Step::RemoveHooks { file, .. }) = (done, step) {
            left.hooks.push(file.clone());
        }
    }
    Ok(left)
}

/// The lines that end an uninstall for each settings file whose hooks stayed.
fn hooks_left(files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .map(|f| {
            format!(
                "{} was left as it was: delete any hook in it that runs daifuku.exe by hand",
                f.display()
            )
        })
        .collect()
}

/// The arguments for a `cmd.exe` without a window that deletes `file` once
/// no process runs it any more: tried every second or so for about a
/// minute, which covers the window Settings opened staying up to be read.
/// `None` for a path with a `%` in it, which `cmd` would read as a variable;
/// such a file goes at the next restart.
fn delete_after_exit(file: &Path, system: &Path) -> Option<String> {
    let file = file.display().to_string();
    // By its full path: cmd looks in its current folder, the user's temp, first.
    let ping = system.join("PING.EXE").display().to_string();
    if file.contains('%') || ping.contains('%') {
        return None;
    }
    // ping is the one wait cmd offers that needs no console input.
    Some(format!(
        "/d /c for /l %i in (1,1,60) do (\"{ping}\" -n 2 127.0.0.1 >nul & del /f /q \"{file}\" 2>nul & if not exist \"{file}\" exit)"
    ))
}

/// The name a binary that cannot be deleted while it runs is moved aside
/// under.
fn aside_name(name: &str) -> String {
    format!("{}{}-{name}", setup::OLD_PREFIX, std::process::id())
}

/// Whether both programs are in Program Files.
pub fn is_installed() -> bool {
    paths::install_dir().is_some_and(|d| BINARIES.iter().all(|b| d.join(b).is_file()))
}

/// What `daifuku status` reads on this PC from a terminal that is not
/// elevated: files, the registry, the process list and Task Scheduler.
/// Nothing in it opens the daemon's pipes.
pub struct Here;

impl local::Probe for Here {
    fn installed(&self) -> bool {
        is_installed()
    }

    /// This program's version when it is the installed copy, else the one
    /// install wrote into the entry in Settings > Apps.
    fn installed_version(&self) -> Option<String> {
        let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
        let this_one = paths::install_dir()
            .zip(std::env::current_exe().ok())
            .is_some_and(|(dir, exe)| same(&dir.join(BINARIES[0]), &exe));
        if this_one {
            Some(env!("CARGO_PKG_VERSION").to_owned())
        } else {
            apps::text("DisplayVersion")
        }
    }

    fn daemon_running(&self) -> bool {
        let session = process::session();
        local::daemon_in(
            process::snapshot()
                .values()
                .map(|p| (p.pid, p.name.as_str())),
            |pid| process::session_of(pid) == Some(session),
        )
    }

    /// This user's task, or the one task earlier installs shared when it
    /// runs for this user.
    fn logon_task(&self) -> bool {
        let Some(sid) = setup::user_sid() else {
            return false;
        };
        setup::task_exists(&task_name(&sid)).is_ok_and(|found| found)
            || setup::task_xml(LEGACY_TASK_NAME)
                .ok()
                .flatten()
                .is_some_and(|definition| {
                    runs_for(
                        &task_users(&definition),
                        &sid,
                        this_account().as_deref(),
                        this_machine().as_deref(),
                    )
                })
    }

    fn config_file(&self) -> Option<PathBuf> {
        paths::config_file()
    }

    fn read(&self, file: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(file)
    }
}

/// Hands each finding to `report` as it is made, and returns whether every
/// check passed.
struct Doctor<'a> {
    ok: bool,
    report: &'a mut dyn FnMut(Finding),
}

impl Doctor<'_> {
    fn check(&mut self, good: bool, label: &str, fix: &str) {
        self.ok &= good;
        (self.report)(Finding::Check {
            name: label.to_owned(),
            fix: (!good).then(|| fix.to_owned()),
        });
    }

    fn note(&mut self, text: &str) {
        (self.report)(Finding::Note(text.to_owned()));
    }
}

/// Checks everything that can stop Daifuku from working, and says what to do
/// about each problem. Each finding goes to `report` as it is made; the
/// result says whether every check passed.
pub fn doctor(report: &mut dyn FnMut(Finding)) -> bool {
    let mut doctor = Doctor { ok: true, report };

    doctor.check(
        is_installed(),
        "installed in Program Files",
        "double-click the downloaded daifuku.exe, or run `daifuku install` from an administrator terminal",
    );
    // The hooks call `daifuku` by its full path, so nothing else would show
    // that a terminal cannot find it by name.
    let on_path = paths::install_dir().is_some_and(|d| {
        environment::machine_path().is_ok_and(|p| path_list::contains(&p, &d.to_string_lossy()))
    });
    doctor.check(
        on_path,
        "Program Files folder on the machine PATH",
        "run `daifuku install` again",
    );
    // No file is the default config; a file that cannot be read is not.
    let config = paths::config_file().map(|p| {
        match setup::read_config(&p).and_then(|b| config::decode(&b)) {
            Ok(text) => Config::from_json(&text).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {}", p.display(), config::io_reason(&e))),
        }
    });
    // Whether the config asks for an elevated daemon. Only an elevated daemon
    // keeps a logon task; the ordinary one starts on demand, so a missing
    // task is no fault there.
    let wants_elevated = matches!(&config, Some(Ok(c)) if c.elevated);
    let task = setup::user_sid().map(|sid| task_name(&sid));
    let to_elevate = elevate_fix(paths::data_dir().is_some_and(|d| config_locked(&d)));
    let registered = wants_elevated
        && task
            .as_deref()
            .is_some_and(|t| setup::task_exists(t).is_ok_and(|found| found));
    if wants_elevated {
        doctor.check(registered, "logon task registered", to_elevate);
    }
    let task = task.unwrap_or_else(|| task_name("<your SID>"));
    doctor.check(
        terminal::find().is_some(),
        "Windows Terminal found",
        "winget install Microsoft.WindowsTerminal",
    );

    match &config {
        Some(Ok(c)) => {
            doctor.check(true, "config valid", "");
            let note = admin_without_elevation(c);
            doctor.check(
                note.is_none(),
                "administrator fleets have an elevated daemon",
                note.as_deref().unwrap_or_default(),
            );
            // Asked as the user, whose drive letters an administrator
            // terminal does not have.
            let missing = missing_folders(c, |d| {
                process::as_shell_user(|| d.is_dir()).unwrap_or_else(|_| d.is_dir())
            });
            doctor.check(
                missing.is_empty(),
                "the folder of every fleet is there",
                &format!(
                    "there is no folder {}: create it or change \"directory\" with `daifuku config`; until then its terminals start in your profile folder",
                    missing.join(", nor ")
                ),
            );
            // Claims are kept by id: a second task with the same id is
            // never handed out, and nothing else would say so.
            let backlogs: Vec<_> = c
                .fleets
                .iter()
                .filter_map(|f| f.backlog.as_deref())
                .collect();
            if !backlogs.is_empty() {
                let repeated: Vec<String> = backlogs
                    .iter()
                    .filter_map(|path| {
                        let text = std::fs::read(path)
                            .ok()
                            .and_then(|b| config::decode(&b).ok())?;
                        let ids = daifuku_core::backlog::repeated_ids(
                            &daifuku_core::backlog::parse(&text),
                        );
                        if ids.is_empty() {
                            return None;
                        }
                        Some(format!("{}: {}", path.display(), ids.join(", ")))
                    })
                    .collect();
                doctor.check(
                    repeated.is_empty(),
                    "backlog task ids are unique",
                    &format!(
                        "give each task its own id; only the first of each goes out ({})",
                        repeated.join("; ")
                    ),
                );
            }
        }
        Some(Err(e)) => doctor.check(false, "config valid", e),
        None => doctor.check(false, "config valid", "no ProgramData folder"),
    }

    // The hooks must all be there and call the installed copy: a hook left
    // calling an older or deleted one reports nothing.
    let exe = paths::install_dir()
        .map(|d| d.join("daifuku.exe").to_string_lossy().into_owned())
        .unwrap_or_default();
    // In the file the agent reads, which its variable may move out of the
    // one install writes.
    let profile = paths::profile_dir();
    for HookFile {
        agent,
        file,
        account,
        instead,
    } in hook_files().0
    {
        let variable = folder_variable(agent);
        let read = instead.as_deref().unwrap_or(&file);
        if (agent.name == CODEX.name || account.is_some())
            && !read.parent().is_some_and(Path::is_dir)
        {
            if let Some(account) = &account {
                doctor.note(&format!(
                    "{} has not signed in to account `{account}` yet: {} is not there",
                    agent.name,
                    read.parent().unwrap_or(read).display()
                ));
            }
            continue;
        }
        let fix = hooks_fix(agent, read, &exe, profile.as_deref()).map(|fix| match &instead {
            Some(other) => format!(
                "{variable} points {} at {}, which `daifuku install` does not write: copy Daifuku's hooks there from {}",
                agent.name,
                other.display(),
                file.display()
            ),
            None => fix,
        });
        let label = match &account {
            Some(account) => format!(
                "{} hooks present and current for account `{account}`",
                agent.name
            ),
            None => format!("{} hooks present and current", agent.name),
        };
        doctor.check(fix.is_none(), &label, fix.as_deref().unwrap_or_default());
    }

    let reached = send(Pipe::Hook, "{}\n", Duration::from_millis(200));
    let running = reached.is_ok();
    let start_fix = if matches!(status_reply(reached), StatusReply::Stranger) {
        stranger_fix(wants_elevated, &task)
    } else if wants_elevated && !registered {
        // No task to run yet.
        to_elevate.to_owned()
    } else if wants_elevated {
        format!("sign out and in, or `schtasks /Run /TN {task}`")
    } else {
        "run `daifuku reload`, which starts it".to_owned()
    };
    doctor.check(running, "daemon running", &start_fix);

    let elevated = process::current_is_elevated();
    // As long as the daemon may stay busy on the config it runs.
    let busy_limit = match &config {
        Some(Ok(c)) => config::busy_limit(c),
        _ => BUSY_LIMIT,
    };
    // The daemon's own logs, once its answer tells whether it runs elevated.
    let mut logs_elevated = wants_elevated;
    if running {
        let mut told = false;
        let start = Instant::now();
        let reply = patient_status(
            busy_limit,
            || start.elapsed(),
            || {
                let reply = status_reply(
                    to_line(&Request::Status)
                        .map_err(std::io::Error::other)
                        .and_then(|l| send(Pipe::Control, &l, Duration::from_secs(2))),
                );
                if matches!(reply, StatusReply::Busy) && !std::mem::replace(&mut told, true) {
                    doctor.note(&format!(
                        "{BUSY_NOTE}: waiting for it, and calling it stuck only after {} seconds",
                        busy_limit.as_secs()
                    ));
                }
                reply
            },
        );
        let status = match &reply {
            StatusReply::Status(s) => Some(s.elevated),
            _ => None,
        };
        let refused = matches!(reply, StatusReply::Refused);
        let asked = match &config {
            Some(Ok(c)) => Some(c.elevated),
            _ => None,
        };
        let rights = config::rights_as_asked(asked, status, refused, elevated);
        logs_elevated = config::logs_elevated(wants_elevated, status, refused, elevated);
        // From an ordinary terminal only a mismatch is said; the note below follows in any case.
        if let Some(ok) = rights.filter(|&ok| !ok || status.is_some()) {
            doctor.check(
                ok,
                "daemon rights as the config asks",
                &rights_fix(!wants_elevated, &task, to_elevate),
            );
        }
        match reply {
            StatusReply::Status(s) => {
                doctor.check(
                    s.version == env!("CARGO_PKG_VERSION"),
                    "daemon up to date",
                    &format!(
                        "the daemon runs {} and this daifuku is {}: run `daifuku install` from the newer one, which also restarts the daemon",
                        s.version,
                        env!("CARGO_PKG_VERSION")
                    ),
                );
                let refused = refused_hotkeys(&s.hotkeys);
                doctor.check(
                    refused.is_empty(),
                    "hotkeys registered",
                    &format!(
                        "another program holds {}; pick others in the config",
                        refused.join(", ")
                    ),
                );
                let lacking = lacking_agents(&s.terminals);
                doctor.check(
                    lacking.is_empty(),
                    "every terminal Daifuku opened for an agent runs one",
                    &lacking_fix(&s.terminals),
                );
            }
            StatusReply::Busy | StatusReply::Stuck => doctor.check(
                false,
                "daemon answers",
                &stuck_fix(process::session(), wants_elevated, &task, busy_limit),
            ),
            // An elevated daemon answers only an administrator terminal.
            StatusReply::Refused if !elevated => doctor.note(
                "the daemon runs elevated and answers only an administrator terminal: run doctor from one to check its rights and hotkeys too",
            ),
            StatusReply::Refused | StatusReply::Stranger => doctor.check(
                false,
                "daemon answers",
                &stranger_fix(wants_elevated, &task),
            ),
            StatusReply::Silent => doctor.check(
                false,
                "daemon answers",
                &format!(
                    "restart it: `daifuku stop`, then {}",
                    start_again(wants_elevated, &task)
                ),
            ),
        }
    }
    if let Some(logs) = paths::log_dir(logs_elevated) {
        (doctor.report)(Finding::Logs(logs.display().to_string()));
    }
    doctor.ok
}

/// What to do so that `file` holds all of `agent`'s hooks, calling `exe`, or
/// `None` when it does. Running install is the answer, except for a file
/// install leaves alone: one behind a link out of `profile`, or one it cannot
/// read as settings. Install would only refuse it again.
fn hooks_fix(agent: &Agent, file: &Path, exe: &str, profile: Option<&Path>) -> Option<String> {
    let missing = match read_settings(file) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(mut s) => {
                let updated = agents::update_hooks(&mut s, exe);
                agent
                    .add_hooks(&mut s, exe)
                    .map(|added| updated + added)
                    .map_err(|e| {
                        format!(
                            "{}: {e}; repair it, then run `daifuku install`",
                            file.display()
                        )
                    })
            }
            Err(_) => Err(format!(
                "{} is not valid JSON: repair it, then run `daifuku install`",
                file.display()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(1),
        Err(e) => Err(format!(
            "could not read {}: {}",
            file.display(),
            config::io_reason(&e)
        )),
    };
    match missing {
        Ok(0) => None,
        _ if profile.is_some_and(|p| !stays_inside(file, p)) => Some(format!(
            "{} leads outside your profile, which `daifuku install` leaves alone: make it a real file in your profile, then run `daifuku install`",
            file.display()
        )),
        Ok(_) => Some("run `daifuku install`".to_owned()),
        Err(fix) => Some(fix),
    }
}

/// What came back when doctor asked the daemon for its status.
#[derive(Debug)]
enum StatusReply {
    /// The status.
    Status(Status),
    /// Nothing yet: another command, such as opening a fleet, holds the one
    /// control pipe.
    Busy,
    /// Busy on every ask for [`BUSY_LIMIT`]: one command has held the
    /// daemon longer than any should.
    Stuck,
    /// Windows refused the pipe. From a terminal that is not elevated, the
    /// daemon is: its pipe admits only elevated processes. An administrator
    /// terminal every daemon of this user lets in, so there the pipe is
    /// someone else's.
    Refused,
    /// The pipe client turned the server away: the process on the pipe is
    /// neither an elevated one nor one of this user's.
    Stranger,
    /// No answer, or one that does not read.
    Silent,
}

/// How many times stop asks a busy daemon. Each ask waits up to two seconds
/// for the pipe, so this is about twenty: opening a fleet takes a few.
const BUSY_TRIES: usize = 10;

/// How the note about that wait starts. `doctor --json` prints its report at
/// the end, so it writes this note to standard error while it waits.
pub const BUSY_NOTE: &str = "daemon busy with another command, such as opening a fleet";

/// How long doctor waits for a busy daemon before it counts it as stuck: as
/// long as the daemon lets one command run, so the largest fleet, each of
/// whose terminals may take its whole show timeout, has opened by then. The
/// least it waits, and all it waits when the config does not read; a config
/// whose fleets open more gets [`config::busy_limit`].
const BUSY_LIMIT: Duration = config::SHOW_TIMEOUT
    .saturating_mul(config::MAX_FLEET)
    .saturating_add(Duration::from_secs(30));

/// The command that starts the daemon again after it is ended: an ordinary
/// one on demand, an elevated one through its logon task `task`.
fn start_again(wants_elevated: bool, task: &str) -> String {
    if wants_elevated {
        format!("`schtasks /Run /TN {task}`")
    } else {
        "`daifuku reload`".to_owned()
    }
}

/// What to do about a daemon stuck in one command for over `limit`, in Remote
/// Desktop session `session`. An ordinary daemon is started again on demand,
/// an elevated one through its logon task `task`.
///
/// It ends only the daemon of this session. The pipes are per session, so
/// each session holds at most one daemon, the signed-in user's, while another
/// person signed in at the same time has their own in their own session. By
/// image name alone it would end theirs too. Not by `%USERNAME%`, which
/// PowerShell does not expand and which would also reach the same user's
/// daemon in another session, nor by process id: the stuck daemon does not
/// answer to say its own.
fn stuck_fix(session: u32, wants_elevated: bool, task: &str, limit: Duration) -> String {
    format!(
        "it has been busy with one command for over {} seconds, longer than opening the largest fleet takes: restart it with `taskkill /F /FI \"SESSION eq {session}\" /IM daifukud.exe`, then {}",
        limit.as_secs(),
        start_again(wants_elevated, task),
    )
}

/// Whether only administrators may change the config in the data folder
/// `data`, and the folder: then one install trusts it with elevation. Install
/// and doctor both ask this. What cannot be read counts as open.
fn config_locked(data: &Path) -> bool {
    matches!(setup::is_locked(data), Ok(true))
        && matches!(
            setup::config_is_locked(&data.join("daifuku.json")),
            Ok(true)
        )
}

/// How to get the elevated daemon the config asks for, whose file is `locked`
/// to administrators or not yet.
const fn elevate_fix(locked: bool) -> &'static str {
    if locked {
        "run `daifuku install` from an administrator terminal, which registers the logon task and starts the elevated daemon through it"
    } else {
        config::TWO_INSTALLS
    }
}

/// What to do about a daemon that runs `elevated` while the config asks for
/// the other, whose logon task is `task`; `to_elevate` as [`elevate_fix`]
/// says it.
fn rights_fix(elevated: bool, task: &str, to_elevate: &str) -> String {
    if elevated {
        format!(
            "it runs elevated, which the config does not ask for: run `daifuku install` again, which stops it, removes the logon task {task} if there is one and starts it with your own rights; or set \"elevated\": true to keep it"
        )
    } else {
        format!(
            "the config says \"elevated\": true, but it runs with your own rights: {to_elevate}. It then starts through the logon task {task}, not by hand"
        )
    }
}

/// Asks with `ask` until the answer is not [`StatusReply::Busy`], until
/// `waited` says `limit` has passed; busy every time is [`StatusReply::Stuck`].
fn patient_status(
    limit: Duration,
    waited: impl Fn() -> Duration,
    mut ask: impl FnMut() -> StatusReply,
) -> StatusReply {
    loop {
        match ask() {
            StatusReply::Busy => {}
            other => return other,
        }
        if waited() >= limit {
            return StatusReply::Stuck;
        }
    }
}

/// What to do about another account's process that answers in the daemon's
/// place.
fn stranger_fix(wants_elevated: bool, task: &str) -> String {
    format!(
        "{}: end it, then {}",
        daifuku_win::pipe::NOT_THE_DAEMON,
        start_again(wants_elevated, task)
    )
}

/// Reads what [`send`] returned for `status`. A wait that timed out is how
/// it reports a daemon busy with another command.
fn status_reply(reply: std::io::Result<Option<String>>) -> StatusReply {
    match reply {
        Ok(Some(line)) => match from_line::<Response>(&line) {
            Ok(Response::Status(s)) => StatusReply::Status(s),
            // Withdrawn after half a minute in the queue: asked again until doctor's limit.
            Ok(Response::Error { message }) if message == daifuku_core::protocol::WAS_BUSY => {
                StatusReply::Busy
            }
            _ => StatusReply::Silent,
        },
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => StatusReply::Busy,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Windows says why with a code; the client's own refusal has none.
            if e.raw_os_error().is_some() {
                StatusReply::Refused
            } else {
                StatusReply::Stranger
            }
        }
        _ => StatusReply::Silent,
    }
}

/// What to do about each terminal Daifuku opened that lacks the agent it
/// was opened for, as `status` tells it.
fn lacking_agents(terminals: &[daifuku_core::protocol::TerminalStatus]) -> Vec<String> {
    terminals
        .iter()
        .filter_map(|t| {
            let problem = t.problem.as_deref()?;
            let name = t
                .label
                .clone()
                .unwrap_or_else(|| format!("{:#010x}", t.window));
            Some(format!(
                "{name}: {problem}; close it with `daifuku close --terminal {}`",
                crate::shell_word(&name)
            ))
        })
        .collect()
}

/// [`lacking_agents`] as one text, with what to try first when no agent ever
/// came: closing and opening again would only give the same terminal.
fn lacking_fix(terminals: &[daifuku_core::protocol::TerminalStatus]) -> String {
    let mut fix = lacking_agents(terminals).join("; ");
    if terminals
        .iter()
        .any(|t| t.problem.as_deref() == Some(daifuku_core::protocol::NEVER_REPORTED))
    {
        fix.push_str(". Look at the terminal first: if it says that its command was not found, install that agent or set the fleet's `command` with `daifuku config`; if it asks a question, answer it");
    }
    fix
}

/// Each fleet of `config` whose folder is not there, for doctor: its
/// terminals start in the user's profile, which nothing else shows to someone
/// who opens it with its key.
fn missing_folders(config: &Config, exists: impl Fn(&Path) -> bool) -> Vec<String> {
    config
        .fleets
        .iter()
        .filter_map(|f| {
            let folder = f.directory.as_ref()?.to_string_lossy();
            let gone = (1..=f.count)
                .map(|n| PathBuf::from(folder.replace("{n}", &n.to_string())))
                // The daemon and doctor look for any other from different places.
                .find(|d| !(d.is_absolute() && exists(d)))?;
            Some(format!("{} of fleet `{}`", gone.display(), f.name))
        })
        .collect()
}

/// The combinations the daemon's status lists as refused. Matched on the
/// whole ending the daemon writes, so a fleet named `refused` is not one.
fn refused_hotkeys(hotkeys: &[String]) -> Vec<&str> {
    hotkeys
        .iter()
        .filter_map(|h| h.strip_suffix(": refused, another program holds it"))
        .collect()
}

/// Removes the one task per machine that earlier installs registered, when
/// it runs for this user, and says so. Another user's stays: it is their
/// autostart until they install again. When Task Scheduler cannot be asked
/// for it, it is reported as left, with the reason.
fn remove_legacy_task(sid: &str) {
    let definition = match setup::task_xml(LEGACY_TASK_NAME) {
        Ok(Some(definition)) => definition,
        Ok(None) => return,
        Err(e) => {
            println!("left         logon task {LEGACY_TASK_NAME}: {e}");
            return;
        }
    };
    if !runs_for(
        &task_users(&definition),
        sid,
        this_account().as_deref(),
        this_machine().as_deref(),
    ) {
        return;
    }
    match setup::delete_task(LEGACY_TASK_NAME) {
        Ok(()) => println!("removed      logon task {LEGACY_TASK_NAME} of an earlier install"),
        Err(e) => println!(
            "left         logon task {LEGACY_TASK_NAME}: {}",
            config::io_reason(&e)
        ),
    }
}

/// Whether the task earlier installs shared, as [`setup::task_xml`] gave it
/// back, may run for the user with SID `sid`, whose account is `account`, on
/// the machine named `machine`. When Task Scheduler could not be asked that
/// is unknown, so it may.
fn legacy_task_for(
    definition: &std::io::Result<Option<String>>,
    sid: &str,
    account: Option<&str>,
    machine: Option<&str>,
) -> bool {
    match definition {
        Ok(Some(definition)) => runs_for(&task_users(definition), sid, account, machine),
        Ok(None) => false,
        Err(_) => true,
    }
}

/// This account as `DOMAIN\name`, the other way a task may name its user.
fn this_account() -> Option<String> {
    let domain = std::env::var("USERDOMAIN").ok()?;
    let name = std::env::var("USERNAME").ok()?;
    Some(format!(r"{domain}\{name}"))
}

/// This machine's name, the domain of its local accounts.
fn this_machine() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// Whether a task whose XML names `users` runs for the user with SID `sid`,
/// whose account is `account`, `DOMAIN\name`, on the machine named
/// `machine`. A user named without a domain is this machine's. One that names
/// no user, or anyone else, does not.
fn runs_for(users: &[String], sid: &str, account: Option<&str>, machine: Option<&str>) -> bool {
    let is_account = |u: &str| {
        let named = if u.contains('\\') {
            Some(u.to_owned())
        } else {
            machine.map(|m| format!(r"{m}\{u}"))
        };
        account
            .zip(named)
            .is_some_and(|(a, n)| n.eq_ignore_ascii_case(a))
    };
    !users.is_empty()
        && users
            .iter()
            .all(|u| u.eq_ignore_ascii_case(sid) || is_account(u))
}

/// Asks with `ask` until the pipe is no longer busy, at most `tries` times;
/// whether the request went through.
fn ask_to_stop(tries: usize, mut ask: impl FnMut() -> std::io::Result<Option<String>>) -> bool {
    for _ in 0..tries {
        match ask() {
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            // Taken up too late, the daemon did nothing and is busy as well.
            Ok(Some(reply)) if was_busy(&reply) => {}
            other => return other.is_ok(),
        }
    }
    false
}

/// Whether `reply` is the daemon's answer to a command it did not take up in time.
fn was_busy(reply: &str) -> bool {
    matches!(from_line::<Response>(reply), Ok(Response::Error { message }) if message == WAS_BUSY)
}

/// What install and uninstall say when the daemon stayed busy and did not stop.
const STILL_BUSY: &str = "the daemon is busy with another command, such as opening a fleet, and did not stop; nothing was changed, try again in a moment, and if it stays busy, run `daifuku doctor`";

/// Whether a daemon that was not `asked` to stop is still there, as its hook
/// pipe that `answers` tells: then nothing may be replaced or removed under it.
fn still_running(asked: bool, answers: impl FnOnce() -> bool) -> bool {
    !asked && answers()
}

/// Asks a running daemon to stop and waits a moment for it to exit; an
/// error when it stayed busy and still runs.
fn stop_daemon() -> anyhow::Result<()> {
    let Ok(line) = to_line(&Request::Stop) else {
        return Ok(());
    };
    // A daemon busy with another command is still asked, as doctor does.
    let asked = ask_to_stop(BUSY_TRIES, || {
        send(Pipe::Control, &line, Duration::from_secs(2))
    });
    if still_running(asked, || {
        match send(Pipe::Hook, "{}\n", Duration::from_millis(200)) {
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::TimedOut,
        }
    }) {
        bail!(STILL_BUSY);
    }
    if !asked {
        return Ok(());
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if send(Pipe::Hook, "{}\n", Duration::from_millis(50)).is_err() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Deletes the installed binaries and then their folder, and returns the
/// files that stayed and what became of the folder.
///
/// A program that runs cannot be deleted, only renamed: this one, run from
/// there, or a daemon that did not stop. Such a file is moved into `aside`,
/// the temp folder, so the folder can still go, and Windows deletes it at
/// the next restart if nothing has before: uninstall deletes this program
/// there once it has exited.
/// When `aside` is on another drive, the file is renamed next to the folder
/// instead, under a name of its own, and Windows deletes that name at the
/// next restart. Never the install path itself: an install before the
/// restart would lose its new files. Tried on every file that will not go,
/// not just on this program's own path, which may be spelled in another
/// case or as a short name.
fn remove_binaries(dir: &Path, aside: &Path) -> (Vec<PathBuf>, std::io::Result<()>) {
    let mut left = Vec::new();
    // Old binaries an install renamed aside go first; one a program still
    // runs from is moved as the binaries are.
    let _ = setup::remove_old_binaries(dir);
    // Whoever is still in it has no account here any more.
    let _ = std::fs::remove_dir_all(dir.join(users::FOLDER));
    let old = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with(setup::OLD_PREFIX).then_some(name)
        });
    let names: Vec<String> = BINARIES.iter().map(|&b| b.to_owned()).chain(old).collect();
    for name in &names {
        let file = dir.join(name);
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            let old = aside_name(name);
            if std::fs::rename(&file, aside.join(&old)).is_ok() {
                // In case it still runs when the temp folder is cleaned.
                let _ = setup::delete_at_restart(&aside.join(&old));
                continue;
            }
            let beside = dir.parent().map(|p| p.join(&old));
            match beside {
                Some(b) if std::fs::rename(&file, &b).is_ok() => {
                    let _ = setup::delete_at_restart(&b);
                }
                _ => left.push(file),
            }
        }
    }
    (left, std::fs::remove_dir(dir))
}

/// Copies `exe` into `to` as `daifuku.exe`, whatever the download was
/// called, and puts the daemon next to it as `daifukud.exe`: writes out the
/// one `exe` carries, or copies the file next to it. Old binaries an earlier
/// install renamed aside are deleted first, where nothing runs from them any
/// more.
///
/// Only the program is renamed aside when it runs: the daemon was told to
/// stop, and one that still holds its file after the wait has not stopped,
/// so the install fails rather than start a second daemon beside it.
fn put_binaries(exe: &Path, daemon: &Daemon, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to).map_err(|e| write_failed(to, &e))?;
    let _ = setup::remove_old_binaries(to);
    let [program, daemon_file] = BINARIES.map(|name| to.join(name));
    replacing(&program, |file| std::fs::copy(exe, file).map(drop))?;
    match daemon {
        Daemon::Carried(bytes) => retrying(&daemon_file, || std::fs::write(&daemon_file, bytes)),
        Daemon::Beside(file) => {
            retrying(&daemon_file, || std::fs::copy(file, &daemon_file).map(drop))
        }
    }
}

/// Runs `write`, which makes the file it is given, on `to`, and when `to`
/// cannot be written because a program runs from it, swaps the new file in
/// instead. A program that runs can be renamed on its drive though not
/// written or deleted, and it goes on running from the new name: every peer
/// terminal's group job runs from `daifuku.exe` for as long as the terminal
/// is open.
///
/// The new file is written whole next to `to` first, then the old one is
/// renamed aside under a name no other file has, and the new one takes its
/// name, so `to` is missing only between two renames and the old file is
/// never written over. When the last rename fails, the old file gets its
/// name back. Any other failure, or a file held so it cannot be renamed
/// either, is waited out as [`retrying`] does.
///
/// The old file stays until the next install or uninstall deletes it once
/// nothing runs from it, or Windows does at the next restart.
fn replacing(to: &Path, mut write: impl FnMut(&Path) -> std::io::Result<()>) -> anyhow::Result<()> {
    let first = match write(to) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let name = to.file_name().and_then(|n| n.to_str());
    let (Some(name), true) = (name, in_use(&first) && to.is_file()) else {
        return retrying(to, || write(to));
    };
    let new = to.with_file_name(format!(
        "{}new-{}-{name}",
        setup::OLD_PREFIX,
        std::process::id()
    ));
    if let Err(e) = write(&new) {
        let _ = std::fs::remove_file(&new);
        return Err(write_failed(&new, &e));
    }
    let Some(aside) = free_aside(to, name) else {
        let _ = std::fs::remove_file(&new);
        return retrying(to, || write(to));
    };
    if std::fs::rename(to, &aside).is_err() {
        let _ = std::fs::remove_file(&new);
        return retrying(to, || write(to));
    }
    if let Err(e) = std::fs::rename(&new, to) {
        let _ = std::fs::remove_file(&new);
        return match std::fs::rename(&aside, to) {
            Ok(()) => Err(write_failed(to, &e)),
            Err(back) => Err(anyhow!(config::failed(
                &format!(
                    "could not write {} and could not give its old file {} the name back",
                    to.display(),
                    aside.display()
                ),
                &back
            ))),
        };
    }
    let _ = setup::delete_at_restart(&aside);
    Ok(())
}

/// Whether `e` says another process has the file, as a program running
/// from it does: Windows says so as a sharing violation or as access
/// denied.
fn in_use(e: &std::io::Error) -> bool {
    /// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`.
    const IN_USE: [i32; 3] = [5, 32, 33];
    e.raw_os_error().is_some_and(|c| IN_USE.contains(&c))
}

/// A name next to `to` that no file has yet, to rename the old `name` to:
/// a terminal can stay open for days, and a later install of the same
/// process number must not land on a file that still runs.
fn free_aside(to: &Path, name: &str) -> Option<PathBuf> {
    (0..100)
        .map(|n| {
            to.with_file_name(format!(
                "{}{}-{n}-{name}",
                setup::OLD_PREFIX,
                std::process::id()
            ))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
}

/// The file a failed install or uninstall leaves its cause in.
const FAILURE_LOG: &str = "install.log";

/// Puts why `what`, install or uninstall, failed as one line into
/// `install.log` in Daifuku's log folder, so a run nobody watches, as an
/// elevated one in a hidden window is, still leaves its cause on record.
/// Writing is best effort: a log that cannot be written changes nothing.
pub(crate) fn log_failure(what: &str, error: &anyhow::Error) {
    let write = |dir: PathBuf| append_failure(&dir, what, error);
    if !process::current_is_elevated() {
        if let Some(dir) = paths::log_dir(false) {
            let _ = write(dir);
        }
        return;
    }
    // Elevated, the log folder under C:\ProgramData\Daifuku when it is the
    // locked one install makes, so no link a user planted there takes an
    // administrator's write elsewhere. Before there is one, as when a first
    // install fails, the user's own log folder, written with the user's own
    // rights.
    let locked = paths::data_dir().is_some_and(|d| setup::is_locked(&d).unwrap_or(false));
    if locked {
        if let Some(dir) = paths::log_dir(true) {
            let _ = write(dir);
        }
    } else if let Some(dir) = paths::log_dir(false) {
        let _ = process::as_shell_user(|| write(dir));
    }
}

/// Appends `<what> failed: <error>` to [`FAILURE_LOG`] in `dir`, the error
/// and its causes on one line, with no time: the newest line is the last.
/// The file and the folder keep only the day in their times.
fn append_failure(dir: &Path, what: &str, error: &anyhow::Error) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let cause = format!("{error:#}").replace(['\r', '\n'], " ");
    let line = format!("{what} failed: {cause}\n");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FAILURE_LOG))?;
    let _ = daifuku_win::day::hold_day_only(&file);
    file.write_all(line.as_bytes())?;
    let _ = daifuku_win::day::keep_day_only(dir);
    Ok(())
}

/// Runs `write`, which makes `to`, again for a few seconds while it fails,
/// as it does while a stopping daemon still holds the file open.
fn retrying(to: &Path, mut write: impl FnMut() -> std::io::Result<()>) -> anyhow::Result<()> {
    let start = Instant::now();
    loop {
        match write() {
            Ok(()) => return Ok(()),
            Err(_) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(write_failed(to, &e)),
        }
    }
}

/// Why `to` could not be written, in words and without the error number.
fn write_failed(to: &Path, e: &std::io::Error) -> anyhow::Error {
    anyhow!(config::failed(
        &format!("could not write {}", to.display()),
        e
    ))
}

/// A file an agent's hooks live in.
struct HookFile {
    agent: &'static Agent,
    file: PathBuf,
    /// The account it belongs to, `None` for the one in the profile.
    account: Option<String>,
    /// The file the agent reads in its place, when the variable in this
    /// process points it elsewhere. Never an account's file: that one is
    /// written and checked under the account.
    instead: Option<PathBuf>,
}

/// Every agent and the file its hooks live in: the one in the profile, then
/// one in each account the config names a folder for. With them, why the
/// config did not read, when it did not.
fn hook_files() -> (Vec<HookFile>, Option<String>) {
    // A config that does not read names no accounts.
    let (config, unread) = match config_on_disk() {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(e)),
    };
    let files = files_for(
        paths::claude_settings(),
        paths::codex_hooks(),
        &config,
        |v| std::env::var_os(v),
    );
    (files, unread)
}

/// The config in `C:\ProgramData\Daifuku`; none there reads as the defaults.
pub(crate) fn config_on_disk() -> Result<Config, String> {
    let Some(file) = paths::config_file() else {
        return Ok(Config::default());
    };
    match setup::read_config(&file) {
        Ok(bytes) => {
            let text = config::decode(&bytes).map_err(|e| e.to_string())?;
            Config::from_json(&text).map_err(|e| e.to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(config::io_reason(&e)),
    }
}

/// [`hook_files`] given the files in the profile, the config and the
/// environment: the profile's first, then each account's. An account folder
/// that is the profile's own adds nothing.
fn files_for(
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    config: &Config,
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<HookFile> {
    let profile: Vec<_> = [(&CLAUDE, claude), (&CODEX, codex)]
        .into_iter()
        .filter_map(|(agent, file)| Some((agent, file?)))
        .collect();
    let mut out: Vec<HookFile> = profile
        .iter()
        .map(|(agent, file)| HookFile {
            agent,
            file: file.clone(),
            account: None,
            instead: read_instead(file, var(folder_variable(agent))),
        })
        .collect();
    for (name, account) in &config.accounts {
        for (variable, folder) in account.variables() {
            let Some((agent, default)) = profile
                .iter()
                .find(|(agent, _)| folder_variable(agent) == variable)
            else {
                continue;
            };
            if let Some(file) = read_instead(default, Some(folder.as_os_str().to_owned()))
                && !out.iter().any(|h| same_path(&h.file, &file))
            {
                out.push(HookFile {
                    agent,
                    file,
                    account: Some(name.clone()),
                    instead: None,
                });
            }
        }
    }
    // Run in an account's terminal, the variable points at that account's
    // file, which has an entry of its own.
    let accounts: Vec<PathBuf> = out
        .iter()
        .filter(|h| h.account.is_some())
        .map(|h| h.file.clone())
        .collect();
    for h in &mut out {
        if h.instead
            .as_deref()
            .is_some_and(|i| accounts.iter().any(|a| same_path(a, i)))
        {
            h.instead = None;
        }
    }
    out
}

/// Whether two paths name the same file as written: in any case and with or
/// without a separator at the end.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| {
        p.components()
            .map(|c| c.as_os_str().to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    key(a) == key(b)
}

/// The variable that points `agent` at another folder than the one in the
/// profile, which install writes: Claude Code's `CLAUDE_CONFIG_DIR`, Codex's
/// `CODEX_HOME`.
fn folder_variable(agent: &Agent) -> &'static str {
    if agent.name == CODEX.name {
        "CODEX_HOME"
    } else {
        "CLAUDE_CONFIG_DIR"
    }
}

/// The file an agent reads in place of `file` when `folder`, the value of
/// its [`folder_variable`], names another folder than the one `file` is in;
/// `None` when it reads `file`. Install writes only the file in the profile:
/// the variable is the user's to set, and install runs as administrator.
fn read_instead(file: &Path, folder: Option<OsString>) -> Option<PathBuf> {
    let folder = PathBuf::from(folder.filter(|f| !f.is_empty())?);
    let default = file.parent()?;
    let same = match (
        std::fs::canonicalize(&folder),
        std::fs::canonicalize(default),
    ) {
        (Ok(a), Ok(b)) => a == b,
        // Not there to ask the file system: compared as written.
        _ => same_path(&folder, default),
    };
    if same {
        None
    } else {
        Some(folder.join(file.file_name()?))
    }
}

/// Reads a settings file as text, without the byte order mark many Windows
/// editors put first, which JSON parsers refuse.
fn read_settings(path: &Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

/// [`edit_json`] for an agent's settings file, only while the file really is
/// in the user's profile, and only with the user's own rights.
///
/// The installer runs as administrator and the profile is the user's to
/// change: a link at `.claude` or at the file itself could otherwise point
/// the edit at a file only administrators may write.
fn edit_agent_file(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Value) -> anyhow::Result<usize>,
) -> anyhow::Result<usize> {
    let profile = paths::profile_dir().context("no profile folder")?;
    let run = || edit_inside(path, &profile, edit);
    // With the user's own rights, so a link swapped in while the file is
    // edited cannot lead the write anywhere the user may not write. Without
    // a desktop shell to borrow them from, as on a build server, the file is
    // left alone: the checks above alone do not close that gap.
    process::as_shell_user(run).unwrap_or_else(|e| Err(shell_refused(e, path)))
}

/// [`edit_json`] only while `path`, with every link followed, is inside `profile`.
fn edit_inside(
    path: &Path,
    profile: &Path,
    edit: impl FnOnce(&mut serde_json::Value) -> anyhow::Result<usize>,
) -> anyhow::Result<usize> {
    if !stays_inside(path, profile) {
        bail!(
            "{} leads outside your profile, left untouched",
            path.display()
        );
    }
    edit_json(path, edit)
}

/// Why an agent's settings file was not edited when the user's own rights
/// could not be borrowed for it.
fn shell_refused(e: std::io::Error, path: &Path) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        anyhow!(
            "{} left untouched: no desktop shell is running to change it with your own rights; run this from an administrator terminal on your signed-in desktop, or change Daifuku's hooks in it by hand",
            path.display()
        )
    } else {
        anyhow!(config::io_reason(&e)).context(format!("could not edit {}", path.display()))
    }
}

/// Whether `path`, with every link on the way followed, is inside `root`.
/// A path that does not exist yet is judged by the nearest folder above it
/// that does.
fn stays_inside(path: &Path, root: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else {
        return false;
    };
    path.ancestors()
        .find_map(|p| std::fs::canonicalize(p).ok())
        .is_some_and(|real| real.starts_with(&root))
}

/// Reads a JSON settings file, applies `edit`, and writes the file back only
/// if something changed. A missing file counts as `{}`. Returns what `edit`
/// returned.
fn edit_json(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Value) -> anyhow::Result<usize>,
) -> anyhow::Result<usize> {
    let text = match read_settings(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(e) => bail!(
            "could not read {}: {}",
            path.display(),
            config::io_reason(&e)
        ),
    };
    let mut settings: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| anyhow!("{} is not valid JSON, left untouched", path.display()))?;
    let changed = edit(&mut settings)?;
    if changed > 0 {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                anyhow!(
                    "could not write {}: {}",
                    path.display(),
                    config::io_reason(&e)
                )
            })?;
        }
        let mut out = serde_json::to_string_pretty(&settings)?;
        out.push('\n');
        write_whole(path, &out).map_err(|e| {
            anyhow!(
                "could not write {}: {}",
                path.display(),
                config::io_reason(&e)
            )
        })?;
    }
    Ok(changed)
}

/// Writes `text` into a new file next to `path` and renames it over `path`,
/// so a crash half way leaves the old file, never one cut short. A link at
/// `path` is followed, so the file it points to is the one replaced.
fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_FLAG_OPEN_REPARSE_POINT`.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".daifuku-new");
    let new = path.with_file_name(name);
    // A new file, never one already there: the profile is the user's, and a
    // link planted at this name would otherwise take the write elsewhere.
    // A leftover from a crash is removed first; removing a link removes the
    // link, not what it points to.
    let _ = std::fs::remove_file(&new);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        // A name that is already a link then fails instead of being
        // followed.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&new)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        });
    let result = written.and_then(|()| std::fs::rename(&new, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

/// The config a fresh install starts with: the defaults, spelled out, with
/// the schema linked so an editor completes and checks every key. The folder
/// has no default, so its key is there to be filled in.
fn starter_config() -> String {
    let mut c = Config {
        schema: Some(format!("{}/schema.json", config::SITE)),
        ..Config::default()
    };
    c.fleets = vec![config::Fleet::default()];
    let mut s = serde_json::to_string_pretty(&c)
        .unwrap_or_else(|_| "{}".to_owned())
        .replacen(
            "      \"command\":",
            "      \"directory\": null,\n      \"command\":",
            1,
        );
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-1-2-3-1001";

    /// A machine Daifuku was never installed on, run from an extracted zip.
    fn fresh() -> Facts {
        Facts {
            elevated: true,
            exe: PathBuf::from(r"C:\Users\u\Downloads\daifuku\daifuku.exe"),
            from: PathBuf::from(r"C:\Users\u\Downloads\daifuku"),
            to: PathBuf::from(r"C:\Program Files\Daifuku"),
            data: PathBuf::from(r"C:\ProgramData\Daifuku"),
            user_data: None,
            daemon_stale: false,
            daemon: Some(Daemon::Beside(PathBuf::from(
                r"C:\Users\u\Downloads\daifuku\daifukud.exe",
            ))),
            on_path: false,
            installed: false,
            data_locked: None,
            config_kept: false,
            sessions: false,
            config_exists: false,
            config_open: false,
            config: Some(Config::default()),
            sid: SID.into(),
            task: false,
            legacy_task_ours: false,
            hooks: vec![
                HookFacts {
                    agent: &CLAUDE,
                    file: PathBuf::from(r"C:\Users\u\.claude\settings.json"),
                    exists: true,
                    agent_installed: true,
                    instead: None,
                    account: None,
                    install: Ok((0, 5)),
                    uninstall: Ok(0),
                },
                HookFacts {
                    agent: &CODEX,
                    file: PathBuf::from(r"C:\Users\u\.codex\hooks.json"),
                    exists: false,
                    agent_installed: true,
                    instead: None,
                    account: None,
                    install: Ok((0, 4)),
                    uninstall: Ok(0),
                },
            ],
            accounts_unread: None,
            terminal: true,
            size: 3_000_000,
            app_entry: false,
            profile: PathBuf::from(r"C:\Users\u"),
            noted: false,
            status_lines: Vec::new(),
            other: None,
        }
    }

    const ENTRY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Daifuku";

    /// The same machine after an install, run from Program Files.
    fn installed() -> Facts {
        let mut f = fresh();
        f.from = f.to.clone();
        f.on_path = true;
        f.installed = true;
        f.app_entry = true;
        f.noted = true;
        f.data_locked = Some(true);
        f.config_exists = true;
        f.config_kept = true;
        for h in &mut f.hooks {
            h.exists = true;
            h.install = Ok((0, 0));
        }
        f.hooks[0].uninstall = Ok(5);
        f.hooks[1].uninstall = Ok(4);
        f
    }

    const ALL: Options = Options {
        no_hooks: false,
        no_start: false,
    };

    fn actions(steps: &[Step]) -> Vec<(&'static str, String)> {
        steps
            .iter()
            .flat_map(Step::describe)
            .map(|s| (s.action, s.target))
            .collect()
    }

    fn names(steps: &[Step]) -> Vec<&'static str> {
        actions(steps).into_iter().map(|(a, _)| a).collect()
    }

    #[test]
    fn an_update_names_the_line_with_a_single_backslash_and_stops() {
        let file = Path::new(r"C:\ProgramData\Daifuku\daifuku.json");
        let bad = "{\"fleets\":[\n{\"name\":\"bots\",\"directory\":\"C:\\repos\\trading\"}]}";
        assert_eq!(
            single_backslash_note(file, bad).unwrap(),
            r#"not installed, nothing was changed: C:\ProgramData\Daifuku\daifuku.json, fleet `bots`: `directory` has a single backslash on line 2, but a backslash must be written twice, as in "C:\\work""#
        );
        // A config that was no good before stops no install, as ever.
        for text in ["{", r#"{"fleets":[{"name":"a","directory":"C:\\repos"}]}"#] {
            assert_eq!(single_backslash_note(file, text), None, "{text}");
        }
    }

    #[test]
    fn a_fresh_install_does_every_step_in_order() {
        assert_eq!(
            actions(&install_plan(&fresh(), &ALL)),
            [
                ("stop_daemon", "daifukud".to_owned()),
                ("copy", r"C:\Program Files\Daifuku\daifuku.exe".to_owned()),
                ("copy", r"C:\Program Files\Daifuku\daifukud.exe".to_owned()),
                ("add_app_entry", ENTRY.to_owned()),
                (
                    "note_user",
                    format!(r"C:\Program Files\Daifuku\users\{SID}")
                ),
                ("add_to_path", r"C:\Program Files\Daifuku".to_owned()),
                ("create_folder", r"C:\ProgramData\Daifuku".to_owned()),
                (
                    "write_config",
                    r"C:\ProgramData\Daifuku\daifuku.json".to_owned()
                ),
                (
                    "start_daemon",
                    r"C:\Program Files\Daifuku\daifukud.exe".to_owned()
                ),
                ("add_hooks", r"C:\Users\u\.claude\settings.json".to_owned()),
                ("add_hooks", r"C:\Users\u\.codex\hooks.json".to_owned()),
            ]
        );
    }

    /// If the plan registers a logon task, whether it starts the daemon
    /// elevated and what the dry run says of it; `None` when it writes none.
    fn task_of(facts: &Facts) -> Option<(bool, String)> {
        install_plan(facts, &ALL).into_iter().find_map(|s| {
            if let Step::RegisterTask { elevated, .. } = &s {
                Some((*elevated, s.describe()[0].detail.clone().unwrap()))
            } else {
                None
            }
        })
    }

    #[test]
    fn the_default_install_writes_no_logon_task_and_starts_on_demand() {
        // The ordinary daemon runs with the user's own rights and the CLI
        // starts it on demand, so nothing is written to auto-start at logon.
        assert_eq!(task_of(&fresh()), None);
        let mut earlier = fresh();
        earlier.task = true;
        let steps = names(&install_plan(&earlier, &ALL));
        assert!(steps.contains(&"remove_task"), "{steps:?}");
        assert!(steps.contains(&"start_daemon"), "{steps:?}");
        assert!(!steps.contains(&"register_task"), "{steps:?}");
        assert!(!steps.contains(&"start_task"), "{steps:?}");
        // A kept config without the key, and one that does not read: still
        // no task.
        let mut kept = installed();
        assert_eq!(task_of(&kept), None);
        kept.config = None;
        assert_eq!(task_of(&kept), None);
    }

    #[test]
    fn an_install_from_the_installed_program_repairs_the_daemon_beside_it() {
        static NEW: &[u8] = b"MZ the new daemon";
        let dir = std::env::temp_dir().join(format!("daifuku-repair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("daifukud.exe");
        let carried = Some(Daemon::Carried(NEW));
        let repair = |f: &Facts| {
            install_plan(f, &ALL)
                .into_iter()
                .enumerate()
                .find(|(_, s)| matches!(s, Step::RepairDaemon { .. }))
        };
        let mut f = installed();
        f.daemon = carried.clone();
        // Missing, as after an antivirus program took it, or an older one, as
        // after an update that stopped half way.
        for there in [None, Some(b"MZ an older one")] {
            let _ = std::fs::remove_file(&file);
            if let Some(bytes) = there {
                std::fs::write(&file, bytes).unwrap();
            }
            f.daemon_stale = stale(f.daemon.as_ref(), &file);
            let (at, _) = repair(&f).expect("it is written");
            assert!(at > 0, "once the old one is stopped");
            let step = Step::RepairDaemon {
                daemon: carried.clone(),
                to: file.clone(),
            };
            assert!(run(&step).unwrap());
            assert_eq!(std::fs::read(&file).unwrap(), NEW);
        }
        // All the same: nothing to write.
        f.daemon_stale = stale(f.daemon.as_ref(), &file);
        assert!(repair(&f).is_none());
        // A program that carries none says what to run, before anything else.
        std::fs::remove_file(&file).unwrap();
        f.daemon = None;
        f.daemon_stale = stale(None, &file);
        let (at, step) = repair(&f).unwrap();
        assert_eq!(at, 0);
        let error = run(&step).unwrap_err().to_string();
        assert!(
            error.contains("run the downloaded daifuku.exe again"),
            "{error}"
        );
        // Installed from a download, both are copied as ever.
        f.from = PathBuf::from(r"C:\Users\u\Downloads");
        assert!(repair(&f).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_logon_task_is_removed_only_when_there_is_one() {
        let removes = |steps: &[Step]| names(steps).contains(&"remove_task");
        let mut f = installed();
        assert!(!removes(&install_plan(&fresh(), &ALL)));
        assert!(!removes(&install_plan(&f, &ALL)));
        assert!(!removes(&uninstall_plan(&f, false)));
        assert!(!removes(&uninstall_plan(&f, true)));
        // One an earlier install or an elevated daemon left.
        f.task = true;
        let task = ("remove_task", task_name(SID));
        assert!(actions(&install_plan(&f, &ALL)).contains(&task));
        assert!(actions(&uninstall_plan(&f, false)).contains(&task));
    }

    #[test]
    fn the_logon_task_runs_elevated_only_when_the_config_asks() {
        let mut f = installed();
        f.config = Some(Config::from_json(r#"{"elevated": true}"#).unwrap());
        let (elevated, detail) = task_of(&f).expect("an elevated config keeps its logon task");
        assert!(elevated);
        assert_eq!(
            detail,
            r"starts C:\Program Files\Daifuku\daifukud.exe elevated at sign-in, as the config asks"
        );
        let steps = names(&install_plan(&f, &ALL));
        assert!(steps.contains(&"register_task"), "{steps:?}");
        assert!(steps.contains(&"start_task"), "{steps:?}");
        assert!(!steps.contains(&"start_daemon"), "{steps:?}");
        // Out of a folder that was not locked it is trusted with nothing yet.
        f.data_locked = Some(false);
        f.config_open = true;
        assert_eq!(task_of(&f), None);
        assert!(elevation_held_back(&f).is_some());
    }

    /// Whom the plan lets write the config besides administrators.
    fn config_writer(facts: &Facts) -> Option<String> {
        install_plan(facts, &ALL)
            .into_iter()
            .find_map(|s| match s {
                Step::Config { writer, .. } => Some(writer),
                _ => None,
            })
            .expect("every install has a config step")
    }

    #[test]
    fn an_ordinary_daemons_config_is_left_writable_by_the_user_who_installs() {
        assert_eq!(config_writer(&fresh()).as_deref(), Some(SID));
        let mut kept = installed();
        assert_eq!(config_writer(&kept).as_deref(), Some(SID));
        // One that does not read asks for nothing, and the user may fix it.
        kept.config = None;
        assert_eq!(config_writer(&kept).as_deref(), Some(SID));
        let plan = install_plan(&installed(), &ALL);
        let step = plan.iter().find(|s| matches!(s, Step::Config { .. }));
        assert_eq!(
            step.unwrap().describe()[0].detail.as_deref(),
            Some("writable by you")
        );
    }

    #[test]
    fn an_elevated_daemons_config_is_locked_to_administrators() {
        let mut f = installed();
        f.config = Some(Config::from_json(r#"{"elevated": true}"#).unwrap());
        assert_eq!(config_writer(&f), None);
        assert!(task_of(&f).is_some_and(|(elevated, _)| elevated));
        assert_eq!(elevation_held_back(&f), None);
    }

    #[test]
    fn elevation_from_a_config_the_user_could_write_waits_for_the_next_install() {
        let mut f = installed();
        f.config = Some(Config::from_json(r#"{"elevated": true}"#).unwrap());
        f.config_open = true;
        f.task = true;
        // Locked now, and trusted with no task and no daemon until then.
        assert_eq!(config_writer(&f), None);
        assert_eq!(task_of(&f), None);
        let steps = names(&install_plan(&f, &ALL));
        assert!(steps.contains(&"remove_task"), "{steps:?}");
        assert!(!steps.contains(&"start_task"), "{steps:?}");
        assert!(!steps.contains(&"start_daemon"), "{steps:?}");
        let note = elevation_held_back(&f).unwrap();
        assert!(note.contains("run `daifuku install` again"), "{note}");
        assert!(note.contains("the first of two"), "{note}");
        // The next install finds it locked.
        f.config_open = false;
        assert!(task_of(&f).is_some_and(|(elevated, _)| elevated));
        // An open config that asks for nothing is simply kept open.
        f.config = Some(Config::default());
        f.config_open = true;
        assert_eq!(elevation_held_back(&f), None);
        assert_eq!(config_writer(&f).as_deref(), Some(SID));
    }

    #[test]
    fn an_update_over_a_config_with_a_mistake_keeps_the_elevated_setup() {
        let mut f = installed();
        f.config = None;
        f.accounts_unread = Some("line 3: trailing comma".into());
        f.task = true;
        let steps = install_plan(&f, &ALL);
        let has = |steps: &[Step], action| names(steps).contains(&action);
        assert!(has(&steps, "start_task"), "{:?}", names(&steps));
        for gone in ["remove_task", "register_task", "start_daemon"] {
            assert!(!has(&steps, gone), "{gone}");
        }
        assert!(!steps.iter().any(|s| matches!(s, Step::Config { .. })));
        let note = setup_held_note(&f).unwrap();
        assert!(note.contains("line 3: trailing comma"), "{note}");
        assert!(note.contains("daifuku config validate"), "{note}");
        let stopped = Options {
            no_start: true,
            ..ALL
        };
        assert!(!has(&install_plan(&f, &stopped), "start_task"));

        // The same mistake in one the user could write is trusted with
        // nothing, one with no task had no elevated daemon, and one that
        // reads says itself what it asks for: the plan is the usual one.
        let usual = |f: &Facts| {
            assert_eq!(setup_held_note(f), None);
            let steps = install_plan(f, &ALL);
            assert_eq!(config_writer(f).as_deref(), Some(SID));
            assert_eq!(has(&steps, "remove_task"), f.task);
            assert!(has(&steps, "start_daemon"));
        };
        f.config_open = true;
        usual(&f);
        f.config_open = false;
        f.task = false;
        usual(&f);
        f.task = true;
        f.config = Some(Config::default());
        usual(&f);
    }

    #[test]
    fn administrator_fleets_without_elevation_are_named_with_the_key_to_set() {
        assert_eq!(admin_without_elevation(&Config::default()), None);
        let two = Config::from_json(
            r#"{"fleets":[{"name":"a","admin":true},{"name":"b","hotkey":null},{"name":"c","admin":true,"hotkey":null}]}"#,
        )
        .unwrap();
        let note = admin_without_elevation(&two).unwrap();
        assert!(
            note.starts_with(
                "`a`, `c` open administrator terminals, which needs \"elevated\": true"
            ),
            "{note}"
        );
        let one = Config::from_json(r#"{"fleets":[{"name":"a","admin":true}]}"#).unwrap();
        assert!(
            admin_without_elevation(&one)
                .unwrap()
                .starts_with("`a` opens administrator terminals"),
        );
        assert!(note.contains("`daifuku install` twice"), "{note}");
        let asked =
            Config::from_json(r#"{"elevated":true,"fleets":[{"name":"a","admin":true}]}"#).unwrap();
        assert_eq!(admin_without_elevation(&asked), None);
    }

    #[test]
    fn an_install_over_itself_copies_nothing_and_keeps_what_is_there() {
        assert_eq!(
            names(&install_plan(&installed(), &ALL)),
            [
                "stop_daemon",
                "add_app_entry",
                "keep_path",
                "keep_folder",
                "keep_config",
                "start_daemon",
                "keep_hooks",
                "keep_hooks",
            ]
        );
    }

    #[test]
    fn no_hooks_and_no_start_leave_out_their_steps() {
        let mut f = fresh();
        f.task = true;
        let plan = install_plan(
            &f,
            &Options {
                no_hooks: true,
                no_start: true,
            },
        );
        let names = names(&plan);
        assert!(!names.contains(&"start_task"), "{names:?}");
        assert!(!names.contains(&"start_daemon"), "{names:?}");
        assert!(!names.iter().any(|a| a.ends_with("_hooks")), "{names:?}");
        // The default plan writes no task; it clears any an earlier install
        // left, with no start step when `--no-start` is given.
        assert!(names.contains(&"remove_task"), "{names:?}");
        assert!(!names.contains(&"register_task"), "{names:?}");
    }

    /// An empty folder of this test's own.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("daifuku-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_update_warns_before_it_moves_a_folder_whose_rights_were_loosened() {
        let mut f = installed();
        assert_eq!(loosened_note(&f), None);
        f.data_locked = Some(false);
        let note = loosened_note(&f).unwrap();
        assert!(note.contains(&f.data.display().to_string()), "{note}");
        assert!(note.contains("nothing in it is deleted"), "{note}");
        assert!(note.contains("your config is copied"), "{note}");
        assert!(!note.contains("sessions"), "{note}");
        f.sessions = true;
        let with = loosened_note(&f).unwrap();
        assert!(with.contains("`daifuku restore` stay in the old"), "{with}");
        f.sessions = false;
        assert!(install_notes(&f, &ALL).contains(&note), "the dry run too");
        // First of all, so that a folder that cannot be moved stops the
        // install with the old programs in place.
        let steps = install_plan(&f, &ALL);
        let all = names(&steps);
        assert_eq!(
            all[..3],
            ["stop_daemon", "set_aside_folder", "create_folder"]
        );
        assert!(all.contains(&"keep_config"), "{all:?}");
        // Not before a copy that will fail.
        let mut g = installed();
        g.data_locked = Some(false);
        g.from = PathBuf::from(r"C:\Users\u\Downloads");
        g.daemon = None;
        assert_eq!(names(&install_plan(&g, &ALL))[1], "copy");
        // One that another account may change is not carried over.
        f.config_exists = true;
        f.config_kept = false;
        let all = names(&install_plan(&f, &ALL));
        assert!(all.contains(&"write_config"), "{all:?}");
        let note = loosened_note(&f).unwrap();
        assert!(note.contains("another account"), "{note}");
        f.config_exists = false;
        assert!(!loosened_note(&f).unwrap().contains("config"));
    }

    #[test]
    fn a_folder_whose_rights_were_loosened_is_set_aside_whole() {
        // The new folder is given to the administrators.
        if !process::current_is_elevated() {
            return;
        }
        let dir = scratch("aside");
        let data = dir.join("Daifuku");
        let fill = |config: &str| {
            std::fs::create_dir(&data).unwrap();
            std::fs::write(data.join("daifuku.json"), config).unwrap();
            std::fs::write(data.join("peers.json"), "sessions").unwrap();
        };
        let step = |config: bool| Step::DataFolder {
            dir: data.clone(),
            found: Some(false),
            config,
        };
        let text = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        fill("mine");
        run(&step(true)).unwrap();
        let aside = dir.join("Daifuku-set-aside");
        assert_eq!(text(aside.join("daifuku.json")), "mine");
        assert_eq!(text(aside.join("peers.json")), "sessions");
        assert_eq!(text(data.join("daifuku.json")), "mine");
        assert!(!data.join("peers.json").exists());
        // Again: the first one stays as it is, and a config of someone else's
        // is not taken over.
        std::fs::remove_dir_all(&data).unwrap();
        fill("theirs");
        run(&step(false)).unwrap();
        assert_eq!(text(aside.join("daifuku.json")), "mine");
        let second = dir.join("Daifuku-set-aside-2");
        assert_eq!(text(second.join("daifuku.json")), "theirs");
        assert!(!data.join("daifuku.json").exists());
        // Nor what a link in its place leads to, also when the step is told so.
        std::fs::remove_dir_all(&data).unwrap();
        std::fs::create_dir(&data).unwrap();
        let private = aside.join("daifuku.json");
        if std::os::windows::fs::symlink_file(private, data.join("daifuku.json")).is_ok() {
            run(&step(true)).unwrap();
            assert!(!data.join("daifuku.json").exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_kept_sessions_are_looked_for_under_the_daemons_name_for_them() {
        // The daemon's own tests hold it to the same name.
        assert_eq!(
            sessions_file(Path::new("data"), "S-1-5-21-1"),
            Path::new("data").join("peers-S-1-5-21-1.json")
        );
    }

    #[test]
    fn a_config_behind_a_link_is_not_carried_over() {
        let dir = scratch("link");
        let theirs = dir.join("theirs");
        let real = dir.join("real");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("daifuku.json"), "private").unwrap();
        assert_eq!(config_to_carry(&real).unwrap(), b"private");
        let file = theirs.join("daifuku.json");
        let folder = dir.join("Daifuku");
        // Anyone may make a junction, a link to a file not everyone.
        let junction = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&folder)
            .arg(&real)
            .output()
            .unwrap();
        assert!(junction.status.success(), "{junction:?}");
        assert!(folder.join("daifuku.json").is_file());
        let made = std::os::windows::fs::symlink_file(real.join("daifuku.json"), &file).is_ok();
        if made {
            assert!(config_to_carry(&theirs).is_err());
        }
        assert!(config_to_carry(&folder).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_cannot_be_set_aside_is_left_and_stops_the_install() {
        let dir = scratch("stuck");
        // Nothing there to move, as when it is held: the error names it.
        let data = dir.join("gone").join("Daifuku");
        let step = Step::DataFolder {
            dir: data.clone(),
            found: Some(false),
            config: false,
        };
        let error = format!("{:#}", run(&step).unwrap_err());
        assert!(error.contains(&data.display().to_string()), "{error}");
        assert!(
            error.contains("daemon is stopped, nothing else was changed"),
            "{error}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_a_desktop_shell_the_hooks_are_left_and_say_why() {
        let mut f = fresh();
        let why = "no desktop shell is running".to_owned();
        for h in &mut f.hooks {
            h.install = Err(why.clone());
        }
        let described: Vec<PlanStep> = install_plan(&f, &ALL)
            .iter()
            .flat_map(Step::describe)
            .filter(|s| s.action.ends_with("_hooks"))
            .collect();
        assert_eq!(described.len(), 2);
        for s in described {
            assert_eq!(s.action, "leave_hooks");
            assert_eq!(s.detail.as_deref(), Some(why.as_str()));
        }
    }

    #[test]
    fn codex_gets_hooks_only_when_it_is_installed() {
        let mut f = fresh();
        f.hooks[1].agent_installed = false;
        let plan = actions(&install_plan(&f, &ALL));
        assert!(!plan.iter().any(|(_, t)| t.contains(".codex")), "{plan:?}");
        assert!(plan.iter().any(|(_, t)| t.contains(".claude")), "{plan:?}");
    }

    #[test]
    fn each_account_folder_gets_hooks_once_its_agent_has_signed_in() {
        let config = Config::from_json(
            r#"{"accounts":{
                "work":{"claude":"C:\\Users\\u\\.claude-work","codex":"C:\\Users\\u\\.codex"},
                "other":{"codex":"C:\\Users\\u\\.codex-other"}}}"#,
        )
        .unwrap();
        let files_with = |claude_dir: &str| {
            let claude_dir = OsString::from(claude_dir);
            files_for(
                Some(PathBuf::from(r"C:\Users\u\.claude\settings.json")),
                Some(PathBuf::from(r"C:\Users\u\.codex\hooks.json")),
                &config,
                |v| (v == "CLAUDE_CONFIG_DIR").then(|| claude_dir.clone()),
            )
        };
        // In the work account's terminal the profile's file is checked as
        // the profile's, the work file under the account.
        let files = files_with(r"c:\users\u\.CLAUDE-work\");
        assert!(files.iter().all(|h| h.instead.is_none()));
        let elsewhere = files_with(r"D:\elsewhere");
        assert_eq!(
            elsewhere[0].instead.as_deref(),
            Some(Path::new(r"D:\elsewhere\settings.json"))
        );
        let found: Vec<_> = files
            .iter()
            .map(|h| {
                (
                    h.agent.name,
                    h.file.to_string_lossy().into_owned(),
                    h.account.as_deref(),
                )
            })
            .collect();
        // The profile's own Codex folder adds nothing.
        assert_eq!(
            found,
            [
                (
                    CLAUDE.name,
                    r"C:\Users\u\.claude\settings.json".to_owned(),
                    None
                ),
                (CODEX.name, r"C:\Users\u\.codex\hooks.json".to_owned(), None),
                (
                    CODEX.name,
                    r"C:\Users\u\.codex-other\hooks.json".to_owned(),
                    Some("other")
                ),
                (
                    CLAUDE.name,
                    r"C:\Users\u\.claude-work\settings.json".to_owned(),
                    Some("work")
                ),
            ]
        );

        let mut f = fresh();
        f.hooks.push(HookFacts {
            agent: &CLAUDE,
            file: PathBuf::from(r"C:\Users\u\.claude-work\settings.json"),
            exists: false,
            agent_installed: false,
            instead: None,
            account: Some("work".into()),
            install: Ok((0, 5)),
            uninstall: Ok(0),
        });
        let plan = actions(&install_plan(&f, &ALL));
        assert!(
            !plan.iter().any(|(_, t)| t.contains(".claude-work")),
            "{plan:?}"
        );
        f.hooks[2].agent_installed = true;
        let plan = actions(&install_plan(&f, &ALL));
        assert!(
            plan.iter().any(|(_, t)| t.contains(".claude-work")),
            "{plan:?}"
        );
    }

    #[test]
    fn an_earlier_shared_task_of_this_user_goes_after_the_new_one_is_registered() {
        let mut f = installed();
        // Only an elevated config still registers a task, so the ordering
        // of the new task against the earlier shared one is checked there.
        f.config = Some(Config::from_json(r#"{"elevated": true}"#).unwrap());
        f.legacy_task_ours = true;
        let plan = actions(&install_plan(&f, &ALL));
        let at = |name: &str, target: &str| {
            plan.iter()
                .position(|(a, t)| *a == name && t == target)
                .unwrap_or_else(|| panic!("{name} {target}: {plan:?}"))
        };
        assert!(
            at("register_task", &task_name(SID)) < at("remove_task", LEGACY_TASK_NAME),
            "{plan:?}"
        );
    }

    #[test]
    fn an_uninstall_removes_everything_but_the_data_unless_purged() {
        assert_eq!(
            actions(&uninstall_plan(&installed(), false)),
            [
                ("stop_daemon", "daifukud".to_owned()),
                (
                    "remove_hooks",
                    r"C:\Users\u\.claude\settings.json".to_owned()
                ),
                ("remove_hooks", r"C:\Users\u\.codex\hooks.json".to_owned()),
                ("remove_from_path", r"C:\Program Files\Daifuku".to_owned()),
                ("remove_folder", r"C:\Program Files\Daifuku".to_owned()),
                ("remove_app_entry", ENTRY.to_owned()),
                ("keep_folder", r"C:\ProgramData\Daifuku".to_owned()),
            ]
        );
        let purged = actions(&uninstall_plan(&installed(), true));
        assert_eq!(
            purged.last(),
            Some(&("remove_folder", r"C:\ProgramData\Daifuku".to_owned()))
        );
    }

    /// The user put it there, as the docs say, so it is the user's to remove.
    #[test]
    fn an_uninstall_names_a_status_line_that_still_calls_daifuku() {
        let mut f = installed();
        let file = PathBuf::from(r"C:\Users\u\.claude\settings.json");
        let left = |f: &Facts| -> Vec<_> {
            uninstall_plan(f, false)
                .iter()
                .flat_map(Step::describe)
                .filter(|s| s.action == "leave_status_line")
                .collect()
        };
        assert!(left(&f).is_empty());
        f.status_lines.push(file.clone());
        let said = left(&f);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].target, file.display().to_string());
        assert_eq!(said[0].detail.as_deref(), Some(STATUS_LINE_LEFT));
        assert!(!names(&install_plan(&f, &ALL)).contains(&"leave_status_line"));
    }

    #[test]
    fn an_uninstall_leaves_the_program_while_another_user_has_it() {
        let mut f = installed();
        f.other = Some(PathBuf::from(r"C:\Users\ben"));
        f.config_open = true;
        let mine = PathBuf::from(r"C:\Users\u\AppData\Local\Daifuku");
        f.user_data = Some(mine.clone());
        f.task = true;
        for purge in [false, true] {
            let steps = uninstall_plan(&f, purge);
            let own = if purge {
                "remove_folder"
            } else {
                "keep_folder"
            };
            assert_eq!(
                actions(&steps),
                [
                    ("stop_daemon", "daifukud".to_owned()),
                    ("remove_task", task_name(SID)),
                    (
                        "remove_hooks",
                        r"C:\Users\u\.claude\settings.json".to_owned()
                    ),
                    ("remove_hooks", r"C:\Users\u\.codex\hooks.json".to_owned()),
                    ("keep_program", r"C:\Program Files\Daifuku".to_owned()),
                    (
                        "keep_config",
                        r"C:\ProgramData\Daifuku\daifuku.json".to_owned()
                    ),
                    ("keep_folder", r"C:\ProgramData\Daifuku".to_owned()),
                    (own, mine.display().to_string()),
                ],
                "purge: {purge}"
            );
            assert!(steps.iter().any(
                |s| matches!(s, Step::KeepShared { sid, purge: p, .. } if sid == SID && *p == purge)
            ));
        }
        // One plain line, which names who still has it.
        let kept = uninstall_plan(&f, false)
            .iter()
            .flat_map(Step::describe)
            .find(|s| s.action == "keep_program")
            .and_then(|s| s.detail);
        assert_eq!(
            kept.as_deref(),
            Some(r"C:\Users\ben still has Daifuku; the last user to uninstall removes the program")
        );
        let program = Path::new("/p/Daifuku");
        let unclear = program_kept(program, &users::note_of(program, "S-1-5-21-9"));
        assert!(
            unclear.contains("S-1-5-21-9 does not read, so"),
            "{unclear}"
        );
        // Without the program there is nothing to leave for anyone.
        f.installed = false;
        assert!(names(&uninstall_plan(&f, false)).contains(&"remove_app_entry"));
    }

    #[test]
    fn an_uninstall_that_leaves_the_program_forgets_its_user_and_the_last_one_takes_all() {
        let dir = std::env::temp_dir().join(format!("daifuku-last-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (to, home) = (dir.join("Daifuku"), dir.join("u"));
        std::fs::create_dir_all(&home).unwrap();
        let (mine, other) = (users::note_of(&to, SID), users::note_of(&to, "S-1-5-21-9"));
        for file in [&mine, &other] {
            run(&Step::NoteUser {
                file: file.clone(),
                profile: home.clone(),
                present: false,
            })
            .unwrap();
        }
        std::fs::write(to.join("daifuku.exe"), "x").unwrap();
        run(&Step::KeepProgram {
            dir: to.clone(),
            sid: SID.into(),
            other: home.clone(),
        })
        .unwrap();
        assert!(to.join("daifuku.exe").is_file());
        assert_eq!(users::noted(&other), users::Noted::Has);
        assert_eq!(users::noted(&mine), users::Noted::Left);
        let (left, removed) = remove_binaries(&to, &dir);
        assert!(left.is_empty() && removed.is_ok(), "{left:?} {removed:?}");
        assert!(!to.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_uninstall_that_keeps_the_config_takes_the_users_write_off_it() {
        let mut f = installed();
        f.config_open = true;
        let config = |f: &Facts, purge| {
            uninstall_plan(f, purge)
                .iter()
                .flat_map(Step::describe)
                .filter(|s| s.action.ends_with("_config"))
                .map(|s| (s.action, s.target, s.detail))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            config(&f, false),
            [(
                "keep_config",
                r"C:\ProgramData\Daifuku\daifuku.json".to_owned(),
                Some("no longer writable by you".to_owned())
            )]
        );
        let steps = names(&uninstall_plan(&f, false));
        assert_eq!(
            steps[steps.len() - 3..],
            ["remove_app_entry", "keep_config", "keep_folder"]
        );
        assert!(
            uninstall_plan(&f, false)
                .iter()
                .any(|s| matches!(s, Step::LockKeptConfig { owner, .. } if owner == SID))
        );
        // A purge deletes it, and a locked one has no grant to take off.
        assert_eq!(config(&f, true), []);
        f.config_open = false;
        assert_eq!(config(&f, false), []);
    }

    #[test]
    fn a_purge_also_removes_what_a_daemon_with_the_users_rights_kept() {
        let mut f = installed();
        let mine = PathBuf::from(r"C:\Users\u\AppData\Local\Daifuku");
        f.user_data = Some(mine.clone());
        let tail = |purge| {
            uninstall_plan(&f, purge)
                .iter()
                .flat_map(Step::describe)
                .filter(|s| s.action.ends_with("_folder") && !s.target.contains("Program Files"))
                .map(|s| (s.action, s.target, s.detail))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tail(true),
            [
                (
                    "remove_folder",
                    r"C:\ProgramData\Daifuku".to_owned(),
                    Some(DATA.to_owned())
                ),
                (
                    "remove_folder",
                    mine.display().to_string(),
                    Some(USER_DATA.to_owned())
                ),
            ]
        );
        assert_eq!(
            tail(false).last().map(|s| (s.0, s.1.clone())),
            Some(("keep_folder", mine.display().to_string()))
        );
    }

    #[test]
    fn a_config_that_did_not_read_is_told_with_and_without_a_purge() {
        let mut f = installed();
        let reason = "expected value at line 1 column 1";
        f.accounts_unread = Some(reason.into());
        let warning = format!(
            "The config does not read, so hooks in the folders of its accounts stay: {reason}; delete any hook that runs daifuku.exe in their settings.json or hooks.json by hand"
        );
        for purge in [false, true] {
            // A purge deletes the config before the warning is said.
            let data = if purge {
                "remove_folder"
            } else {
                "keep_folder"
            };
            assert_eq!(names(&uninstall_plan(&f, purge)).last(), Some(&data));
            assert_eq!(account_hooks_warning(&f), Some(warning.clone()));
        }
        assert_eq!(uninstall_notes(&f), std::slice::from_ref(&warning));
        f.elevated = false;
        assert_eq!(uninstall_notes(&f)[1..], [warning]);
    }

    /// With the program gone, a hook left behind calls nothing until it is taken out.
    #[test]
    fn hooks_an_uninstall_could_not_take_out_are_named_with_what_to_do() {
        let mut f = installed();
        let claude = f.hooks[0].file.clone();
        let codex = f.hooks[1].file.clone();
        let invalid = format!("{} is not valid JSON, left untouched", claude.display());
        f.hooks[0].uninstall = Err(invalid);
        let steps = uninstall_plan(&f, false);
        let mut ran = Vec::new();
        let left = run_uninstall(&steps, |s| {
            ran.extend(s.describe().into_iter().map(|d| d.action));
            Ok(!matches!(s, Step::RemoveHooks { file, .. } if *file == claude))
        })
        .unwrap();
        assert_eq!(left.hooks, std::slice::from_ref(&claude));
        assert_eq!(
            hooks_left(&left.hooks),
            [format!(
                "{} was left as it was: delete any hook in it that runs daifuku.exe by hand",
                claude.display()
            )]
        );
        assert!(ran.contains(&"remove_folder"), "{ran:?}");
        // Both left, both named, in the order they were met.
        let both = run_uninstall(&steps, |s| Ok(!matches!(s, Step::RemoveHooks { .. }))).unwrap();
        assert_eq!(both.hooks, [claude, codex]);
        assert_eq!(hooks_left(&both.hooks).len(), 2);
        let none = run_uninstall(&steps, |_| Ok(true)).unwrap();
        assert!(none.hooks.is_empty() && hooks_left(&none.hooks).is_empty());
    }

    /// The program is gone by then, so there is no uninstall to run again.
    #[test]
    fn a_data_folder_that_does_not_go_is_named_and_the_rest_still_runs() {
        let mut f = installed();
        let user_data = PathBuf::from(r"C:\Users\u\AppData\Local\Daifuku");
        f.user_data = Some(user_data.clone());
        f.hooks[1].uninstall = Err("no desktop shell".into());
        let steps = uninstall_plan(&f, true);
        let held = |dir: &Path| anyhow!("could not remove {}: it is in use", dir.display());
        let mut removed = Vec::new();
        let left = run_uninstall(&steps, |s| match s {
            Step::RemoveData { dir, .. } if *dir == f.data => Err(held(dir)),
            Step::RemoveData { dir, .. } => {
                removed.push(dir.clone());
                Ok(true)
            }
            Step::RemoveHooks { file, .. } => Ok(*file != f.hooks[1].file),
            _ => Ok(true),
        })
        .unwrap();
        assert_eq!(removed, std::slice::from_ref(&user_data));
        assert_eq!(
            left.data,
            [format!(
                "could not remove {}: it is in use; delete it by hand",
                f.data.display()
            )]
        );
        assert_eq!(left.hooks, std::slice::from_ref(&f.hooks[1].file));
        // Neither goes: both named, in order.
        let both = run_uninstall(&steps, |s| match s {
            Step::RemoveData { dir, .. } => Err(held(dir)),
            _ => Ok(true),
        })
        .unwrap();
        assert_eq!(both.data.len(), 2);
        assert!(both.data[1].contains(&user_data.display().to_string()));
    }

    #[test]
    fn an_uninstall_step_that_fails_still_stops_the_rest() {
        let steps = uninstall_plan(&installed(), true);
        let mut ran = 0;
        let stopped = run_uninstall(&steps, |s| {
            ran += 1;
            match s {
                Step::StopDaemon => Err(anyhow!("{STILL_BUSY}")),
                _ => Ok(true),
            }
        });
        assert_eq!(stopped.unwrap_err().to_string(), STILL_BUSY);
        assert_eq!(ran, 1);
    }

    #[test]
    fn a_config_that_read_leaves_the_uninstall_without_a_warning() {
        let f = installed();
        assert_eq!(account_hooks_warning(&f), None);
        assert!(uninstall_notes(&f).is_empty());
    }

    #[test]
    fn an_uninstall_lists_only_the_hooks_that_are_there() {
        let mut f = installed();
        f.hooks[0].uninstall = Ok(0);
        f.hooks[1].exists = false;
        f.on_path = false;
        f.installed = false;
        f.app_entry = false;
        assert_eq!(
            names(&uninstall_plan(&f, false)),
            ["stop_daemon", "keep_folder"]
        );
    }

    #[test]
    fn an_uninstall_leaves_out_a_data_folder_that_is_not_there() {
        let mut f = installed();
        f.data_locked = None;
        f.config_exists = false;
        let data = |f: &Facts, purge| {
            actions(&uninstall_plan(f, purge))
                .into_iter()
                .filter(|(_, target)| target == r"C:\ProgramData\Daifuku")
                .collect::<Vec<_>>()
        };
        assert_eq!(data(&f, true), []);
        assert_eq!(data(&f, false), []);
        // The folder a daemon with the user's rights kept still goes.
        f.user_data = Some(PathBuf::from(r"C:\Users\u\Daifuku"));
        assert_eq!(
            names(&uninstall_plan(&f, true)).last(),
            Some(&"remove_folder")
        );
    }

    #[test]
    fn a_dry_run_reads_as_lines_and_as_json() {
        let mut facts = fresh();
        facts.elevated = false;
        let mut plan = Plan::new("install", false);
        for step in install_plan(&facts, &ALL) {
            plan.steps.extend(step.describe());
        }
        plan.notes = install_notes(&facts, &ALL);
        let lines = plan.lines();
        assert!(lines[0].starts_with("dry run"), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("would copy") && l.contains("daifukud.exe")),
            "{lines:?}"
        );
        let json: serde_json::Value = serde_json::from_str(&crate::output::to_json(&plan)).unwrap();
        assert_eq!(json["dry_run"], true);
        assert_eq!(json["command"], "install");
        assert_eq!(json["elevated"], false);
        assert_eq!(json["steps"][0]["action"], "stop_daemon");
        assert_eq!(
            json["steps"][1]["detail"],
            r"from C:\Users\u\Downloads\daifuku\daifuku.exe"
        );
        assert_eq!(
            json["steps"][2]["detail"],
            r"from C:\Users\u\Downloads\daifuku\daifukud.exe"
        );
        assert_eq!(json["steps"][3]["action"], "add_app_entry");
        assert_eq!(json["steps"][3]["target"], ENTRY);
        assert_eq!(
            json["steps"][3]["detail"],
            format!(
                "Settings > Apps > Installed apps lists Daifuku {}",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert_eq!(json["steps"][8]["action"], "start_daemon");
        assert_eq!(
            json["steps"][8]["detail"],
            "with your own rights, no logon task"
        );
        assert_eq!(json["notes"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            json["notes"][0],
            "the real `daifuku install` needs an administrator terminal"
        );
    }

    #[test]
    fn the_apps_entry_names_daifuku_and_removes_it_with_the_installed_copy() {
        let values = app_entry(Path::new(r"C:\Program Files\Daifuku"), 3_000_000);
        let text = |s: &str| Value::Text(s.to_owned());
        assert_eq!(
            values,
            [
                ("DisplayName", text("Daifuku")),
                ("DisplayVersion", text(env!("CARGO_PKG_VERSION"))),
                ("Publisher", text("Daifuku")),
                ("InstallLocation", text(r"C:\Program Files\Daifuku")),
                (
                    "DisplayIcon",
                    text(r"C:\Program Files\Daifuku\daifuku.exe,0")
                ),
                ("EstimatedSize", Value::Number(2930)),
                ("NoModify", Value::Number(1)),
                ("NoRepair", Value::Number(1)),
                (
                    "UninstallString",
                    text(r#""C:\Program Files\Daifuku\daifuku.exe" uninstall --from-settings"#)
                ),
                (
                    "QuietUninstallString",
                    text(r#""C:\Program Files\Daifuku\daifuku.exe" uninstall"#)
                ),
            ]
        );
        let huge = app_entry(Path::new(r"C:\Program Files\Daifuku"), u64::MAX);
        assert!(huge.contains(&("EstimatedSize", Value::Number(u32::MAX))));
    }

    #[test]
    fn the_apps_entry_is_written_with_the_binaries_and_removed_after_them() {
        let install = names(&install_plan(&fresh(), &ALL));
        let at = |name: &str| install.iter().position(|a| *a == name).unwrap();
        assert!(at("copy") < at("add_app_entry"), "{install:?}");
        assert!(at("add_app_entry") < at("add_to_path"), "{install:?}");
        let mut no_extras = fresh();
        no_extras.hooks.clear();
        let bare = names(&install_plan(
            &no_extras,
            &Options {
                no_hooks: true,
                no_start: true,
            },
        ));
        assert!(bare.contains(&"add_app_entry"), "{bare:?}");

        let uninstall = names(&uninstall_plan(&installed(), true));
        assert_eq!(
            uninstall[uninstall.len() - 3..],
            ["remove_folder", "remove_app_entry", "remove_folder"]
        );
        let mut unlisted = installed();
        unlisted.app_entry = false;
        assert!(!names(&uninstall_plan(&unlisted, false)).contains(&"remove_app_entry"));
    }

    #[test]
    fn this_program_is_deleted_after_it_exits_and_never_through_a_variable() {
        let file = Path::new(r"C:\Users\ada\AppData\Local\Temp\daifuku-old-7-daifuku.exe");
        let args = delete_after_exit(file, Path::new(r"C:\Windows\system32")).unwrap();
        assert!(
            args.starts_with("/d /c for /l %i in (1,1,60) do ("),
            "{args}"
        );
        assert!(
            args.contains(
                r#"del /f /q "C:\Users\ada\AppData\Local\Temp\daifuku-old-7-daifuku.exe""#
            ),
            "{args}"
        );
        assert!(args.contains(r#"if not exist "C:\Users\ada"#), "{args}");
        assert_eq!(
            delete_after_exit(
                Path::new(r"C:\Users\100%\daifuku-old-7-daifuku.exe"),
                Path::new(r"C:\Windows\system32"),
            ),
            None
        );
        assert_eq!(
            aside_name("daifuku.exe"),
            format!("daifuku-old-{}-daifuku.exe", std::process::id())
        );
    }

    #[test]
    fn the_wait_before_the_delete_runs_ping_from_system32_not_the_current_folder() {
        let file = Path::new(r"C:\Users\ada\AppData\Local\Temp\daifuku-old-7-daifuku.exe");
        let args = delete_after_exit(file, Path::new(r"C:\Windows\system32")).unwrap();
        assert!(
            args.contains(r#"("C:\Windows\system32\PING.EXE" -n 2 127.0.0.1 >nul &"#),
            "{args}"
        );
        assert!(!args.contains("(ping "), "{args}");
    }

    /// The one file a release publishes, as a browser saves it a second time.
    fn downloaded() -> Facts {
        let mut f = fresh();
        f.exe = PathBuf::from(r"C:\Users\u\Downloads\daifuku (1).exe");
        f.from = PathBuf::from(r"C:\Users\u\Downloads");
        f.daemon = Some(Daemon::Carried(b"MZ"));
        f
    }

    fn copies(facts: &Facts) -> Vec<(String, Option<String>)> {
        install_plan(facts, &ALL)
            .iter()
            .flat_map(Step::describe)
            .filter(|s| s.action == "copy")
            .map(|s| (s.target, s.detail))
            .collect()
    }

    #[test]
    fn the_one_file_download_installs_itself_and_the_daemon_it_carries() {
        let facts = downloaded();
        assert_eq!(
            copies(&facts),
            [
                (
                    r"C:\Program Files\Daifuku\daifuku.exe".to_owned(),
                    Some(r"from C:\Users\u\Downloads\daifuku (1).exe".to_owned())
                ),
                (
                    r"C:\Program Files\Daifuku\daifukud.exe".to_owned(),
                    Some(r"carried inside C:\Users\u\Downloads\daifuku (1).exe".to_owned())
                ),
            ]
        );
        let notes = install_notes(&facts, &ALL);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_copy_with_no_daemon_beside_it_says_the_install_would_stop() {
        let missing =
            "daifukud.exe is missing next to this program, so the install would stop at the copy";
        let mut f = fresh();
        f.daemon = None;
        assert_eq!(install_notes(&f, &ALL), [missing]);
        // Run from the install folder, nothing is copied, so nothing is missing.
        let mut f = installed();
        f.daemon = None;
        assert!(install_notes(&f, &ALL).is_empty());
        assert!(install_notes(&fresh(), &ALL).is_empty());
    }

    #[test]
    fn the_dry_run_names_an_account_its_agent_has_not_signed_in_to() {
        let mut f = fresh();
        let file = PathBuf::from(r"E:\work\settings.json");
        f.hooks.push(HookFacts {
            agent: &CLAUDE,
            file: file.clone(),
            exists: false,
            agent_installed: false,
            instead: None,
            account: Some("work".into()),
            install: Ok((0, 5)),
            uninstall: Ok(0),
        });
        assert_eq!(
            install_notes(&f, &ALL),
            [format!(
                "{} has not signed in to account `work` yet: run `daifuku install` again once it has, for the hooks in {}",
                CLAUDE.name,
                file.display()
            )]
        );
        let no_hooks = Options {
            no_hooks: true,
            no_start: false,
        };
        assert!(install_notes(&f, &no_hooks).is_empty());
    }

    #[test]
    fn the_dry_run_says_to_copy_the_hooks_where_the_agent_reads_them() {
        let mut f = fresh();
        f.hooks[0].instead = Some(PathBuf::from(r"E:\elsewhere\settings.json"));
        f.hooks[1].instead = Some(PathBuf::from(r"E:\elsewhere\hooks.json"));
        let note = |h: &HookFacts| {
            format!(
                "{} reads {} ({}), which install does not write: copy Daifuku's hooks there from {}",
                h.agent.name,
                h.instead.as_deref().unwrap().display(),
                folder_variable(h.agent),
                h.file.display()
            )
        };
        let both = [note(&f.hooks[0]), note(&f.hooks[1])];
        assert_eq!(install_notes(&f, &ALL), both);
        // Codex not installed gets no hooks, so there is nothing to copy.
        f.hooks[1].agent_installed = false;
        assert_eq!(install_notes(&f, &ALL), [both[0].clone()]);
    }

    #[test]
    fn the_dry_run_says_when_windows_terminal_is_missing() {
        let mut f = fresh();
        f.terminal = false;
        assert_eq!(
            install_notes(&f, &ALL),
            [
                "Windows Terminal is not installed; fleets need it (winget install Microsoft.WindowsTerminal)"
            ]
        );
    }

    #[test]
    fn the_dry_run_says_an_elevation_from_a_config_the_user_could_write_waits() {
        let mut f = installed();
        f.config_open = true;
        f.config = Some(Config::from_json(r#"{"elevated":true}"#).unwrap());
        let notes = install_notes(&f, &ALL);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].starts_with("the config asks for \"elevated\": true but could be changed"),
            "{notes:?}"
        );
        f.config_open = false;
        assert!(install_notes(&f, &ALL).is_empty());
    }

    #[test]
    fn without_a_daemon_the_copy_says_it_is_missing() {
        let mut facts = downloaded();
        facts.daemon = None;
        assert_eq!(
            copies(&facts)[1],
            (
                r"C:\Program Files\Daifuku\daifukud.exe".to_owned(),
                Some(r"missing next to C:\Users\u\Downloads\daifuku (1).exe".to_owned())
            )
        );
    }

    /// A folder of its own in the temp folder, gone again when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("daifuku-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_daemon_carried_inside_comes_before_one_next_to_it() {
        let dir = Scratch::new("source");
        let exe = dir.0.join("daifuku.exe");
        std::fs::write(&exe, "program").unwrap();

        let alone = daemon_source(&exe, None);
        std::fs::write(dir.0.join("daifukud.exe"), "MZ older").unwrap();
        let beside = daemon_source(&exe, None);
        let both = daemon_source(&exe, Some(b"MZ carried"));

        assert!(alone.is_none(), "neither carried nor next to it");
        assert!(
            matches!(&beside, Some(Daemon::Beside(f)) if *f == dir.0.join("daifukud.exe")),
            "the zip's daemon"
        );
        assert!(
            matches!(both, Some(Daemon::Carried(b"MZ carried"))),
            "what it carries wins over a file that may be left from another version"
        );
    }

    #[test]
    fn the_carried_daemon_is_written_out_and_the_download_installed_as_daifuku_exe() {
        let dir = Scratch::new("put");
        let exe = dir.0.join("daifuku (1).exe");
        std::fs::write(&exe, "program").unwrap();
        let to = dir.0.join("Program Files").join("Daifuku");
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("daifukud.exe"), "MZ the old daemon, longer").unwrap();

        put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to).unwrap();
        let program = std::fs::read(to.join("daifuku.exe")).unwrap();
        let daemon = std::fs::read(to.join("daifukud.exe")).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&to)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();

        assert_eq!(program, b"program");
        assert_eq!(daemon, b"MZ new", "replaced whole, nothing of the old left");
        assert_eq!(names, ["daifuku.exe", "daifukud.exe"]);
    }

    #[test]
    fn the_zips_daemon_is_copied_from_next_to_the_program() {
        let dir = Scratch::new("zip");
        let exe = dir.0.join("daifuku.exe");
        std::fs::write(&exe, "program").unwrap();
        std::fs::write(dir.0.join("daifukud.exe"), "MZ from the zip").unwrap();
        let to = dir.0.join("Daifuku");

        let daemon = daemon_source(&exe, None).unwrap();
        put_binaries(&exe, &daemon, &to).unwrap();

        assert_eq!(std::fs::read(to.join("daifuku.exe")).unwrap(), b"program");
        assert_eq!(
            std::fs::read(to.join("daifukud.exe")).unwrap(),
            b"MZ from the zip"
        );
    }

    /// A daemon that has not quite exited still holds its file; the write
    /// waits for it instead of failing the install.
    #[test]
    fn a_daemon_file_still_held_is_written_once_it_is_let_go() {
        use std::os::windows::fs::OpenOptionsExt;
        /// `FILE_SHARE_READ`.
        const FILE_SHARE_READ: u32 = 1;
        let dir = Scratch::new("held");
        let exe = dir.0.join("daifuku.exe");
        std::fs::write(&exe, "program").unwrap();
        let to = dir.0.join("Daifuku");
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("daifukud.exe"), "MZ running").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(to.join("daifukud.exe"))
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            drop(held);
        });

        let put = put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to);
        release.join().unwrap();

        put.unwrap();
        assert_eq!(std::fs::read(to.join("daifukud.exe")).unwrap(), b"MZ new");
    }

    /// Runs a copy of a real program from `file`, hidden, for a minute: a
    /// handle that allows a delete is no image, Windows deletes such a file
    /// under it.
    fn run_from(file: &Path) -> std::process::Child {
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let system = paths::system_dir().unwrap();
        std::fs::copy(system.join("PING.EXE"), file).unwrap();
        std::process::Command::new(file)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap()
    }

    /// The names in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut n: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    }

    /// Ends `child` and waits, then runs `f` until it holds, for up to two
    /// seconds: a scanner can still hold a program's file just after it
    /// ended.
    fn after_end(child: &mut std::process::Child, mut f: impl FnMut() -> bool) -> bool {
        let _ = child.kill();
        let _ = child.wait();
        (0..20).any(|_| {
            f() || {
                std::thread::sleep(Duration::from_millis(100));
                false
            }
        })
    }

    /// Every open peer terminal runs a group job from `daifuku.exe`, which
    /// Windows lets no one write or delete while it runs, only rename. The
    /// install swaps the new one in and renames the old one aside, and the
    /// next install deletes the old one once nothing runs from it.
    #[test]
    fn a_program_that_still_runs_is_renamed_aside_and_replaced() {
        let dir = Scratch::new("running");
        let exe = dir.0.join("download.exe");
        std::fs::write(&exe, "MZ new program").unwrap();
        let to = dir.0.join("Daifuku");
        std::fs::create_dir_all(&to).unwrap();
        let mut running = run_from(&to.join("daifuku.exe"));
        let image = std::fs::read(to.join("daifuku.exe")).unwrap();
        let aside = format!("{}{}-0-daifuku.exe", setup::OLD_PREFIX, std::process::id());

        let put = put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to);
        let after = names_in(&to);
        let old_image = std::fs::read(to.join(&aside));
        let again_while_running = put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to);
        let still_there = to.join(&aside).is_file();
        let cleared = after_end(&mut running, || {
            put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to).is_ok()
                && names_in(&to) == ["daifuku.exe", "daifukud.exe"]
        });

        put.unwrap();
        assert_eq!(
            std::fs::read(to.join("daifuku.exe")).unwrap(),
            b"MZ new program"
        );
        assert_eq!(
            after,
            [aside, "daifuku.exe".to_owned(), "daifukud.exe".to_owned()]
        );
        assert!(old_image.unwrap() == image, "the old program, whole");
        again_while_running.unwrap();
        assert!(still_there, "still runs, so it stays");
        assert!(cleared, "{:?}", names_in(&to));
    }

    /// A data folder with a file held open cannot be removed; the message
    /// says why in words, without the error number. Stand-in folder only.
    #[test]
    fn a_data_folder_held_open_is_refused_without_an_error_number() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Scratch::new("data-held");
        let data = dir.0.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("held.txt"), "x").unwrap();
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(data.join("held.txt"))
            .unwrap();

        let e = run(&Step::RemoveData {
            dir: data.clone(),
            what: "stand-in",
        })
        .unwrap_err();

        let said = format!("{e:#}");
        assert!(said.starts_with("could not remove "), "{said}");
        assert!(!said.contains("os error"), "{said}");
    }

    /// When the new file cannot be written next to the old one either, the
    /// old one stays as it is, and nothing is left beside it.
    #[test]
    fn a_failed_replace_leaves_the_old_file_alone() {
        let dir = Scratch::new("back");
        let to = dir.0.join("daifuku.exe");
        std::fs::write(&to, "MZ old").unwrap();

        let r = replacing(&to, |_| Err(std::io::Error::from_raw_os_error(32)));

        let e = r.unwrap_err();
        assert!(format!("{e:#}").starts_with("could not write "), "{e:#}");
        assert_eq!(std::fs::read(&to).unwrap(), b"MZ old");
        assert_eq!(names_in(&dir.0), ["daifuku.exe"]);
    }

    /// Each way install can fail to write or register names what it is about
    /// and says why in words, without the error number. Stand-in folder only.
    #[test]
    fn install_failures_name_their_file_without_an_error_number() {
        let dir = Scratch::new("plain-failures");
        let file = dir.0.join("file");
        std::fs::write(&file, "").unwrap();
        let under = file.join("Daifuku");
        let held = dir.0.join("daifuku.exe");
        std::fs::write(&held, "MZ old").unwrap();
        let exe = dir.0.join("download.exe");
        std::fs::write(&exe, "MZ new").unwrap();

        let config = run(&Step::Config {
            file: under.join("daifuku.json"),
            write: true,
            writer: None,
        });
        let task = run(&Step::RegisterTask {
            name: "Daifuku stand-in".to_owned(),
            daemon: under.join("daifukud.exe"),
            sid: SID.to_owned(),
            data: under.clone(),
            elevated: false,
        });
        let binaries = put_binaries(&exe, &Daemon::Beside(exe.clone()), &under).map(drop);
        let replaced = replacing(&held, |_| Err(std::io::Error::from_raw_os_error(32)));
        let settings = edit_json(&under.join("settings.json"), |_| Ok(1)).map(drop);

        let said: Vec<String> = [
            config.map(drop),
            task.map(drop),
            binaries,
            replaced,
            settings,
        ]
        .into_iter()
        .map(|r| format!("{:#}", r.unwrap_err()))
        .collect();
        for text in &said {
            assert!(!text.contains("os error"), "{text}");
        }
        let config_file = under.join("daifuku.json");
        assert!(
            said[0].starts_with(&format!("could not write {}: ", config_file.display())),
            "{}",
            said[0]
        );
        assert!(
            said[1].starts_with("could not register the logon task: "),
            "{}",
            said[1]
        );
        assert!(
            said[2].starts_with(&format!("could not write {}: ", under.display())),
            "{}",
            said[2]
        );
        assert!(said[3].starts_with("could not write "), "{}", said[3]);
        let settings_file = under.join("settings.json");
        assert!(
            said[4].starts_with(&format!("could not write {}: ", settings_file.display())),
            "{}",
            said[4]
        );
    }

    /// A file held so it cannot be renamed either, as a scanner may for a
    /// moment, is waited out, and no new or old file is left beside it.
    #[test]
    fn a_program_held_for_a_moment_is_waited_out() {
        use std::os::windows::fs::OpenOptionsExt;
        /// `FILE_SHARE_READ`.
        const FILE_SHARE_READ: u32 = 1;
        let dir = Scratch::new("moment");
        let exe = dir.0.join("download.exe");
        std::fs::write(&exe, "MZ new program").unwrap();
        let to = dir.0.join("Daifuku");
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("daifuku.exe"), "MZ old").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(to.join("daifuku.exe"))
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            drop(held);
        });

        let put = put_binaries(&exe, &Daemon::Carried(b"MZ new"), &to);
        release.join().unwrap();

        put.unwrap();
        assert_eq!(
            std::fs::read(to.join("daifuku.exe")).unwrap(),
            b"MZ new program"
        );
        assert_eq!(names_in(&to), ["daifuku.exe", "daifukud.exe"]);
    }

    /// An old file that still runs keeps its name: the next one renamed
    /// aside takes the next free one.
    #[test]
    fn an_old_file_is_never_renamed_over() {
        let dir = Scratch::new("free");
        let to = dir.0.join("daifuku.exe");
        let pid = std::process::id();
        let taken = dir
            .0
            .join(format!("{}{pid}-0-daifuku.exe", setup::OLD_PREFIX));
        std::fs::write(&taken, "MZ").unwrap();

        assert_eq!(
            free_aside(&to, "daifuku.exe"),
            Some(
                dir.0
                    .join(format!("{}{pid}-1-daifuku.exe", setup::OLD_PREFIX))
            )
        );
    }

    /// Uninstall deletes old binaries with the rest, and moves one that
    /// still runs out of the folder, so the folder goes.
    #[test]
    fn an_old_binary_left_from_an_install_goes_with_the_folder() {
        let dir = Scratch::new("leftover");
        let to = dir.0.join("Daifuku");
        let aside = dir.0.join("aside");
        std::fs::create_dir_all(&to).unwrap();
        std::fs::create_dir_all(&aside).unwrap();
        for name in BINARIES {
            std::fs::write(to.join(name), "MZ").unwrap();
        }
        let free = format!("{}1-0-daifuku.exe", setup::OLD_PREFIX);
        let runs = format!("{}2-0-daifuku.exe", setup::OLD_PREFIX);
        std::fs::write(to.join(&free), "MZ").unwrap();
        let mut running = run_from(&to.join(&runs));

        let (left, removed) = remove_binaries(&to, &aside);
        let moved = names_in(&aside);
        let gone = after_end(&mut running, || {
            std::fs::remove_file(aside.join(aside_name(&runs))).is_ok()
        });

        assert!(left.is_empty(), "{left:?}");
        removed.unwrap();
        assert!(!to.exists());
        assert_eq!(moved, [aside_name(&runs)]);
        assert!(gone);
    }

    /// A failed install leaves one plain line with its cause, each failure
    /// on its own line, also when a cause runs over several.
    #[test]
    fn a_failed_install_leaves_its_cause_as_one_line_in_the_log() {
        let dir = Scratch::new("faillog");
        let logs = dir.0.join("logs");
        let first = anyhow!("access denied")
            .context(r"could not write C:\Program Files\Daifuku\daifuku.exe");
        let second = anyhow!("the daemon did not stop\nin time");

        append_failure(&logs, "install", &first).unwrap();
        append_failure(&logs, "uninstall", &second).unwrap();
        let text = std::fs::read_to_string(logs.join(FAILURE_LOG)).unwrap();

        assert_eq!(
            text,
            "install failed: could not write \
             C:\\Program Files\\Daifuku\\daifuku.exe: access denied\n\
             uninstall failed: the daemon did not stop in time\n"
        );
    }

    #[test]
    fn the_failure_log_and_its_folder_hold_only_the_day_in_their_times() {
        use daifuku_win::day::{Times, start_of_today, times};
        let dir = Scratch::new("faillogday");
        let logs = dir.0.join("logs");
        append_failure(&logs, "install", &anyhow!("access denied")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        append_failure(&logs, "uninstall", &anyhow!("access denied")).unwrap();

        let day = start_of_today().unwrap();
        let only_day = Times {
            created: day,
            accessed: day,
            written: day,
            changed: day,
        };
        assert_eq!(times(&logs.join(FAILURE_LOG)).unwrap(), only_day);
        assert_eq!(times(&logs).unwrap(), only_day);
    }

    #[test]
    fn without_a_daemon_the_install_stops_before_it_copies_anything() {
        let dir = Scratch::new("none");
        let to = dir.0.join("Daifuku");
        let step = Step::Binaries {
            exe: dir.0.join("daifuku.exe"),
            daemon: None,
            to: to.clone(),
        };
        let error = run(&step).map_err(|e| e.to_string());
        assert_eq!(
            error,
            Err("daifukud.exe is missing next to this program".to_owned())
        );
        assert!(!to.exists(), "nothing was made");
    }

    /// Only a build made with DAIFUKU_EMBED_DAEMON carries a daemon, and
    /// what it carries is a program.
    #[test]
    fn a_build_carries_a_daemon_only_when_made_to() {
        assert_eq!(CARRIED_DAEMON.is_some(), cfg!(embedded_daemon));
        if let Some(bytes) = CARRIED_DAEMON {
            assert!(bytes.starts_with(b"MZ"));
        }
    }

    #[test]
    fn the_starter_config_is_valid_and_links_the_schema() {
        let text = starter_config();
        let c = Config::from_json(&text).unwrap();
        assert_eq!(
            c.schema.as_deref(),
            Some("https://portfolio-izanagi.vercel.app/get/daifuku/schema.json")
        );
        assert_eq!(c.fleets, [config::Fleet::default()]);
        // Where install's last line sends the user, next to the command.
        let null = "\"directory\": null,";
        assert_eq!(text.matches(null).count(), 1, "{text}");
        let filled = text.replace(null, r#""directory": "C:\\src\\app","#);
        let c = Config::from_json(&filled).unwrap();
        assert_eq!(c.fleets[0].directory, Some(PathBuf::from(r"C:\src\app")));
        // An update keeps a config without the key: the line names it whole,
        // and it fits in place of the null one and as a new one.
        let whole = r#""directory": "C:\\src\\app","#;
        assert!(SET_A_FOLDER.contains(whole), "{SET_A_FOLDER}");
        assert!(filled.contains(whole));
        let kept = format!(r#"{{"fleets":[{{{whole} "name":"agents"}}]}}"#);
        assert_eq!(Config::from_json(&kept).unwrap().fleets, c.fleets);
    }

    #[test]
    fn the_installer_names_the_key_the_config_binds() {
        let mut c = Config::default();
        assert_eq!(
            how_to_open(&c).as_deref(),
            Some("press ctrl + alt + return")
        );
        c.fleets[0].hotkey = Some(config::HotkeyText::new("Alt+CTRL+A"));
        assert_eq!(how_to_open(&c).as_deref(), Some("press ctrl + alt + a"));
        c.fleets[0].hotkey = None;
        assert_eq!(how_to_open(&c).as_deref(), Some("run `daifuku open`"));
        c.fleets.clear();
        assert_eq!(how_to_open(&c), None);
    }

    /// The default config with a folder for its fleet, which needs no advice.
    fn with_a_folder() -> Config {
        let mut c = Config::default();
        c.fleets[0].directory = Some(PathBuf::from(r"C:\code"));
        c
    }

    #[test]
    fn a_first_fleet_of_claude_without_a_folder_is_told_to_get_one_first() {
        let line = |c: Config| first_fleet_line(&Ok(c), false, true, true).unwrap();
        let plain = line(with_a_folder());
        assert!(!plain.contains("`directory`"), "{plain}");
        assert_eq!(
            line(Config::default()),
            format!("{SET_A_FOLDER}\n{plain}"),
            "the folder comes before the key"
        );
        let mut other = Config::default();
        other.fleets[0].command = Some("codex".to_owned());
        assert_eq!(line(other), plain, "only Claude Code forgets the trust");
    }

    #[test]
    fn an_install_whose_daemon_did_not_start_says_to_run_open() {
        let open = "Run `daifuku open` to start the daemon and your first fleet.";
        let press = "To open your first fleet, press ctrl + alt + return.";
        let again = format!(
            "{press}\nAfter you sign in to Windows again, run `daifuku open` once: the keys work from then on."
        );
        let ordinary = Ok(with_a_folder());
        assert_eq!(
            first_fleet_line(&ordinary, false, true, true).as_deref(),
            Some(again.as_str())
        );
        // The key does nothing until the daemon that registers it runs.
        assert_eq!(
            first_fleet_line(&ordinary, false, false, true).as_deref(),
            Some(open)
        );
        assert_eq!(
            first_fleet_line(&ordinary, true, true, true).as_deref(),
            Some(open)
        );
        let elevated = Ok(Config {
            elevated: true,
            ..with_a_folder()
        });
        assert_eq!(
            first_fleet_line(&elevated, true, true, true).as_deref(),
            Some("After your next sign-in, press ctrl + alt + return to open your first fleet.")
        );
        assert_eq!(
            first_fleet_line(&elevated, false, true, true).as_deref(),
            Some(press)
        );
        let mut none = Config::default();
        none.fleets.clear();
        assert_eq!(first_fleet_line(&Ok(none), false, false, false), None);
        let broken = Err("expected value at line 1 column 1".to_owned());
        for started in [true, false] {
            assert_eq!(
                first_fleet_line(&broken, false, started, started).as_deref(),
                Some(
                    "The config does not read, so the daemon runs on its defaults: expected value at line 1 column 1"
                )
            );
        }
    }

    #[test]
    fn without_windows_terminal_the_last_line_asks_for_it_first() {
        let line =
            |terminal| first_fleet_line(&Ok(Config::default()), false, true, terminal).unwrap();
        assert_eq!(
            line(false),
            format!("Install Windows Terminal first.\n{}", line(true))
        );
    }

    #[test]
    fn without_the_rights_the_way_that_asks_for_them_comes_first() {
        for (text, way) in [
            (INSTALL_NEEDS, "double-click daifuku.exe"),
            (UNINSTALL_NEEDS, "Settings > Apps > Installed apps"),
        ] {
            let terminal = text.find("administrator terminal").unwrap();
            assert!(text.find(way).is_some_and(|at| at < terminal), "{text}");
            assert!(text.contains("Windows PowerShell (Admin)"), "{text}");
        }
        let refused = another_account("FIX");
        assert!(
            refused.starts_with("Daifuku needs an account that is an administrator itself"),
            "{refused}"
        );
        assert!(refused.ends_with(": FIX"), "{refused}");
    }

    #[test]
    fn only_a_daemon_of_this_user_in_another_session_is_out_of_reach() {
        assert!(out_of_reach(Some(1), 0, || Some(true)));
        // The one here gets the request to stop.
        assert!(!out_of_reach(Some(1), 1, || Some(true)));
        // Another user's keeps running, and nothing says whose one is.
        assert!(!out_of_reach(Some(2), 0, || Some(false)));
        assert!(!out_of_reach(Some(2), 0, || None));
        assert!(!out_of_reach(None, 0, || Some(true)));
    }

    #[test]
    fn a_first_install_of_two_is_not_called_done() {
        assert!(crate::last_word(true).contains("Daifuku is installed"));
        let held = crate::last_word(false);
        assert!(!held.contains("is installed"), "{held}");
        assert!(held.contains("does not run yet"), "{held}");
    }

    #[test]
    fn doctor_asks_for_two_installs_only_while_the_config_is_open() {
        assert!(elevate_fix(false).contains("`daifuku install` twice"));
        assert!(!elevate_fix(true).contains("twice"));
        let fix = rights_fix(false, "TASK", elevate_fix(false));
        assert!(fix.contains("twice") && fix.contains("TASK"), "{fix}");
        assert!(!rights_fix(true, "TASK", elevate_fix(false)).contains("twice"));
    }

    #[test]
    fn without_a_desktop_shell_a_settings_file_is_left_alone() {
        let file = Path::new(r"C:\Users\ada\.claude\settings.json");
        let none = shell_refused(
            std::io::Error::new(std::io::ErrorKind::NotFound, "no desktop shell"),
            file,
        );
        let text = format!("{none:#}");
        assert!(text.contains("left untouched"), "{text}");
        assert!(text.contains("signed-in desktop"), "{text}");
        assert!(
            text.contains(r"C:\Users\ada\.claude\settings.json"),
            "{text}"
        );
        let other = shell_refused(std::io::Error::other("refused"), file);
        assert_eq!(
            format!("{other:#}"),
            r"could not edit C:\Users\ada\.claude\settings.json: refused"
        );
    }

    #[test]
    fn a_settings_file_windows_refused_is_told_without_the_error_number() {
        let file = Path::new(r"C:\Users\ada\settings.json");
        let denied = shell_refused(std::io::Error::from_raw_os_error(5), file);
        let text = format!("{denied:#}");
        assert!(
            text.starts_with(r"could not edit C:\Users\ada\settings.json: "),
            "{text}"
        );
        assert!(text.contains("Access is denied"), "{text}");
        assert!(!text.contains("os error"), "{text}");
    }

    #[test]
    fn only_this_users_earlier_task_is_theirs_to_remove() {
        fn users(u: &[&str]) -> Vec<String> {
            u.iter().map(|&s| s.to_owned()).collect()
        }
        let sid = "S-1-5-21-1-2-3-1001";
        let pc = Some("PC");
        assert!(runs_for(&users(&[sid, sid]), sid, None, pc));
        assert!(runs_for(&users(&["s-1-5-21-1-2-3-1001"]), sid, None, pc));
        assert!(runs_for(&users(&[r"PC\ada"]), sid, Some(r"pc\Ada"), pc));
        assert!(runs_for(&users(&["ada", sid]), sid, Some(r"PC\Ada"), pc));
        assert!(!runs_for(&users(&[r"WORK\ada"]), sid, Some(r"PC\Ada"), pc));
        assert!(!runs_for(
            &users(&["S-1-5-21-1-2-3-1002"]),
            sid,
            Some(r"PC\x"),
            pc
        ));
        assert!(!runs_for(
            &users(&[sid, "S-1-5-21-1-2-3-1002"]),
            sid,
            None,
            pc
        ));
        assert!(!runs_for(&users(&[r"PC\other"]), sid, None, pc));
        assert!(
            !runs_for(&[], sid, Some(r"PC\x"), pc),
            "a task that names no one"
        );
        // A user named without a domain is this machine's, so a domain
        // account of the same name is someone else.
        assert!(runs_for(&users(&["ada"]), sid, Some(r"PC\Ada"), pc));
        assert!(!runs_for(&users(&["ada"]), sid, Some(r"CORP\Ada"), pc));
        assert!(!runs_for(&users(&["ada", sid]), sid, Some(r"CORP\Ada"), pc));
        assert!(!runs_for(&users(&["ada"]), sid, Some(r"PC\Ada"), None));
    }

    /// The users of a real `\Daifuku\Daemon` task as Task Scheduler gives
    /// them back (daifuku-win's fixture): the principal as a SID, the logon
    /// trigger as `PC\ada`. Install removes it for that user only.
    #[test]
    fn an_earlier_installs_real_task_is_removed_for_its_user_only() {
        let legacy = include_str!("../../daifuku-win/tests/fixtures/legacy-task.xml");
        let users = task_users(legacy);
        let sid = "S-1-5-21-1-2-3-1001";
        let pc = Some("PC");
        assert!(runs_for(&users, sid, Some(r"PC\ada"), pc));
        assert!(
            runs_for(&users, sid, Some(r"pc\ADA"), pc),
            "names ignore case"
        );
        assert!(
            !runs_for(&users, sid, None, pc),
            "without the account the trigger's user is unknown, so it stays"
        );
        assert!(!runs_for(
            &users,
            "S-1-5-21-1-2-3-1002",
            Some(r"PC\bob"),
            pc
        ));
        assert!(!runs_for(&users, sid, Some(r"WORK\ada"), pc));
    }

    #[test]
    fn an_earlier_installs_task_that_could_not_be_asked_for_is_not_passed_over() {
        let legacy = include_str!("../../daifuku-win/tests/fixtures/legacy-task.xml");
        let sid = "S-1-5-21-1-2-3-1001";
        let account = Some(r"PC\ada");
        let pc = Some("PC");
        assert!(legacy_task_for(
            &Ok(Some(legacy.to_owned())),
            sid,
            account,
            pc
        ));
        assert!(!legacy_task_for(
            &Ok(Some(legacy.to_owned())),
            "S-1-5-21-1-2-3-1002",
            Some(r"PC\bob"),
            pc
        ));
        assert!(!legacy_task_for(&Ok(None), sid, account, pc));
        // Task Scheduler could not be asked, so whether the task is there and
        // whose it is is unknown: the step runs and says what it found.
        let stopped = std::io::Error::other("ERROR: The service has not been started.");
        assert!(legacy_task_for(&Err(stopped), sid, account, pc));
    }

    #[test]
    fn only_refused_hotkeys_count_as_refused() {
        let hotkeys = [
            "Ctrl+Alt+1: open refused".to_owned(),
            "Ctrl+Alt+N: next waiting agent".to_owned(),
            "Ctrl+Alt+S: refused, another program holds it".to_owned(),
        ];
        assert_eq!(refused_hotkeys(&hotkeys), ["Ctrl+Alt+S"]);
    }

    #[test]
    fn doctor_names_each_terminal_without_its_agent_and_how_to_close_it() {
        use daifuku_core::protocol::TerminalStatus;
        let terminals = [
            TerminalStatus {
                window: 1,
                label: Some("crew 1".into()),
                agent: true,
                problem: None,
            },
            TerminalStatus {
                window: 0x2a,
                label: None,
                agent: false,
                problem: Some("no agent has reported from it".into()),
            },
        ];
        assert_eq!(
            lacking_agents(&terminals),
            [
                "0x0000002a: no agent has reported from it; close it with `daifuku close --terminal 0x0000002a`"
            ]
        );
        assert!(lacking_agents(&terminals[..1]).is_empty());
    }

    #[test]
    fn doctor_says_what_to_try_when_no_agent_ever_came() {
        use daifuku_core::protocol::{NEVER_REPORTED, TerminalStatus};
        let mut terminals = [TerminalStatus {
            window: 1,
            label: Some("agents 1".into()),
            agent: false,
            problem: Some(NEVER_REPORTED.into()),
        }];
        let fix = lacking_fix(&terminals);
        assert!(fix.contains("its command was not found"), "{fix}");
        assert!(fix.contains("`command` with `daifuku config`"), "{fix}");
        terminals[0].problem = Some("its agent ended".into());
        assert_eq!(
            lacking_fix(&terminals),
            "agents 1: its agent ended; close it with `daifuku close --terminal \"agents 1\"`"
        );
    }

    #[test]
    fn doctor_names_the_folder_a_fleet_does_not_find() {
        let mut c = Config::default();
        assert!(missing_folders(&c, |_| false).is_empty(), "none asked for");
        c.fleets[0].count = 3;
        let folder = std::env::temp_dir();
        c.fleets[0].directory = Some(folder.join("site-{n}"));
        let second = folder.join("site-2");
        assert_eq!(
            missing_folders(&c, |d| d != second),
            [format!("{} of fleet `agents`", second.display())]
        );
        assert!(missing_folders(&c, |_| true).is_empty());
        c.fleets[0].directory = Some("site".into());
        assert_eq!(missing_folders(&c, |_| true), ["site of fleet `agents`"]);
    }

    #[test]
    fn a_finished_uninstall_names_no_command_it_removed() {
        let said = kept_data(Path::new("data"), DATA);
        assert_eq!(
            said,
            format!("data ({DATA}; delete this folder to remove them)")
        );
    }

    #[test]
    fn doctor_quotes_a_label_so_the_shell_keeps_it_whole() {
        use daifuku_core::protocol::TerminalStatus;
        let terminals = [TerminalStatus {
            window: 1,
            label: Some("fix \"login\" $x".into()),
            agent: false,
            problem: Some("no agent has reported from it".into()),
        }];
        let said = &lacking_agents(&terminals)[0];
        assert!(
            said.ends_with("`daifuku close --terminal 'fix \"login\" $x'`"),
            "{said}"
        );
    }

    #[test]
    fn a_daemon_busy_with_another_command_is_still_asked_to_stop() {
        let mut asks = 0;
        let stopped = ask_to_stop(3, || {
            asks += 1;
            if asks < 3 {
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "busy"))
            } else {
                Ok(Some("{}\n".into()))
            }
        });
        assert!(stopped);
        assert_eq!(asks, 3);
        // Taken up too late, the daemon says nothing was done: asked again too.
        let mut asks = 0;
        let stopped = ask_to_stop(3, || {
            asks += 1;
            if asks < 3 {
                Ok(Some(to_line(&Response::error(WAS_BUSY)).unwrap()))
            } else {
                Ok(Some(to_line(&Response::said("stopping")).unwrap()))
            }
        });
        assert!(stopped);
        assert_eq!(asks, 3);
        assert!(!ask_to_stop(2, || Ok(Some(
            to_line(&Response::error(WAS_BUSY)).unwrap()
        ))));
        let mut asks = 0;
        assert!(!ask_to_stop(3, || {
            asks += 1;
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))
        }));
        assert_eq!(asks, 1, "only busy is asked again");
    }

    /// A stop that never got through to a daemon that still runs stops the
    /// install or uninstall before it replaces or removes anything.
    #[test]
    fn a_daemon_that_stayed_busy_and_still_runs_stops_the_install() {
        // Busy on every ask: the pipe stays taken by a fleet that is opening.
        let asked = ask_to_stop(3, || {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "busy"))
        });
        assert!(still_running(asked, || true));
        // Not running, or asked: the install goes on.
        assert!(!still_running(asked, || false));
        let mut checked = false;
        assert!(!still_running(true, || {
            checked = true;
            true
        }));
        assert!(
            !checked,
            "a daemon that was asked is waited for, not refused"
        );
        assert!(STILL_BUSY.contains("nothing was changed"), "{STILL_BUSY}");
        assert!(STILL_BUSY.contains("`daifuku doctor`"), "{STILL_BUSY}");
    }

    /// What the daemon answers a status ask it never took up in time: busy,
    /// asked again, not silent, so `daifuku stop` is no fix.
    #[test]
    fn a_status_ask_the_daemon_withdrew_as_busy_is_busy_not_silent() {
        let line = to_line(&Response::error(daifuku_core::protocol::WAS_BUSY)).unwrap();
        assert!(matches!(status_reply(Ok(Some(line))), StatusReply::Busy));
        let other = to_line(&Response::error("something else")).unwrap();
        assert!(matches!(status_reply(Ok(Some(other))), StatusReply::Silent));
    }

    /// What `send` returns while another command holds the control pipe.
    #[test]
    fn a_daemon_busy_with_another_command_is_busy_not_silent() {
        let busy = std::io::Error::new(std::io::ErrorKind::TimedOut, "busy");
        assert!(matches!(status_reply(Err(busy)), StatusReply::Busy));
        let gone = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        assert!(matches!(status_reply(Err(gone)), StatusReply::Silent));
        // What the pipe client says of a server that is neither the
        // elevated daemon nor this user's, and what Windows says when it
        // refuses the open.
        let impostor = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            daifuku_win::pipe::NOT_THE_DAEMON,
        );
        assert!(matches!(status_reply(Err(impostor)), StatusReply::Stranger));
        let refused = std::io::Error::from_raw_os_error(5);
        assert!(matches!(status_reply(Err(refused)), StatusReply::Refused));
        let garbled = Ok(Some("not json\n".to_owned()));
        assert!(matches!(status_reply(garbled), StatusReply::Silent));
        let line = to_line(&Response::Status(Status::default())).unwrap();
        assert!(matches!(
            status_reply(Ok(Some(line))),
            StatusReply::Status(_)
        ));
    }

    #[test]
    fn a_stuck_daemon_is_ended_only_in_this_session() {
        let task = r"\Daifuku\Daemon-S-1-5-21-1-2-3-1001";
        let fix = stuck_fix(2, true, task, BUSY_LIMIT);
        assert!(
            fix.contains(r#"`taskkill /F /FI "SESSION eq 2" /IM daifukud.exe`"#),
            "{fix}"
        );
        assert!(!fix.contains('%'), "nothing a shell must expand: {fix}");
        // An elevated daemon is started again through its logon task; an
        // ordinary one on demand, with no task to run.
        assert!(
            fix.ends_with(r"`schtasks /Run /TN \Daifuku\Daemon-S-1-5-21-1-2-3-1001`"),
            "{fix}"
        );
        let ordinary = stuck_fix(2, false, task, BUSY_LIMIT);
        assert!(ordinary.ends_with("`daifuku reload`"), "{ordinary}");
        assert!(!ordinary.contains("schtasks"), "{ordinary}");
    }

    #[test]
    fn a_daemon_busy_on_every_ask_is_stuck() {
        // Each ask waits two seconds for the pipe on a made-up clock.
        let limit = Duration::from_secs(6);
        let asks = std::cell::Cell::new(0u64);
        let waited = || Duration::from_secs(2 * asks.get());
        let stuck = patient_status(limit, waited, || {
            asks.set(asks.get() + 1);
            StatusReply::Busy
        });
        assert!(matches!(stuck, StatusReply::Stuck), "{stuck:?}");
        assert_eq!(asks.get(), 3);

        asks.set(0);
        let answered = patient_status(limit, waited, || {
            asks.set(asks.get() + 1);
            if asks.get() < 3 {
                StatusReply::Busy
            } else {
                StatusReply::Status(Status::default())
            }
        });
        assert!(matches!(answered, StatusReply::Status(_)), "{answered:?}");

        asks.set(0);
        let silent = patient_status(limit, waited, || {
            asks.set(asks.get() + 1);
            StatusReply::Silent
        });
        assert!(matches!(silent, StatusReply::Silent));
        assert_eq!(asks.get(), 1, "only busy is asked again");
    }

    /// The largest fleet, each terminal taking its whole show timeout, holds
    /// the main thread this long: doctor must not call that stuck, whether a
    /// command over the pipe or a hotkey opened it.
    #[test]
    fn a_daemon_busy_opening_the_largest_fleet_is_waited_for_not_stuck() {
        let held = config::SHOW_TIMEOUT * config::MAX_FLEET;
        let status = || to_line(&Response::Status(Status::default())).unwrap();
        let withdrawn = || to_line(&Response::error(WAS_BUSY)).unwrap();
        let now = std::cell::Cell::new(Duration::ZERO);
        // A command over the pipe holds it: each ask finds it taken for two seconds.
        let reply = patient_status(
            BUSY_LIMIT,
            || now.get(),
            || {
                let asked = now.get();
                if asked + Duration::from_secs(2) >= held {
                    now.set(held);
                    status_reply(Ok(Some(status())))
                } else {
                    now.set(asked + Duration::from_secs(2));
                    status_reply(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "busy",
                    )))
                }
            },
        );
        assert!(matches!(reply, StatusReply::Status(_)), "{reply:?}");
        // A hotkey holds it: each ask waits half a minute in the queue and is withdrawn.
        now.set(Duration::ZERO);
        let reply = patient_status(
            BUSY_LIMIT,
            || now.get(),
            || {
                let asked = now.get();
                if asked + Duration::from_secs(30) >= held {
                    now.set(held);
                    status_reply(Ok(Some(status())))
                } else {
                    now.set(asked + Duration::from_secs(30));
                    status_reply(Ok(Some(withdrawn())))
                }
            },
        );
        assert!(matches!(reply, StatusReply::Status(_)), "{reply:?}");
        // One that never ends is still found, but only after the largest fleet has had its time.
        now.set(Duration::ZERO);
        let reply = patient_status(
            BUSY_LIMIT,
            || now.get(),
            || {
                now.set(now.get() + Duration::from_secs(30));
                status_reply(Ok(Some(withdrawn())))
            },
        );
        assert!(matches!(reply, StatusReply::Stuck), "{reply:?}");
        assert!(now.get() > held, "stuck after {:?}", now.get());
        let fix = stuck_fix(2, false, "task", BUSY_LIMIT);
        assert!(
            fix.contains(&format!("for over {} seconds", BUSY_LIMIT.as_secs())),
            "{fix}"
        );
        assert!(BUSY_LIMIT > held);
    }

    /// A file held open without leave to delete it can be neither deleted
    /// nor renamed, so it and the folder stay, and say so.
    #[test]
    fn a_binary_that_cannot_go_is_named_and_keeps_its_folder() {
        use std::os::windows::fs::OpenOptionsExt;
        /// `FILE_SHARE_READ`.
        const FILE_SHARE_READ: u32 = 1;
        let base = std::env::temp_dir().join(format!("daifuku-remove-{}", std::process::id()));
        let dir = base.join("Daifuku");
        let aside = base.join("aside");
        std::fs::create_dir_all(&aside).unwrap();
        let fill = || {
            std::fs::create_dir_all(&dir).unwrap();
            for name in BINARIES {
                std::fs::write(dir.join(name), "").unwrap();
            }
        };

        fill();
        let (left, removed) = remove_binaries(&dir, &aside);
        let gone = !dir.exists();

        fill();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(dir.join("daifukud.exe"))
            .unwrap();
        let (held_left, held_removed) = remove_binaries(&dir, &aside);
        let stayed = dir.join("daifukud.exe").is_file() && !dir.join("daifuku.exe").exists();
        drop(held);

        let (_, again) = remove_binaries(&dir, &aside);
        let (_, nothing) = remove_binaries(&dir, &aside);
        std::fs::remove_dir_all(&base).unwrap();

        assert!(left.is_empty() && removed.is_ok() && gone);
        assert_eq!(held_left, [dir.join("daifukud.exe")]);
        assert!(held_removed.is_err() && stayed);
        assert!(again.is_ok(), "{again:?}");
        assert_eq!(
            nothing.map_err(|e| e.kind()),
            Err(std::io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn a_settings_file_with_a_byte_order_mark_is_still_json() {
        let dir = std::env::temp_dir().join(format!("daifuku-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, "\u{feff}{\"theme\": \"dark\"}\n").unwrap();
        let edited = edit_json(&file, |s| {
            s["hooks"] = serde_json::json!({});
            Ok(1)
        });
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(edited.unwrap(), 1);
        let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(settings["theme"], "dark");
    }

    #[test]
    fn a_junction_out_of_the_root_is_not_inside_it() {
        let base = std::env::temp_dir().join(format!("daifuku-inside-{}", std::process::id()));
        let root = base.join("profile");
        let outside = base.join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let made = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(root.join(".claude"))
            .arg(&outside)
            .output()
            .unwrap();
        let inside = stays_inside(&root.join("x").join("settings.json"), &root);
        let through = stays_inside(&root.join(".claude").join("settings.json"), &root);
        let _ = std::fs::remove_dir(root.join(".claude"));
        std::fs::remove_dir_all(&base).unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(inside, "a file yet to be made under the root");
        assert!(!through, "a junction that leads out of the root");
    }

    /// The README promises it: the edit that writes refuses a file a junction leads out to.
    #[test]
    fn a_settings_file_through_a_junction_out_of_the_profile_is_not_written() {
        let base = std::env::temp_dir().join(format!("daifuku-edit-out-{}", std::process::id()));
        let profile = base.join("profile");
        let outside = base.join("elsewhere");
        std::fs::create_dir_all(profile.join(".codex")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let before = "{ \"theme\": \"dark\" }";
        std::fs::write(outside.join("settings.json"), before).unwrap();
        std::fs::write(profile.join(".codex").join("hooks.json"), before).unwrap();
        let made = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(profile.join(".claude"))
            .arg(&outside)
            .output()
            .unwrap();
        let add = |s: &mut serde_json::Value| {
            s["hooks"] = serde_json::json!({});
            Ok(1)
        };
        let through = edit_inside(
            &profile.join(".claude").join("settings.json"),
            &profile,
            add,
        );
        let after = std::fs::read_to_string(outside.join("settings.json")).unwrap();
        let inside = edit_inside(&profile.join(".codex").join("hooks.json"), &profile, add);
        let written = std::fs::read_to_string(profile.join(".codex").join("hooks.json")).unwrap();
        let _ = std::fs::remove_dir(profile.join(".claude"));
        std::fs::remove_dir_all(&base).unwrap();
        assert!(made.status.success(), "{made:?}");
        let why = through.unwrap_err().to_string();
        assert!(
            why.ends_with("leads outside your profile, left untouched"),
            "{why}"
        );
        assert_eq!(after, before, "the file outside is unchanged");
        assert_eq!(inside.unwrap(), 1);
        assert!(
            written.contains("\"hooks\""),
            "a file inside is still edited"
        );
    }

    #[test]
    fn a_variable_that_moves_an_agent_elsewhere_is_noticed() {
        let base = std::env::temp_dir().join(format!("daifuku-moved-{}", std::process::id()));
        let own = base.join(".claude");
        let other = base.join("work");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let file = own.join("settings.json");
        let shouted = OsString::from(own.to_string_lossy().to_uppercase());
        let gone = base.join("gone");
        let mut gone_slash = gone.clone().into_os_string();
        gone_slash.push(r"\");

        let unset = read_instead(&file, None);
        let empty = read_instead(&file, Some(OsString::new()));
        let same = read_instead(&file, Some(shouted));
        let same_unmade = read_instead(&gone.join("settings.json"), Some(gone_slash));
        let moved = read_instead(&file, Some(other.clone().into_os_string()));
        std::fs::remove_dir_all(&base).unwrap();

        assert_eq!((unset, empty), (None, None));
        assert_eq!(same, None, "the same folder in other letters");
        assert_eq!(same_unmade, None, "a folder not made yet, as written");
        assert_eq!(moved, Some(other.join("settings.json")));
    }

    /// Doctor sends to install only what install would change.
    #[test]
    fn doctor_names_a_settings_file_install_would_refuse() {
        let base = std::env::temp_dir().join(format!("daifuku-fix-{}", std::process::id()));
        let profile = base.join("profile");
        let outside = base.join("elsewhere");
        std::fs::create_dir_all(profile.join("own")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let made = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(profile.join(".claude"))
            .arg(&outside)
            .output()
            .unwrap();
        let exe = r"C:\Program Files\Daifuku\daifuku.exe";
        let mut hooked = serde_json::json!({});
        CLAUDE.add_hooks(&mut hooked, exe).unwrap();
        let own = profile.join("own").join("settings.json");
        let linked = profile.join(".claude").join("settings.json");
        let fix = |file: &Path| hooks_fix(&CLAUDE, file, exe, Some(&profile));

        let missing = fix(&own);
        std::fs::write(&own, "{ \"theme\": ").unwrap();
        let broken = fix(&own);
        std::fs::write(&own, hooked.to_string()).unwrap();
        let current = fix(&own);
        let linked_missing = fix(&linked);
        std::fs::write(outside.join("settings.json"), hooked.to_string()).unwrap();
        let linked_current = fix(&linked);
        let _ = std::fs::remove_dir(profile.join(".claude"));
        std::fs::remove_dir_all(&base).unwrap();

        assert!(made.status.success(), "{made:?}");
        assert_eq!(missing.as_deref(), Some("run `daifuku install`"));
        assert!(broken.is_some_and(|f| f.contains("is not valid JSON: repair it")));
        assert_eq!(current, None);
        assert!(linked_missing.is_some_and(|f| f.contains("leads outside your profile")));
        assert_eq!(linked_current, None, "hooks added by hand count");
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_says_why_without_an_error_number() {
        let base = std::env::temp_dir().join(format!("daifuku-unread-{}", std::process::id()));
        let profile = base.join("profile");
        let folder = profile.join("settings.json");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = r"C:\Program Files\Daifuku\daifuku.exe";
        let predicted = predict_edit(&folder, true, Some(&profile), |_| Ok(1));
        let fix = hooks_fix(&CLAUDE, &folder, exe, Some(&profile));
        let edited = edit_json(&folder, |_| Ok(1)).map_err(|e| format!("{e:#}"));
        std::fs::remove_dir_all(&base).unwrap();
        for said in [predicted.unwrap_err(), fix.unwrap(), edited.unwrap_err()] {
            assert!(said.starts_with("could not read "), "{said}");
            assert!(!said.contains("os error"), "{said}");
        }
    }

    #[test]
    fn a_settings_file_that_is_not_json_says_so_without_the_parser_message() {
        let base = std::env::temp_dir().join(format!("daifuku-notjson-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("settings.json");
        let mut said = Vec::new();
        for text in ["", "{\"a\":1,}"] {
            std::fs::write(&file, text).unwrap();
            said.push(edit_json(&file, |_| Ok(1)).map_err(|e| format!("{e:#}")));
        }
        std::fs::remove_dir_all(&base).unwrap();
        let plain = format!("{} is not valid JSON, left untouched", file.display());
        for edited in said {
            assert_eq!(edited.unwrap_err(), plain);
        }
    }

    #[test]
    fn a_settings_file_that_cannot_be_written_says_why_without_an_error_number() {
        let base = std::env::temp_dir().join(format!("daifuku-unwritten-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let locked = base.join("settings.json");
        std::fs::write(&locked, "{}").unwrap();
        let mut permissions = std::fs::metadata(&locked).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&locked, permissions.clone()).unwrap();
        let under_a_file = base.join("file").join("settings.json");
        std::fs::write(base.join("file"), "").unwrap();
        let write = edit_json(&locked, |_| Ok(1)).map_err(|e| format!("{e:#}"));
        let folder = edit_json(&under_a_file, |_| Ok(1)).map_err(|e| format!("{e:#}"));
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&locked, permissions).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        let write = write.unwrap_err();
        assert!(write.starts_with("could not write "), "{write}");
        for said in [write, folder.unwrap_err()] {
            assert!(!said.contains("os error"), "{said}");
        }
    }

    #[test]
    fn a_folder_that_only_starts_like_the_root_is_not_inside_it() {
        let base = std::env::temp_dir().join(format!("daifuku-sibling-{}", std::process::id()));
        let root = base.join("profile");
        let sibling = base.join("profile2");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let beside = stays_inside(&sibling.join("s.json"), &root);
        let rootless = stays_inside(&root.join("s.json"), &base.join("no-such-root"));
        std::fs::remove_dir_all(&base).unwrap();
        assert!(!beside, "a sibling whose name begins with the root's");
        assert!(!rootless, "a root that does not exist holds nothing");
    }

    /// A second link to the file shows whether it was rewritten in place,
    /// which a crash half way through would leave cut short, or replaced
    /// whole.
    #[test]
    fn a_settings_file_is_replaced_whole_and_only_when_changed() {
        let dir = std::env::temp_dir().join(format!("daifuku-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let link = dir.join("link.json");
        std::fs::write(&file, "{ \"theme\": \"dark\" }").unwrap();
        std::fs::hard_link(&file, &link).unwrap();
        let unchanged = edit_json(&file, |_| Ok(0));
        let text_unchanged = std::fs::read_to_string(&file).unwrap();
        let changed = edit_json(&file, |s| {
            s["hooks"] = serde_json::json!({});
            Ok(1)
        });
        let text = std::fs::read_to_string(&file).unwrap();
        let linked = std::fs::read_to_string(&link).unwrap();
        let created = edit_json(&dir.join("new.json"), |_| Ok(1));
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(unchanged.unwrap(), 0);
        assert_eq!(text_unchanged, "{ \"theme\": \"dark\" }", "not written");
        assert_eq!(changed.unwrap(), 1);
        assert!(text.contains("\"hooks\""));
        assert_eq!(linked, "{ \"theme\": \"dark\" }", "replaced, not rewritten");
        created.unwrap();
        assert_eq!(names.len(), 3, "no file left behind: {names:?}");
    }
}
