//! `daifuku`: the command line, and the hook agents call.
//!
//! ```text
//! daifuku open [fleet]   open a fleet, or bring it back
//! daifuku snap           put every fleet terminal back in its cell
//! daifuku close [fleet]  close a fleet's terminals
//! daifuku close --all    close every fleet's terminals
//! daifuku stop-agents    stop every agent, for restore to bring back later
//! daifuku next           focus the agent that has waited longest
//! daifuku demo           open six scripted demo agents
//! daifuku spawn          open one agent terminal on its own, in a folder
//! daifuku restore        open the peers from before Windows restarted again
//! daifuku label          give an agent's terminal a label
//! daifuku wait           wait until an agent is done, or waiting for you
//! daifuku group -- <cmd> run a program in a group at one priority
//! daifuku heavy -- <cmd> run a build one at a time with the others, at idle
//! daifuku status         what the daemon knows
//! daifuku reload         re-read the config
//! daifuku stop           stop the daemon
//! daifuku hook           read a hook event on stdin and report it (for agents)
//! daifuku status-line    report an account's limits from Claude Code's status line
//! daifuku schema         print the config file's JSON schema
//! daifuku config         open the config file in your editor
//! daifuku config validate check a config file without the daemon
//! daifuku install        install for this user (administrator terminal)
//! daifuku uninstall      remove it again
//! daifuku install --dry-run, uninstall --dry-run   what they would do
//! daifuku doctor         check the setup
//! ```
//!
//! Double-clicked in Explorer, with no command, it offers to install. The
//! Uninstall button in Settings > Apps runs `uninstall --from-settings`.
//!
//! Every command but the hidden ones takes `--json`, install and uninstall
//! only with `--dry-run`: one JSON document on standard output, errors
//! included, described in `docs/json-output.md`.

#[cfg(windows)]
mod demo;
#[cfg(windows)]
mod install;
mod local;
mod output;
#[cfg(windows)]
mod users;
mod validate;
mod wait;

use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use daifuku_core::config::Config;
use daifuku_core::protocol::{LoggedEvent, Request};
use output::{ErrorCode, ErrorDoc, Finding};

// The `--json` flag, the same on every command that takes it. A doc comment
// here would become the about text of each command it is flattened into.
#[derive(Args, Debug, Clone, Copy, Default)]
struct Format {
    /// Print one JSON document on standard output, errors included.
    #[arg(long)]
    json: bool,
}

#[derive(Parser)]
#[command(
    name = "daifuku",
    bin_name = "daifuku",
    version,
    about = "Fleets of agent terminals, in a grid, coloured by what each agent is doing.",
    after_help = "The daemon runs with your own rights unless the config sets \"elevated\": true. Then the commands that talk to it, open to stop, need an administrator terminal, and from any other, status says only what it can tell without the daemon."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Open a fleet, or bring it back if it is open. The first fleet in the
    /// config when no name is given.
    Open {
        /// The fleet's name.
        fleet: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Put every fleet terminal back in its cell.
    Snap {
        #[command(flatten)]
        format: Format,
    },
    /// Close a fleet's terminals. The first fleet when no name is given.
    Close {
        /// The fleet's name.
        fleet: Option<String>,
        /// Close every open fleet instead.
        #[arg(long, conflicts_with = "fleet")]
        all: bool,
        /// Close only this terminal: a fleet's, a peer or one an agent
        /// reports from, by its window handle or its label.
        #[arg(long, value_name = "WINDOW_OR_LABEL", conflicts_with_all = ["fleet", "all"])]
        terminal: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Focus the agent that has waited longest for you.
    Next {
        #[command(flatten)]
        format: Format,
    },
    /// Open six scripted demo agents: Daifuku without a real agent.
    Demo {
        #[command(flatten)]
        format: Format,
    },
    /// Open one agent terminal on its own, in the folder it works in, with
    /// the command, profile, account and administrator setting of a fleet. The
    /// variables an agent sets for itself are left out of its environment.
    Spawn {
        /// The folder it works in; this one when left out.
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// Its title, for people and for `daifuku status`.
        #[arg(long)]
        label: Option<String>,
        /// A session to resume, by its id.
        #[arg(long)]
        resume: Option<String>,
        /// The fleet whose command it runs. Left out, the fleet of the
        /// terminal this runs in, else the first one.
        #[arg(long)]
        fleet: Option<String>,
        /// The monitor to put it on, as a fleet's `monitor` takes it.
        #[arg(long)]
        monitor: Option<String>,
        /// The part of the monitor it fills: full, left, right, top or
        /// bottom. With neither this nor --monitor it takes a free cell of
        /// its fleet while the fleet is open, else the fleet's monitor and
        /// area.
        #[arg(long)]
        area: Option<String>,
        /// Run it in a group at this priority, idle, below-normal or normal,
        /// instead of its fleet's.
        #[arg(long, value_parser = parse_priority)]
        priority: Option<daifuku_core::config::Priority>,
        /// Take a cell of the fleet's grid, the first free one or the one
        /// numbered, and be one of its terminals: placed, snapped and closed
        /// with it.
        #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "free", conflicts_with_all = ["monitor", "area"])]
        cell: Option<daifuku_core::peer::Cell>,
        #[command(flatten)]
        format: Format,
    },
    /// Stop every agent at once: close every fleet's terminals and every
    /// peer, keep each session for `daifuku restore`, and end what the agents
    /// started that outlives its terminal.
    StopAgents {
        /// Only say what it would close, keep and end.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Open the peers `daifuku spawn` opened that were still open when
    /// Windows last stopped, you signed out or Windows Terminal itself ended,
    /// and the terminals closed with their fleet or by `daifuku stop-agents`,
    /// each resuming its last session in its folder.
    Restore {
        /// Only list them.
        #[arg(long)]
        dry_run: bool,
        /// Forget them instead of opening them.
        #[arg(long)]
        forget: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Give an agent's terminal a label, which `status` shows and `wait`
    /// takes. The label goes with the session the terminal runs, also when
    /// another terminal resumes it. Without a label, take it away.
    Label {
        /// The terminal's window handle, as `status` lists it, in decimal or
        /// as 0x and hex.
        #[arg(value_parser = parse_window)]
        window: u64,
        /// The label.
        label: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Wait until an agent's terminal reaches a state: by default until its
    /// agent's next turn ends, done, waiting for you or failed, or the agent
    /// exits.
    Wait {
        /// The terminal: its window handle or its label.
        target: String,
        /// The state to wait for.
        #[arg(long, value_enum, default_value = "turn")]
        until: wait::Until,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 3600, value_parser = parse_digits::<u64>)]
        timeout: u64,
        #[command(flatten)]
        format: Format,
    },
    /// Run a program in a group of its own: everything it starts runs at the
    /// group's priority, which none of it can raise, and ends when the
    /// program does or its terminal closes.
    Group {
        /// idle, below-normal or normal.
        #[arg(long, default_value = "normal", value_parser = parse_priority)]
        priority: daifuku_core::config::Priority,
        /// The program and its arguments, after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// Run a build or a test run in a group, one at a time with every other
    /// heavy job in this session, at idle priority unless told otherwise.
    Heavy {
        /// idle, below-normal or normal.
        #[arg(long, default_value = "idle", value_parser = parse_priority)]
        priority: daifuku_core::config::Priority,
        /// The program and its arguments, after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// The terminal window process `pid` runs in, as a number on one line,
    /// or nothing. The daemon asks this rather than attach to an agent's
    /// console itself, which would end it if that console closed.
    #[command(hide = true)]
    ConsoleWindow {
        /// The process.
        #[arg(value_parser = parse_digits::<u32>)]
        pid: u32,
    },
    /// One scripted demo agent. `daifuku demo` starts these.
    #[command(hide = true)]
    DemoAgent {
        /// Which of the fleet's terminals this is, from 1.
        number: Option<usize>,
    },
    /// Show fleets, agents, hotkeys and the config in use. From a terminal
    /// that is not elevated, when the daemon runs elevated: whether Daifuku
    /// is installed and running, and the config.
    Status {
        #[command(flatten)]
        format: Format,
    },
    /// Re-read the config file.
    Reload {
        #[command(flatten)]
        format: Format,
    },
    /// Stop the daemon.
    Stop {
        #[command(flatten)]
        format: Format,
    },
    /// Report one hook event, read from standard input. Agents call this;
    /// it always exits 0, so it can never disturb one, and prints nothing
    /// but a task the daemon hands the agent.
    #[command(hide = true)]
    Hook {
        /// Wait for the daemon's answer to a `Stop`, which may hand the
        /// agent its next task. Only for an agent that reads the answer:
        /// Claude Code, with the hook not running in the background.
        #[arg(long)]
        ask: bool,
    },
    /// The tasks fleets work through from their backlogs: what is open,
    /// which terminal has which, and what goes out next.
    #[command(args_conflicts_with_subcommands = true)]
    Task {
        #[command(subcommand)]
        action: Option<TaskAction>,
        #[command(flatten)]
        format: Format,
    },
    /// What happened to the accounts and fleets since the daemon started:
    /// a window reached its stop, started over or may take more, or an
    /// agent finished its turn while its backlog has a task for it.
    Events {
        /// Print each new event as it comes, until stopped.
        #[arg(long)]
        follow: bool,
        /// Only the events numbered above this one. With `--follow`, a new
        /// daemon below it is followed from its first event, and one already
        /// past it cannot be told from the old one.
        #[arg(long, value_parser = parse_digits::<u64>)]
        after: Option<u64>,
        #[command(flatten)]
        format: Format,
    },
    /// Report how much of its limits the agent's account has used, read
    /// from what Claude Code hands its status line, and print it as one
    /// line. Set it as Claude Code's status line command, or pipe your own
    /// status line's input into it. Always exits 0.
    StatusLine {
        /// Report only, print nothing: for a status line of your own.
        #[arg(long)]
        quiet: bool,
    },
    /// Print the config file's JSON schema.
    Schema {
        #[command(flatten)]
        format: Format,
    },
    /// Open the config file in your editor, asking Windows for
    /// administrator rights when this terminal may not write it. Every key in
    /// it is optional.
    #[command(args_conflicts_with_subcommands = true)]
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
        /// Print where the config file is instead.
        #[arg(long)]
        path: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Install for this user: Program Files, the hooks for Claude Code and
    /// Codex, and a logon task only for an elevated daemon. Needs an
    /// administrator terminal.
    Install {
        /// Leave Claude Code's and Codex's settings alone.
        #[arg(long)]
        no_hooks: bool,
        /// Stop a running daemon and do not start it again; the next
        /// `daifuku` command or agent hook starts it, an elevated one its
        /// logon task at the next sign-in.
        #[arg(long)]
        no_start: bool,
        /// Wait for Enter at the end, so the window the offer to install
        /// opened stays until it is read.
        #[arg(long, hide = true)]
        pause: bool,
        /// Print what install would do and change nothing. Needs no
        /// administrator terminal.
        #[arg(long)]
        dry_run: bool,
        /// With --dry-run, print the plan as one JSON document.
        #[arg(long, requires = "dry_run")]
        json: bool,
    },
    /// Remove the program, any logon task and Daifuku's hooks. Keeps the
    /// config, the logs and the saved state unless --purge. Needs an
    /// administrator terminal.
    Uninstall {
        /// Also delete the config, the logs and the saved state.
        #[arg(long)]
        purge: bool,
        /// Print what uninstall would do and change nothing. Needs no
        /// administrator terminal.
        #[arg(long)]
        dry_run: bool,
        /// With --dry-run, print the plan as one JSON document.
        #[arg(long, requires = "dry_run")]
        json: bool,
        /// Started by the Uninstall button in Settings > Apps: ask Windows
        /// for administrator rights when there are none, and keep the
        /// window open a while at the end.
        #[arg(long, hide = true, conflicts_with = "dry_run")]
        from_settings: bool,
    },
    /// Check the setup and say how to fix anything wrong.
    Doctor {
        #[command(flatten)]
        format: Format,
    },
}

#[derive(Subcommand)]
enum TaskAction {
    /// Take a task back from the terminal it went to, which then gets the
    /// next one. While its backlog lists it open, the next idle agent gets
    /// it.
    Release {
        /// The task's id, as its heading in the backlog starts.
        id: String,
        #[command(flatten)]
        format: Format,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Check a config file the way the daemon reads it, without the daemon
    /// and without administrator rights. Changes nothing.
    Validate {
        /// The file to check; the config file in use when left out.
        file: Option<std::path::PathBuf>,
        #[command(flatten)]
        format: Format,
    },
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if std::env::args_os().len() <= 1
        && let Some(code) = from_explorer()
    {
        return code;
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return usage_error(&e, std::env::args_os().any(|a| a == "--json")),
    };
    match cli.command {
        Command::Hook { ask } => {
            hook(ask);
            ExitCode::SUCCESS
        }
        Command::StatusLine { quiet } => {
            status_line(quiet);
            ExitCode::SUCCESS
        }
        // The schema is JSON already; --json leaves it as it is.
        Command::Schema { .. } => {
            print!("{}", Config::schema());
            ExitCode::SUCCESS
        }
        Command::Config {
            action: Some(ConfigAction::Validate { file, format }),
            ..
        } => config_validate(file, format.json),
        Command::Config {
            path: true, format, ..
        } => config_path(format.json),
        Command::Config {
            path: false,
            format: Format { json: false },
            ..
        } => setup_result(edit_config().map(|file| {
            println!("opened       {}", file.display());
            println!("\n{AFTER_CONFIG}");
        })),
        Command::Config {
            path: false,
            format: Format { json: true },
            ..
        } => match edit_config() {
            Ok(_) => {
                output::print_json(&output::Done { ok: true });
                ExitCode::SUCCESS
            }
            Err(e) => {
                let code = if cfg!(windows) {
                    ErrorCode::Config
                } else {
                    ErrorCode::Unsupported
                };
                fail_json(code, &format!("{e:#}"))
            }
        },
        Command::Install {
            dry_run: true,
            no_hooks,
            no_start,
            json,
            ..
        } => dry_run_cmd(install_dry_run(no_hooks, no_start), json),
        Command::Uninstall {
            dry_run: true,
            purge,
            json,
            ..
        } => dry_run_cmd(uninstall_dry_run(purge), json),
        Command::Install {
            no_hooks,
            no_start,
            pause,
            ..
        } => {
            let result = install_cmd(no_hooks, no_start);
            if pause && let Ok(ready) = &result {
                println!("{}", last_word(*ready));
            }
            let code = setup_result(result.map(drop));
            if pause {
                wait_for_enter();
            }
            code
        }
        Command::Uninstall {
            purge,
            from_settings: true,
            ..
        } => uninstall_from_settings(purge),
        Command::Uninstall { purge, .. } => setup_result(uninstall_cmd(purge).map(drop)),
        Command::Doctor { format } => doctor_cmd(format.json),
        Command::Open { fleet, format } => control(&Request::Open { fleet }, format.json),
        Command::Snap { format } => control(&Request::Snap, format.json),
        Command::Close {
            terminal: Some(terminal),
            format,
            ..
        } => control(&Request::CloseTerminal { terminal }, format.json),
        Command::Close {
            all: true, format, ..
        } => control(&Request::CloseAll, format.json),
        Command::Close { fleet, format, .. } => control(&Request::Close { fleet }, format.json),
        Command::StopAgents { dry_run, format } => {
            control(&Request::StopAgents { dry_run }, format.json)
        }
        Command::Next { format } => control(&Request::Next, format.json),
        Command::Demo { format } => control(&Request::Demo, format.json),
        Command::Spawn {
            dir,
            label,
            resume,
            fleet,
            monitor,
            area,
            priority,
            cell,
            format,
        } => match spawn_request(
            dir,
            label,
            resume,
            fleet,
            monitor.as_deref(),
            area.as_deref(),
        ) {
            Ok(spawn) => control(
                &Request::Spawn(daifuku_core::peer::Spawn {
                    priority,
                    cell,
                    from: spawn.fleet.is_none().then(own_terminal).flatten(),
                    ..spawn
                }),
                format.json,
            ),
            Err(message) => spawn_usage(&message, format.json),
        },
        Command::DemoAgent { number } => {
            demo_agent(number);
            ExitCode::SUCCESS
        }
        Command::ConsoleWindow { pid } => console_window(pid),
        Command::Status { format } => status_cmd(format.json),
        Command::Restore {
            dry_run,
            forget,
            format,
        } => control(&Request::Restore { dry_run, forget }, format.json),
        Command::Label {
            window,
            label,
            format,
        } => control(&Request::Label { window, label }, format.json),
        Command::Wait {
            target,
            until,
            timeout,
            format,
        } => wait_cmd(&target, until, timeout, format.json),
        Command::Group { priority, command } => group_cmd(priority, false, &command),
        Command::Heavy { priority, command } => group_cmd(priority, true, &command),
        Command::Task {
            action: Some(TaskAction::Release { id, format }),
            ..
        } => control(&Request::TaskRelease { id }, format.json),
        Command::Task { format, .. } => control(&Request::Tasks, format.json),
        Command::Events {
            follow,
            after,
            format,
        } => events_cmd(after, follow, format.json),
        Command::Reload { format } => control(&Request::Reload, format.json),
        Command::Stop { format } => control(&Request::Stop, format.json),
    }
}

/// A command line that did not parse. With `--json` anywhere in it, the
/// error is the JSON error with code `usage`; help and version requests,
/// and everything without `--json`, go the way clap always takes them.
fn usage_error(e: &clap::Error, json: bool) -> ExitCode {
    use clap::error::ErrorKind;
    let asked = matches!(
        e.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    if !json || asked {
        e.exit();
    }
    output::print_json(&ErrorDoc::new(ErrorCode::Usage, &usage_message(e)));
    // What clap exits with on a usage error.
    ExitCode::from(2)
}

/// `spawn` arguments clap took that still make no request, such as a
/// misspelt monitor: a usage error as clap's own, with or without `--json`.
fn spawn_usage(message: &str, json: bool) -> ExitCode {
    if json {
        output::print_json(&ErrorDoc::new(ErrorCode::Usage, message));
    } else {
        eprintln!("daifuku: {message}");
    }
    ExitCode::from(2)
}

/// The first line of clap's error, without its `error: ` in front. A line
/// that ends in a colon takes the next one along, which names what it means.
fn usage_message(e: &clap::Error) -> String {
    let text = e.render().to_string();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    let first = first.strip_prefix("error: ").unwrap_or(first);
    match lines.next() {
        Some(next) if first.ends_with(':') => format!("{first} {next}"),
        _ => first.to_owned(),
    }
}

/// Prints the JSON error and returns the failure exit code.
fn fail_json(code: ErrorCode, message: &str) -> ExitCode {
    output::print_json(&ErrorDoc::new(code, message));
    ExitCode::FAILURE
}

/// What `daifuku` started with no command does.
#[derive(Debug, PartialEq, Eq)]
enum Bare {
    /// Print the help, as there is a terminal to type a command in.
    Help,
    /// Offer to install: Explorer started it, in a console of its own.
    /// `elevate` when it has to ask Windows for administrator rights first.
    Offer { elevate: bool },
}

/// What to do with no command: offer to install only when this process is
/// alone in its console and someone can answer at the keyboard. In a
/// terminal, or with input from a file or a pipe, it prints the help.
#[cfg_attr(not(windows), allow(dead_code))]
fn bare(own_console: bool, typed_input: bool, elevated: bool) -> Bare {
    if own_console && typed_input {
        Bare::Offer { elevate: !elevated }
    } else {
        Bare::Help
    }
}

/// The last word of an install started by a double click: `ready` as
/// `install::install` returns it.
#[cfg_attr(not(windows), allow(dead_code))]
const fn last_word(ready: bool) -> &'static str {
    if ready {
        "\nDaifuku is installed. In a new terminal, `daifuku doctor` checks the setup and `daifuku config` opens the settings."
    } else {
        "\nThe daemon does not run yet: look through the config, then open this program once more, or run `daifuku install` from an administrator terminal."
    }
}

/// The line that ends the offer to install; Windows asks only with `elevate`.
#[cfg_attr(not(windows), allow(dead_code))]
const fn go_on(elevate: bool) -> &'static str {
    if elevate {
        "Windows asks for permission next. Press Enter to install, or close this window to stop."
    } else {
        "Press Enter to install, or close this window to stop."
    }
}

/// The offer to install, when Explorer started this with no command.
/// `None` when this is not that case and the help should print instead.
#[cfg(windows)]
fn from_explorer() -> Option<ExitCode> {
    use daifuku_win::{elevate, process};
    use std::io::IsTerminal;

    let Bare::Offer { elevate: ask } = bare(
        elevate::console_is_own(),
        std::io::stdin().is_terminal(),
        process::current_is_elevated(),
    ) else {
        return None;
    };
    let Ok(exe) = std::env::current_exe() else {
        return Some(ExitCode::FAILURE);
    };
    // The daifuku.exe a release publishes on its own carries the daemon;
    // the one in the zip needs it next to it.
    if install::daemon_for(&exe).is_none() {
        println!("daifukud.exe is not in this folder, and Daifuku needs both programs.");
        println!(
            "If you opened daifuku.exe inside the zip, extract the zip first (right-click it, Extract All), then open daifuku.exe in the new folder."
        );
        wait_for_enter();
        return Some(ExitCode::FAILURE);
    }
    println!(
        "This installs Daifuku: it copies it to Program Files, starts it and adds its hooks to Claude Code and Codex."
    );
    println!("It needs a Windows account that is an administrator itself.");
    println!("{}", go_on(ask));
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
        return Some(ExitCode::FAILURE);
    }
    if !ask {
        let result = install_cmd(false, false);
        if let Ok(ready) = &result {
            println!("{}", last_word(*ready));
        }
        let code = setup_result(result.map(drop));
        wait_for_enter();
        return Some(code);
    }
    // The install runs in a window of its own, which waits for Enter at the
    // end; this one has nothing left to say and closes.
    match elevate::run_elevated(&exe, "install --pause") {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(e) => {
            if elevate::declined(&e) {
                println!("Nothing was installed: Windows was not given permission.");
            } else {
                println!(
                    "Windows could not start the install: {}",
                    daifuku_core::config::io_reason(&e)
                );
            }
            wait_for_enter();
            Some(ExitCode::FAILURE)
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn wait_for_enter() {
    println!("\nPress Enter to close this window.");
    let _ = std::io::stdin().read_line(&mut String::new());
}

/// How long the window the Uninstall button in Settings opened stays after
/// the removal, unless Enter closes it sooner.
#[cfg_attr(not(windows), allow(dead_code))]
const LINGER: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits for Enter, or [`LINGER`] at most: nobody may be there to press
/// it, and a window that waited for good would keep Settings waiting too.
/// Without a keyboard to read from it does not wait at all.
#[cfg_attr(not(windows), allow(dead_code))]
fn wait_a_while() {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return;
    }
    println!(
        "\nPress Enter to close this window; it closes by itself in {} seconds.",
        LINGER.as_secs()
    );
    let (pressed, enter) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = pressed.send(());
    });
    let _ = enter.recv_timeout(LINGER);
}

/// `uninstall` as the Uninstall button in Settings > Apps starts it: in a
/// console window of its own, maybe without administrator rights. Without
/// them it asks Windows, runs itself again elevated in a window of its own
/// and waits for that one, so Settings lists the apps again only once
/// Daifuku is gone. Elevated, it removes Daifuku, says what it removed and
/// leaves the window up a while to be read.
#[cfg(windows)]
fn uninstall_from_settings(purge: bool) -> ExitCode {
    use daifuku_win::{elevate, process};

    // Settings may start it in any folder, the one about to be deleted
    // included, and a folder a process is in cannot be deleted.
    let _ = std::env::set_current_dir(std::env::temp_dir());
    if process::current_is_elevated() {
        println!("Removing Daifuku.\n");
        let result = uninstall_cmd(purge);
        match result {
            Ok(true) => println!("\nDaifuku is removed."),
            Ok(false) => println!("\nDaifuku is removed for you."),
            Err(_) => {}
        }
        let code = setup_result(result.map(drop));
        wait_a_while();
        return code;
    }
    let Ok(exe) = std::env::current_exe() else {
        return ExitCode::FAILURE;
    };
    println!("Removing Daifuku. Windows asks for permission next.");
    let mut args = install::FROM_SETTINGS.to_owned();
    if purge {
        args.push_str(" --purge");
    }
    match elevate::start_elevated(&exe, &args) {
        Ok(started) => {
            // The removal shows in the new window; this one has nothing
            // more to say.
            if elevate::console_is_own() {
                elevate::leave_console();
            }
            match started.wait() {
                Ok(0) => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            }
        }
        Err(e) => {
            if elevate::declined(&e) {
                println!("Nothing was removed: Windows was not given permission.");
            } else {
                println!(
                    "Windows could not start the removal: {}",
                    daifuku_core::config::io_reason(&e)
                );
            }
            wait_a_while();
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn uninstall_from_settings(purge: bool) -> ExitCode {
    setup_result(uninstall_cmd(purge).map(drop))
}

/// Opens the config in the program Windows opens `.json` files with, or in
/// Notepad, and returns the file. An elevated daemon's config only
/// administrators may change, so from a terminal that is not elevated the
/// editor starts after the Windows prompt; an ordinary daemon's the user may
/// write, and the editor starts with the user's own rights.
#[cfg(windows)]
fn edit_config() -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context;
    use daifuku_win::{elevate, paths, process};

    let file = paths::config_file().context("no ProgramData folder")?;
    if !file.is_file() {
        anyhow::bail!(
            "there is no config at {} yet; `daifuku install` writes one",
            file.display()
        );
    }
    let prompt = !process::current_is_elevated() && !writable(&file);
    let notepad = paths::system_dir().map(|d| d.join("notepad.exe"));
    let quoted = format!("\"{}\"", file.display());
    let mut last = None;
    for editor in elevate::opens(".json").into_iter().chain(notepad) {
        let started = if prompt {
            elevate::run_elevated(&editor, &quoted)
        } else {
            elevate::run(&editor, &quoted)
        };
        match started {
            Ok(()) => return Ok(file),
            Err(e) if elevate::declined(&e) => {
                anyhow::bail!("Windows was not given permission, so the config stays as it is");
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.map_or_else(
        || anyhow::anyhow!("found no editor"),
        |e| {
            anyhow::anyhow!(
                "could not open an editor: {}",
                daifuku_core::config::io_reason(&e)
            )
        },
    ))
}

/// Whether this process may write `file`. Opened for writing and closed
/// again, which changes nothing in it.
#[cfg(windows)]
fn writable(file: &std::path::Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(file).is_ok()
}

#[cfg(not(windows))]
fn edit_config() -> anyhow::Result<std::path::PathBuf> {
    anyhow::bail!("daifuku runs on Windows only")
}

#[cfg(windows)]
fn demo_agent(number: Option<usize>) {
    demo::run(number);
}

#[cfg(not(windows))]
fn demo_agent(_: Option<usize>) {}

fn setup_result(r: anyhow::Result<()>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("daifuku: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn install_cmd(no_hooks: bool, no_start: bool) -> anyhow::Result<bool> {
    install::install(&install::Options { no_hooks, no_start })
        .inspect_err(|e| install::log_failure("install", e))
}

#[cfg(windows)]
fn uninstall_cmd(purge: bool) -> anyhow::Result<bool> {
    install::uninstall(purge).inspect_err(|e| install::log_failure("uninstall", e))
}

#[cfg(windows)]
fn install_dry_run(no_hooks: bool, no_start: bool) -> anyhow::Result<output::Plan> {
    install::install_dry_run(&install::Options { no_hooks, no_start })
}

#[cfg(windows)]
fn uninstall_dry_run(purge: bool) -> anyhow::Result<output::Plan> {
    install::uninstall_dry_run(purge)
}

#[cfg(not(windows))]
fn install_dry_run(_: bool, _: bool) -> anyhow::Result<output::Plan> {
    anyhow::bail!("daifuku runs on Windows only")
}

#[cfg(not(windows))]
fn uninstall_dry_run(_: bool) -> anyhow::Result<output::Plan> {
    anyhow::bail!("daifuku runs on Windows only")
}

/// Prints the plan of a dry run, as lines or as one JSON document.
fn dry_run_cmd(plan: anyhow::Result<output::Plan>, json: bool) -> ExitCode {
    match plan {
        Ok(plan) if json => {
            output::print_json(&plan);
            ExitCode::SUCCESS
        }
        Ok(plan) => {
            for line in plan.lines() {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) if json => {
            let code = if cfg!(windows) {
                ErrorCode::Internal
            } else {
                ErrorCode::Unsupported
            };
            fail_json(code, &format!("{e:#}"))
        }
        Err(e) => setup_result(Err(e)),
    }
}

/// Runs the doctor. Its exit code says whether every check passed, with
/// `--json` too.
#[cfg(windows)]
fn doctor_cmd(json: bool) -> ExitCode {
    let ok = if json {
        let mut report = output::DoctorReport::new();
        install::doctor(&mut |f| {
            if let output::Finding::Note(note) = &f
                && note.starts_with(install::BUSY_NOTE)
            {
                eprintln!("{note}");
            }
            report.add(f);
        });
        output::print_json(&report);
        report.ok
    } else {
        install::doctor(&mut |f| println!("{}", f.line()))
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(windows))]
fn install_cmd(_: bool, _: bool) -> anyhow::Result<bool> {
    anyhow::bail!("daifuku runs on Windows only")
}

#[cfg(not(windows))]
fn uninstall_cmd(_: bool) -> anyhow::Result<bool> {
    anyhow::bail!("daifuku runs on Windows only")
}

#[cfg(not(windows))]
fn doctor_cmd(json: bool) -> ExitCode {
    if json {
        fail_json(ErrorCode::Unsupported, "daifuku runs on Windows only")
    } else {
        ExitCode::FAILURE
    }
}

/// Whether the config on disk asks for an elevated daemon. An elevated one
/// may be started only without a prompt at logon by its task, never raised
/// here, so the CLI leaves it to the task.
#[cfg(windows)]
fn config_wants_elevated() -> bool {
    install::config_on_disk().is_ok_and(|c| c.elevated)
}

/// Starts the daemon with the user's own rights when none is listening, for
/// the default install that has no logon task. `daifukud.exe` sits next to
/// this program. Returns whether the daemon answers afterwards.
///
/// It runs with the user's own rights also when this command runs as
/// administrator, and holds nothing of this process: not its output, which
/// an agent reads to its end, nor its folder or its environment.
///
/// An elevated daemon is never started here: it would need a prompt, and the
/// config that asks for it keeps a logon task for exactly that reason. Nor
/// one while install or uninstall is changing the binaries.
#[cfg(windows)]
fn start_daemon() -> bool {
    use daifuku_win::pipe::{Pipe, send};
    if config_wants_elevated() {
        return false;
    }
    let Some(daemon) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("daifukud.exe")))
        .filter(|d| d.is_file())
    else {
        return false;
    };
    if daifuku_win::setup::install_running()
        || daifuku_win::process::start_detached(&daemon).is_err()
    {
        return false;
    }
    // Wait, but not for long, for it to begin listening.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if send(Pipe::Hook, "{}\n", std::time::Duration::from_millis(100)).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

#[cfg(windows)]
fn hook(ask: bool) {
    use daifuku_core::protocol::{HookAnswer, HookMessage, from_line, to_line};
    use daifuku_core::state::{HookEvent, Transition};
    use daifuku_win::pipe::{Pipe, send};
    use daifuku_win::{console, process};

    // Stamped before anything slow, reading the event included, so the
    // order of the stamps is the order the agent ran its hooks in. Not by
    // the wall clock: set back, it would make every later event look older
    // than the last one applied.
    let at = Some(daifuku_win::clock::ticks());
    // Read as it comes, with no cap: a tool event for a large edit carries
    // the whole file, and only the few fields Daifuku needs are kept.
    let Ok(mut event) = HookEvent::from_hook_input(std::io::stdin().lock()) else {
        return;
    };
    event.daifuku_at = at;
    // An event that changes nothing is not worth a process walk.
    if event.transition() == Transition::Ignore {
        return;
    }
    // A long notification must not make the line too long for the pipe.
    event.trim();
    // Only the session's own stop, and only while a fleet works a backlog:
    // otherwise there is no task to wait for. Never for an elevated agent,
    // as any process of the user's can write the backlog.
    let ask = ask
        && event.hook_event_name == "Stop"
        && event.agent_id.is_none()
        && !process::current_is_elevated()
        && backlog_in_config();
    let Some((window, agent)) = console::terminal_window_of(process::current()) else {
        return;
    };
    let mut message = HookMessage {
        window,
        event,
        pid: agent,
        ask,
    };
    let Ok(line) = to_line(&message) else {
        return;
    };
    // A short wait: an agent that waits for its hook must never notice a
    // daemon that is busy or not running.
    let wait = std::time::Duration::from_millis(100);
    let deliver = |wait| {
        if ask {
            daifuku_win::pipe::ask(&line, wait, HOOK_ANSWER).map(Some)
        } else {
            send(Pipe::Hook, &line, wait).map(|_| None)
        }
    };
    let gone = |sent: &std::io::Result<_>| matches!(sent, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    // An agent that was open at an uninstall keeps its hooks to its end. While
    // another user has Daifuku the program is still there, and must not come
    // back for this one.
    let left = || {
        daifuku_win::paths::install_dir()
            .zip(daifuku_win::setup::user_sid())
            .is_some_and(|(dir, sid)| {
                users::noted(&users::note_of(&dir, &sid)) == users::Noted::Left
            })
    };
    let start = || !left() && start_daemon();
    let mut sent = deliver(wait);
    // During an update no daemon runs, and none may be started. Agents run
    // their hooks in the background, so waiting it out holds nobody up; for
    // the one that asks, an agent rests a few seconds longer, and it goes on
    // as a plain report, as the time to answer is short by then. Codex waits
    // for the end of a session, which the daemon sees by itself.
    if gone(&sent)
        && message.event.hook_event_name != "SessionEnd"
        && wait::past_install(daifuku_win::setup::install_running, || {
            std::thread::sleep(wait::INSTALL_PAUSE);
        })
    {
        message.ask = false;
        let Ok(plain) = to_line(&message) else {
            return;
        };
        let deliver =
            || send(Pipe::Hook, &plain, std::time::Duration::from_millis(500)).map(|_| None);
        if gone(&deliver()) && start() {
            let _ = deliver();
        }
        return;
    }
    // The default install has no logon task, so the first event of a session
    // finds no daemon: start one and let the agent carry on. Later events
    // find it running and pay nothing for this.
    if gone(&sent) && start() {
        sent = deliver(std::time::Duration::from_secs(1));
    }
    let task = sent
        .ok()
        .flatten()
        .and_then(|reply| from_line::<HookAnswer>(&reply).ok())
        .and_then(|a| a.task);
    if let Some(task) = task {
        println!("{}", stop_block(&task));
    }
}

/// How long a hook that asks waits for the daemon's answer: more than the
/// daemon takes at most, so a task handed out always arrives.
#[cfg(windows)]
const HOOK_ANSWER: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a fleet in the config works a backlog. The config is readable by
/// every user.
#[cfg(windows)]
fn backlog_in_config() -> bool {
    may_work_a_backlog(&install::config_on_disk())
}

/// Whether the config on disk, as it read, may have a fleet working a backlog. One that does
/// not read may: the daemon keeps the last good one in use, backlog and all.
#[cfg_attr(not(windows), allow(dead_code))]
fn may_work_a_backlog(config: &Result<daifuku_core::config::Config, String>) -> bool {
    match config {
        Ok(c) => c.fleets.iter().any(|f| f.backlog.is_some()),
        Err(_) => true,
    }
}

/// What a `Stop` hook prints for the agent to go on with `task` instead of
/// stopping, in Claude Code's words.
#[cfg_attr(not(windows), allow(dead_code))]
fn stop_block(task: &str) -> String {
    serde_json::json!({ "decision": "block", "reason": task }).to_string()
}

#[cfg(not(windows))]
fn hook(_: bool) {
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
}

/// Reports the limits Claude Code hands its status line to the daemon, for
/// the account in `CLAUDE_CONFIG_DIR` or else the profile's, and prints
/// them unless `quiet`. Never fails: a status line that errs shows nothing.
fn status_line(quiet: bool) {
    use std::io::Read;

    use daifuku_core::usage::Limits;

    // A few kilobytes at most; the cap keeps a runaway writer from filling
    // memory.
    let mut input = Vec::new();
    let _ = std::io::stdin()
        .lock()
        .take(1 << 20)
        .read_to_end(&mut input);
    let Ok(usage) = Limits::from_status_line(input.as_slice()) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let line = usage.line(now);
    // Printed before reporting: finding the terminal borrows its console,
    // which can leave standard output on that console instead of the pipe
    // or file it was. Measured on CI.
    if !quiet && !line.is_empty() {
        println!("{line}");
    }
    report_usage(usage);
}

/// Sends `usage` down the hook pipe with the account's folder and the
/// terminal this runs in. Even with no numbers yet: the daemon then knows
/// which account the terminal runs on.
#[cfg(windows)]
fn report_usage(usage: daifuku_core::usage::Limits) {
    use daifuku_core::protocol::{HookLine, UsageReport, to_line};
    use daifuku_win::pipe::{Pipe, send};
    use daifuku_win::{console, process};

    let folder = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|f| !f.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| std::path::Path::new(&p).join(".claude"))
        });
    let Some(folder) = folder else { return };
    let report = HookLine::Usage(UsageReport {
        usage,
        folder: folder.display().to_string(),
        window: console::terminal_window_of(process::current()).map(|(w, _)| w),
    });
    let Ok(line) = to_line(&report) else { return };
    // As short a wait as a hook's: the status line must never lag.
    let _ = send(Pipe::Hook, &line, std::time::Duration::from_millis(100));
}

#[cfg(not(windows))]
const fn report_usage(_: daifuku_core::usage::Limits) {}

#[cfg(windows)]
fn config_path(json: bool) -> ExitCode {
    match daifuku_win::paths::config_file() {
        Some(p) if json => {
            output::print_json(&output::ConfigPath {
                path: p.display().to_string(),
            });
            ExitCode::SUCCESS
        }
        Some(p) => {
            println!("{}", p.display());
            ExitCode::SUCCESS
        }
        None if json => fail_json(ErrorCode::Config, "no ProgramData folder"),
        None => {
            eprintln!("daifuku: no ProgramData folder");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn config_path(json: bool) -> ExitCode {
    if json {
        return fail_json(ErrorCode::Unsupported, "daifuku runs on Windows only");
    }
    eprintln!("daifuku runs on Windows only");
    ExitCode::FAILURE
}

/// Checks a config file, the one in use when `file` is `None`, and says
/// whether the daemon would load it. Exits 1 when it would not.
fn config_validate(file: Option<std::path::PathBuf>, json: bool) -> ExitCode {
    let fail = |code: ErrorCode, message: &str| {
        if json {
            fail_json(code, message)
        } else {
            eprintln!("daifuku: {message}");
            ExitCode::FAILURE
        }
    };
    let installed = file.is_none();
    let file = match file.map_or_else(default_config_file, Ok) {
        Ok(file) => file,
        Err((code, message)) => return fail(code, &message),
    };
    let path = file.display().to_string();
    #[cfg(windows)]
    let checked = if installed {
        validate::read(&file, daifuku_win::setup::read_config)
    } else {
        validate::file(&file)
    };
    // There is no installed one here: the file was named.
    #[cfg(not(windows))]
    let checked = {
        let _ = installed;
        validate::file(&file)
    };
    match checked {
        Ok(()) if json => {
            output::print_json(&output::Validated { ok: true, path });
            ExitCode::SUCCESS
        }
        Ok(()) => {
            println!(
                "{}",
                Finding::Check {
                    name: path,
                    fix: None
                }
                .line()
            );
            ExitCode::SUCCESS
        }
        Err(p) if json || p.code != ErrorCode::InvalidConfig => fail(p.code, &p.message),
        Err(p) => {
            println!(
                "{}",
                Finding::Check {
                    name: path,
                    fix: Some(p.message),
                }
                .line()
            );
            ExitCode::FAILURE
        }
    }
}

/// The config file the daemon reads.
#[cfg(windows)]
fn default_config_file() -> Result<std::path::PathBuf, (ErrorCode, String)> {
    daifuku_win::paths::config_file()
        .ok_or_else(|| (ErrorCode::Config, "no ProgramData folder".to_owned()))
}

#[cfg(not(windows))]
fn default_config_file() -> Result<std::path::PathBuf, (ErrorCode, String)> {
    Err((
        ErrorCode::Unsupported,
        "daifuku runs on Windows only; name the file to check".to_owned(),
    ))
}

#[cfg(windows)]
fn control(request: &Request, json: bool) -> ExitCode {
    use daifuku_core::protocol::to_line;
    use daifuku_win::pipe::{Pipe, send};

    let Ok(line) = to_line(request) else {
        return if json {
            fail_json(ErrorCode::Internal, "could not write the request")
        } else {
            ExitCode::FAILURE
        };
    };
    let mut result = send(Pipe::Control, &line, std::time::Duration::from_secs(2));
    // No logon task on the default install: the first command of a session
    // starts the daemon, then asks again. Not one that only asks whether it
    // runs or tells it to stop.
    let starts = !matches!(request, Request::Status | Request::Stop);
    if starts
        && matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        && start_daemon()
    {
        result = send(Pipe::Control, &line, std::time::Duration::from_secs(2));
    }
    match result {
        Ok(Some(reply)) => answer(&reply, request, json),
        Ok(None) if json => fail_json(ErrorCode::Ipc, "the daemon did not answer"),
        Ok(None) => ExitCode::FAILURE,
        Err(e) => {
            let elevated = daifuku_win::process::current_is_elevated();
            let message = unanswered(&e, elevated, &command_line(request, json));
            control_failed(json, control_code(&e, elevated), &message)
        }
    }
}

/// A failure of a command for the daemon: as JSON with --json, else on
/// stderr, as it always has been.
#[cfg(windows)]
fn control_failed(json: bool, code: ErrorCode, message: &str) -> ExitCode {
    if json {
        fail_json(code, message)
    } else {
        eprintln!("daifuku: {message}");
        ExitCode::FAILURE
    }
}

/// Prints the daemon's `reply` to `request`.
#[cfg(windows)]
fn answer(reply: &str, request: &Request, json: bool) -> ExitCode {
    use daifuku_core::protocol::{Response, to_line};

    let fail = |code: ErrorCode, message: &str| control_failed(json, code, message);
    let reply = read_reply(reply);
    // The report prints as ever; a script still learns that part of it was not done.
    let done = if reply.as_ref().is_ok_and(|r| left_undone(r, request)) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    match reply {
        Ok(Response::Ok { .. }) if json => {
            output::print_json(&output::Done { ok: true });
            ExitCode::SUCCESS
        }
        Ok(Response::Ok { message }) => {
            if let Some(m) = message {
                println!("{m}");
            }
            ExitCode::SUCCESS
        }
        Ok(Response::Status(status)) if json => {
            // Written again from what was read, so every documented field is
            // there even when an older daemon left one out. A script reads
            // this through a pipe, which PowerShell decodes in the console's
            // code page, not UTF-8; escaped, a title arrives intact.
            print!(
                "{}",
                output::ascii_json(&to_line(&Response::Status(status)).unwrap_or_default())
            );
            ExitCode::SUCCESS
        }
        Ok(Response::Status(status)) => {
            print_status(&status);
            ExitCode::SUCCESS
        }
        Ok(spawned @ Response::Spawned { .. }) if json => {
            print!(
                "{}",
                output::ascii_json(&to_line(&spawned).unwrap_or_default())
            );
            ExitCode::SUCCESS
        }
        Ok(Response::Spawned {
            window,
            label,
            fleet,
            cell,
            ..
        }) => {
            println!(
                "{}",
                spawned_line(window, label.as_deref(), fleet.as_deref(), cell)
            );
            ExitCode::SUCCESS
        }
        Ok(restored @ Response::Restored { .. }) if json => {
            print!(
                "{}",
                output::ascii_json(&to_line(&restored).unwrap_or_default())
            );
            done
        }
        Ok(Response::Restored { peers }) => {
            print_restored(&peers, request);
            done
        }
        Ok(stopped @ Response::Stopped { .. }) if json => {
            print!(
                "{}",
                output::ascii_json(&to_line(&stopped).unwrap_or_default())
            );
            done
        }
        Ok(Response::Stopped {
            dry_run,
            terminals,
            leftovers,
        }) => {
            for line in stopped_lines(dry_run, &terminals, &leftovers) {
                println!("{line}");
            }
            done
        }
        Ok(tasks @ Response::Tasks { .. }) if json => {
            print!(
                "{}",
                output::ascii_json(&to_line(&tasks).unwrap_or_default())
            );
            ExitCode::SUCCESS
        }
        Ok(Response::Tasks { fleets }) => {
            print!("{}", tasks_text(&fleets));
            ExitCode::SUCCESS
        }
        Ok(events @ Response::Events { .. }) if json => {
            print!(
                "{}",
                output::ascii_json(&to_line(&events).unwrap_or_default())
            );
            ExitCode::SUCCESS
        }
        Ok(Response::Events { events, .. }) => {
            print!("{}", events_text(&events));
            ExitCode::SUCCESS
        }
        Ok(Response::Error { message }) => fail(reply_error_code(&message), &message),
        Err(message) => fail(ErrorCode::Ipc, &message),
    }
}

/// The error code for the daemon's error `message`: one it did not take up in
/// time was busy, which a script asks again, as `status` says.
#[cfg_attr(not(windows), allow(dead_code))]
fn reply_error_code(message: &str) -> ErrorCode {
    if message == daifuku_core::protocol::WAS_BUSY {
        ErrorCode::Ipc
    } else {
        ErrorCode::Daemon
    }
}

/// Whether `reply` to `request` left work undone: a terminal `stop-agents`
/// did not close, or a peer `restore` did not open but for one that runs
/// already.
#[cfg_attr(not(windows), allow(dead_code))]
fn left_undone(reply: &daifuku_core::protocol::Response, request: &Request) -> bool {
    use daifuku_core::protocol::Response;
    match (reply, request) {
        (Response::Stopped { terminals, .. }, Request::StopAgents { dry_run: false }) => {
            terminals.iter().any(|t| !t.closed)
        }
        (
            Response::Restored { peers },
            Request::Restore {
                dry_run: false,
                forget: false,
            },
        ) => peers.iter().any(|p| {
            p.error
                .as_deref()
                .is_some_and(|e| !e.ends_with(daifuku_core::protocol::RUNS_ALREADY))
        }),
        _ => false,
    }
}

/// Reads the daemon's reply. One this daifuku cannot read most often comes
/// from a newer daemon, and is said so rather than in the parser's words.
fn read_reply(reply: &str) -> Result<daifuku_core::protocol::Response, String> {
    daifuku_core::protocol::from_line(reply).map_err(|_| {
        format!(
            "this daifuku is {} and cannot read the daemon's answer: run `daifuku install` from the newer daifuku, which also restarts the daemon",
            env!("CARGO_PKG_VERSION")
        )
    })
}

/// `daifuku status`. A daemon with the user's own rights answers any of the
/// user's terminals; an elevated one only an administrator terminal. So from
/// a terminal that is not elevated, when the daemon refuses it or does not
/// run, this reports what it can tell without the pipe and exits 0. One that
/// is busy with another command is asked again for a few seconds.
#[cfg(windows)]
fn status_cmd(json: bool) -> ExitCode {
    use daifuku_core::protocol::{Response, WAS_BUSY, to_line};
    use daifuku_win::pipe::{Pipe, send};

    /// How often a busy daemon is asked, two seconds each.
    const TRIES: u32 = 3;
    let request = Request::Status;
    if daifuku_win::process::current_is_elevated() {
        return control(&request, json);
    }
    let Ok(line) = to_line(&request) else {
        return control_failed(json, ErrorCode::Internal, "could not write the request");
    };
    let mut asked = 1;
    loop {
        let e = match send(Pipe::Control, &line, std::time::Duration::from_secs(2)) {
            // Taken up too late: busy as well, only said by the daemon.
            Ok(Some(reply))
                if matches!(
                    read_reply(&reply),
                    Ok(Response::Error { message }) if message == WAS_BUSY
                ) =>
            {
                return control_failed(json, ErrorCode::Ipc, WAS_BUSY);
            }
            Ok(Some(reply)) => return answer(&reply, &request, json),
            Ok(None) => {
                return control_failed(json, ErrorCode::Ipc, "the daemon did not answer");
            }
            Err(e) => e,
        };
        let command = command_line(&request, json);
        match local::unreached(e.kind(), refused_by_windows(&e, false), asked < TRIES) {
            local::Unreached::Again => asked += 1,
            local::Unreached::Local { refused } => {
                let status = local::gather(&install::Here, &command, refused);
                let (text, code) = local::report(&status, json);
                println!("{text}");
                return ExitCode::from(code);
            }
            local::Unreached::Failed => {
                let message = control_error(&e, false, &command);
                return control_failed(json, control_code(&e, false), &message);
            }
        }
    }
}

#[cfg(not(windows))]
fn status_cmd(json: bool) -> ExitCode {
    control(&Request::Status, json)
}

/// What to say when the daemon could not be asked. An elevated daemon's
/// control pipe admits only elevated processes, as a request can open
/// administrator terminals; a daemon with the user's own rights admits the
/// user's terminals. So when Windows itself refused the open from a terminal
/// that is not elevated, the daemon runs elevated, and the message ends with
/// `command`, the command to run again in an administrator terminal.
#[cfg_attr(not(windows), allow(dead_code))]
fn control_error(e: &std::io::Error, elevated: bool, command: &str) -> String {
    if refused_by_windows(e, elevated) {
        format!(
            "the daemon runs elevated and answers only an administrator terminal: open Terminal as administrator (Win+X, then Terminal (Admin), or Windows PowerShell (Admin) on Windows 10) and run: {command}"
        )
    } else {
        pipe_failure(e)
    }
}

/// [`control_error`], or that Daifuku is not installed when that is why no
/// daemon is there.
#[cfg(windows)]
fn unanswered(e: &std::io::Error, elevated: bool, command: &str) -> String {
    local::absent(e.kind(), install::is_installed)
        .map_or_else(|| control_error(e, elevated, command), str::to_owned)
}

/// What a failed exchange with the daemon says: the pipe client's own words,
/// or one plain sentence for a Windows error it did not put in words.
#[cfg_attr(not(windows), allow(dead_code))]
fn pipe_failure(e: &std::io::Error) -> String {
    if e.raw_os_error().is_some() {
        "Daifuku could not be reached; try again, and run `daifuku doctor` if it fails again"
            .to_owned()
    } else {
        e.to_string()
    }
}

/// Whether Windows refused a terminal that is not elevated the control pipe,
/// as it does an elevated daemon's. The client's own refusal of a server it
/// does not trust is no Windows error code, and is said as it is.
#[cfg_attr(not(windows), allow(dead_code))]
fn refused_by_windows(e: &std::io::Error, elevated: bool) -> bool {
    !elevated && e.kind() == std::io::ErrorKind::PermissionDenied && e.raw_os_error().is_some()
}

/// The command line that sends `request`, as a person would type it, with
/// `--json` when it was given.
#[cfg_attr(not(windows), allow(dead_code))]
fn command_line(request: &Request, json: bool) -> String {
    let with_fleet = |command: &str, fleet: &Option<String>| match fleet {
        Some(name) => format!("{command} {}", shell_word(name)),
        None => command.to_owned(),
    };
    let command = match request {
        Request::Open { fleet } => with_fleet("open", fleet),
        Request::Close { fleet } => with_fleet("close", fleet),
        Request::CloseAll => "close --all".to_owned(),
        Request::StopAgents { dry_run: true } => "stop-agents --dry-run".to_owned(),
        Request::StopAgents { dry_run: false } => "stop-agents".to_owned(),
        Request::CloseTerminal { terminal } => {
            format!("close --terminal {}", shell_word(terminal))
        }
        Request::Snap => "snap".to_owned(),
        Request::Next => "next".to_owned(),
        Request::Demo => "demo".to_owned(),
        Request::Spawn(spawn) => spawn_line(spawn),
        Request::Label { window, label } => match label {
            Some(l) => format!("label {window} {}", shell_word(l)),
            None => format!("label {window}"),
        },
        Request::Restore { dry_run, forget } => match (dry_run, forget) {
            (true, true) => "restore --forget --dry-run".to_owned(),
            (true, false) => "restore --dry-run".to_owned(),
            (false, true) => "restore --forget".to_owned(),
            (false, false) => "restore".to_owned(),
        },
        Request::Status => "status".to_owned(),
        Request::Tasks => "task".to_owned(),
        Request::TaskRelease { id } => format!("task release {}", shell_word(id)),
        Request::Events { after: 0 } => "events".to_owned(),
        Request::Events { after } => format!("events --after {after}"),
        Request::Reload => "reload".to_owned(),
        Request::Stop => "stop".to_owned(),
    };
    if json {
        format!("daifuku {command} --json")
    } else {
        format!("daifuku {command}")
    }
}

/// The `wait` that was asked, as a person would type it.
#[cfg_attr(not(windows), allow(dead_code))]
fn wait_line(target: &str, until: wait::Until, timeout: u64, json: bool) -> String {
    use clap::ValueEnum;
    let until = until
        .to_possible_value()
        .map(|v| v.get_name().to_owned())
        .unwrap_or_default();
    let line = format!(
        "daifuku wait {} --until {until} --timeout {timeout}",
        shell_word(target)
    );
    if json { format!("{line} --json") } else { line }
}

/// The `events --follow` that was asked, as a person would type it.
#[cfg_attr(not(windows), allow(dead_code))]
fn events_line(after: Option<u64>, json: bool) -> String {
    let mut line = "daifuku events --follow".to_owned();
    if let Some(after) = after {
        line.push_str(&format!(" --after {after}"));
    }
    if json {
        line.push_str(" --json");
    }
    line
}

/// The arguments of `spawn` that ask for `spawn`, with its folder written
/// out, as another terminal starts in another one.
#[cfg_attr(not(windows), allow(dead_code))]
fn spawn_line(spawn: &daifuku_core::peer::Spawn) -> String {
    let mut line = format!(
        "spawn --dir {}",
        shell_word(&spawn.directory.to_string_lossy())
    );
    let words = [
        ("--label", spawn.label.clone()),
        ("--resume", spawn.resume.clone()),
        ("--fleet", spawn.fleet.clone()),
        ("--monitor", spawn.monitor.as_ref().map(ToString::to_string)),
        (
            "--area",
            spawn
                .area
                .and_then(daifuku_core::config::Area::name)
                .map(str::to_owned),
        ),
        ("--priority", spawn.priority.map(|p| p.name().to_owned())),
        ("--cell", spawn.cell.map(|c| c.to_string())),
    ];
    for (flag, value) in words {
        if let Some(value) = value {
            line.push_str(&format!(" {flag} {}", shell_word(&value)));
        }
    }
    line
}

/// `word` as one argument: as it is when it is plain, in double quotes when
/// both PowerShell and the command prompt keep it there, in PowerShell single
/// quotes otherwise. A `"` reaches the program intact only from PowerShell 7.3
/// on, and `%name%` of a set variable still expands in the command prompt.
#[cfg_attr(not(windows), allow(dead_code))]
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '\\'));
    if plain {
        return word.to_owned();
    }
    // PowerShell expands `$` and the backtick in double quotes and ends them at any double quote mark.
    let double = |c: char| matches!(c, '$' | '`' | '"' | '\u{201c}' | '\u{201d}' | '\u{201e}');
    if !word.chars().any(double) {
        return format!("\"{word}\"");
    }
    let mut quoted = String::from('\'');
    for c in word.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// The request `daifuku spawn` sends, from its arguments: the folder made
/// absolute, as the daemon runs in another one, and the monitor and area
/// checked as the config checks them.
fn spawn_request(
    dir: Option<std::path::PathBuf>,
    label: Option<String>,
    resume: Option<String>,
    fleet: Option<String>,
    monitor: Option<&str>,
    area: Option<&str>,
) -> Result<daifuku_core::peer::Spawn, String> {
    use daifuku_core::config::{Area, MonitorPick, io_reason};
    let dir = match dir {
        Some(d) => d,
        None => {
            std::env::current_dir().map_err(|e| format!("no current folder: {}", io_reason(&e)))?
        }
    };
    let directory =
        std::path::absolute(&dir).map_err(|e| format!("{}: {}", dir.display(), io_reason(&e)))?;
    let monitor = match monitor {
        Some(text) => match text.parse::<MonitorPick>() {
            Ok(MonitorPick::Device(d)) if !d.starts_with(r"\\.\") => {
                return Err(format!(
                    r"monitor `{d}` is not portrait, landscape, primary, secondary, cursor or a device name such as \\.\DISPLAY2"
                ));
            }
            Ok(pick) => Some(pick),
            Err(never) => match never {},
        },
        None => None,
    };
    let area = area
        .map(str::parse::<Area>)
        .transpose()
        .map_err(|e| e.to_string())?;
    let spawn = daifuku_core::peer::Spawn {
        took: None,
        directory,
        label,
        resume,
        fleet,
        monitor,
        area,
        priority: None,
        cell: None,
        from: None,
        adopted: false,
    };
    match spawn.problem() {
        Some(problem) => Err(problem),
        None => Ok(spawn),
    }
}

/// What `daifuku spawn` says about the terminal it opened: its label, and
/// the fleet and cell it took when it asked for one.
fn spawned_line(
    window: u64,
    label: Option<&str>,
    fleet: Option<&str>,
    cell: Option<u32>,
) -> String {
    let what = label.unwrap_or("a terminal");
    match (fleet, cell) {
        (Some(f), Some(n)) => format!("opened {what} in cell {n} of {f} ({window:#010x})"),
        _ => format!("opened {what} ({window:#010x})"),
    }
}

/// The error code for a daemon that could not be asked, matching
/// [`control_error`].
#[cfg_attr(not(windows), allow(dead_code))]
fn control_code(e: &std::io::Error, elevated: bool) -> ErrorCode {
    if e.kind() == std::io::ErrorKind::NotFound {
        ErrorCode::DaemonNotRunning
    } else if refused_by_windows(e, elevated) {
        ErrorCode::NotElevated
    } else {
        ErrorCode::Ipc
    }
}

/// The terminal window this process runs in, asked of a `daifuku
/// console-window` of its own: finding out detaches the asking process from
/// its console, and this one still has an answer to print there.
#[cfg(windows)]
fn own_terminal() -> Option<u64> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut helper = std::process::Command::new(std::env::current_exe().ok()?)
        .args(["console-window", &std::process::id().to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let start = std::time::Instant::now();
    while helper.try_wait().ok()?.is_none() {
        if start.elapsed() > std::time::Duration::from_secs(2) {
            let _ = helper.kill();
            let _ = helper.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut helper.stdout.take()?, &mut out).ok()?;
    out.trim().parse().ok()
}

#[cfg(not(windows))]
fn own_terminal() -> Option<u64> {
    None
}

/// `daifuku console-window`: prints the window `pid`'s terminal is, or
/// nothing and exits 1.
#[cfg(windows)]
fn console_window(pid: u32) -> ExitCode {
    match daifuku_win::console::terminal_window(pid) {
        Some(w) => {
            println!("{w}");
            ExitCode::SUCCESS
        }
        None => ExitCode::FAILURE,
    }
}

#[cfg(not(windows))]
fn console_window(_: u32) -> ExitCode {
    ExitCode::FAILURE
}

/// A priority as `group` and `heavy` take it.
fn parse_priority(text: &str) -> Result<daifuku_core::config::Priority, String> {
    text.parse()
}

/// `daifuku group` and `daifuku heavy`: puts this process in a new job at
/// `priority`, waits its turn first with `queue`, runs `command` there and
/// exits with its exit code. Exiting closes the job, which ends whatever the
/// command left running.
#[cfg(windows)]
fn group_cmd(
    priority: daifuku_core::config::Priority,
    queue: bool,
    command: &[std::ffi::OsString],
) -> ExitCode {
    use daifuku_core::config::io_reason;
    use daifuku_win::job;

    let Some((program, args)) = command.split_first() else {
        eprintln!("daifuku: no program to run");
        return ExitCode::from(2);
    };
    let group = job::Job::new(priority).and_then(|j| j.add_this_process().map(|()| j));
    let Ok(_group) =
        group.inspect_err(|e| eprintln!("daifuku: could not make the group: {}", io_reason(e)))
    else {
        return ExitCode::FAILURE;
    };
    // Inside a heavy job already, which holds the turn for its whole tree.
    let nested = std::env::var_os(job::IN_HEAVY).is_some();
    let _turn = if queue && !nested {
        match job::wait_turn(|| eprintln!("daifuku: waiting for the heavy job before this one")) {
            Ok(turn) => Some(turn),
            Err(e) => {
                eprintln!(
                    "daifuku: could not take a turn at the heavy jobs: {}",
                    io_reason(&e)
                );
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    // Only now: Ctrl+C while waiting for the turn ends the wait.
    job::outlive_ctrl_c();
    let start = |program: &std::ffi::OsStr| {
        let mut command = std::process::Command::new(program);
        command.args(args);
        if queue {
            command.env(job::IN_HEAVY, "1");
        }
        command.spawn()
    };
    let mut started = program.clone();
    let mut spawned = start(program);
    // Windows adds only `.exe` to a bare name; a terminal also runs a script such as `npm.cmd`.
    if matches!(&spawned, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        && let Some(script) = script_on_path(
            program,
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("PATHEXT").as_deref(),
        )
    {
        spawned = start(script.as_os_str());
        started = script.into_os_string();
    }
    let code = match spawned {
        Ok(mut child) => {
            job::running(child.id());
            child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
        }
        Err(e) => {
            eprintln!(
                "daifuku: could not start {}: {}",
                started.to_string_lossy(),
                io_reason(&e)
            );
            std::process::exit(1);
        }
    };
    // Once in the group, every way out is an exit, never a return: the
    // group closing as it is dropped would end this process before it set
    // its exit code, as 0.
    std::process::exit(code)
}

#[cfg(not(windows))]
fn group_cmd(_: daifuku_core::config::Priority, _: bool, _: &[std::ffi::OsString]) -> ExitCode {
    eprintln!("daifuku runs on Windows only");
    ExitCode::FAILURE
}

/// The script a bare `program` names on `path`, found as a terminal finds
/// it, with each of `pathext` in turn in each folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn script_on_path(
    program: &std::ffi::OsStr,
    path: Option<&std::ffi::OsStr>,
    pathext: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let mut parts = std::path::Path::new(program).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return None;
    }
    let pathext = pathext.map_or_else(
        || ".COM;.EXE;.BAT;.CMD".to_owned(),
        |p| p.to_string_lossy().into_owned(),
    );
    let extensions: Vec<&str> = pathext
        .split(';')
        .map(str::trim)
        .filter(|e| e.starts_with('.'))
        .collect();
    std::env::split_paths(path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            extensions.iter().find_map(|ext| {
                let mut name = program.to_owned();
                name.push(ext);
                let found = dir.join(name);
                found.is_file().then_some(found)
            })
        })
}

/// A window handle as `daifuku label` takes it.
fn parse_window(text: &str) -> Result<u64, String> {
    wait::window_number(text).ok_or_else(|| format!("`{text}` is not a window handle"))
}

/// A number in digits only, `5` or `05`, as `wait --timeout`, `events
/// --after` and `console-window` take it.
fn parse_digits<T: std::str::FromStr<Err = std::num::ParseIntError>>(
    text: &str,
) -> Result<T, std::num::ParseIntError> {
    // parse alone also takes a leading +, and refuses a sign on its own as an invalid digit.
    if text.starts_with('+') {
        return "+".parse();
    }
    text.parse()
}

/// Sends `request` to the daemon and reads its answer, or says why it could
/// not, as [`control`] does. `asked` is the command to run again from an
/// administrator terminal, and `within` how long the answer may take.
#[cfg(windows)]
fn ask(
    request: &Request,
    asked: &str,
    within: Option<std::time::Duration>,
) -> Result<daifuku_core::protocol::Response, wait::Unanswered> {
    use daifuku_core::protocol::to_line;
    use daifuku_win::pipe::{self, Pipe};

    let failed = |code, message| wait::Unanswered {
        code,
        message,
        busy: false,
    };
    let line = to_line(request).map_err(|_| {
        failed(
            ErrorCode::Internal,
            "could not write the request".to_owned(),
        )
    })?;
    let connect = std::time::Duration::from_secs(2);
    let sent = match within {
        Some(left) => pipe::request(&line, connect.min(left), left).map(Some),
        None => pipe::send(Pipe::Control, &line, connect),
    };
    let reply = match sent {
        Ok(Some(reply)) => reply,
        Ok(None) => {
            return Err(failed(
                ErrorCode::Ipc,
                "the daemon did not answer".to_owned(),
            ));
        }
        Err(e) => {
            let elevated = daifuku_win::process::current_is_elevated();
            return Err(wait::Unanswered {
                code: control_code(&e, elevated),
                message: unanswered(&e, elevated, asked),
                busy: e.kind() == std::io::ErrorKind::TimedOut,
            });
        }
    };
    read_reply(&reply).map_err(|message| failed(ErrorCode::Ipc, message))
}

/// `daifuku wait`: asks for the status once a second until `target` reaches
/// `until`, its terminal closes, or `timeout` seconds pass.
#[cfg(windows)]
fn wait_cmd(target: &str, until: wait::Until, timeout: u64, json: bool) -> ExitCode {
    use daifuku_core::protocol::{Response, WAS_BUSY};
    use wait::{Step, Unanswered};

    let asked = wait_line(target, until, timeout, json);
    let start = std::time::Instant::now();
    let status = |within| match ask(&Request::Status, &asked, Some(within))? {
        Response::Status(s) => Ok(s),
        Response::Error { message } => Err(Unanswered {
            busy: message == WAS_BUSY,
            code: ErrorCode::Daemon,
            message,
        }),
        _ => Err(Unanswered {
            code: ErrorCode::Ipc,
            message: "the daemon did not answer with its status".to_owned(),
            busy: false,
        }),
    };
    let end = wait::follow(
        target,
        until,
        std::time::Duration::from_secs(timeout),
        status,
        daifuku_win::window::exists,
        daifuku_win::setup::install_running,
        // Twice a second, so a short turn is seen working.
        || std::thread::sleep(std::time::Duration::from_millis(500)),
        || start.elapsed(),
    );
    let (window, state, label, session_id) = match end {
        Ok(Step::Reached(window, state, label, session_id)) => {
            (window, state.name(), label, session_id)
        }
        Ok(Step::Closed(window)) => (window, "closed", None, None),
        Ok(Step::Exited(window)) => (window, "exited", None, None),
        // `follow` goes on from the one and fails on the other.
        Ok(Step::Waiting | Step::Unknown) => return ExitCode::FAILURE,
        Err(e) => return control_failed(json, e.code, &e.message),
    };
    let waited = wait::Waited {
        result: "waited",
        window,
        state,
        label,
        session_id,
        seconds: start.elapsed().as_secs(),
    };
    if json {
        println!("{}", output::ascii_json(&output::to_json(&waited)));
    } else {
        let name = waited
            .label
            .clone()
            .unwrap_or_else(|| format!("{window:#010x}"));
        println!("{name} is {state}");
    }
    ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn wait_cmd(_: &str, _: wait::Until, _: u64, json: bool) -> ExitCode {
    control(&Request::Status, json)
}

/// `daifuku events`: the events logged after `after`, or with `follow`
/// each new one as it comes, looking as often as the daemon does. Without
/// `after`, following starts from now. A daemon that started anew numbers
/// its events from 1 again, so then all of its are new.
#[cfg(windows)]
fn events_cmd(after: Option<u64>, follow: bool, json: bool) -> ExitCode {
    use daifuku_core::protocol::Response;

    if !follow {
        return control(
            &Request::Events {
                after: after.unwrap_or(0),
            },
            json,
        );
    }
    let asked = events_line(after, json);
    let start = std::time::Instant::now();
    let failed = |code, message| wait::Unanswered {
        code,
        message,
        busy: false,
    };
    let end = follow_events(
        after,
        |after| match ask(&Request::Events { after }, &asked, None)? {
            Response::Events {
                events,
                last,
                started_at,
            } => Ok((events, last, started_at)),
            Response::Error { message } => Err(failed(reply_error_code(&message), message)),
            _ => Err(failed(
                ErrorCode::Ipc,
                "the daemon did not answer with its events".to_owned(),
            )),
        },
        |e| {
            if json {
                println!("{}", output::ascii_json(&output::to_json(e)));
            } else {
                println!("{}", e.event.line());
            }
        },
        daifuku_win::setup::install_running,
        || std::thread::sleep(std::time::Duration::from_secs(2)),
        || start.elapsed(),
    );
    if json {
        fail_json(end.code, &end.message)
    } else {
        eprintln!("daifuku: {}", end.message);
        ExitCode::FAILURE
    }
}

/// Follows the events from `after`, from now without it: asks with `ask` for
/// the ones after the place reached, hands each new one to `print`, and
/// pauses with `pause` between two asks. A daemon that does not answer while
/// an install runs, as `installing` says, is asked again. Returns the failure
/// that ended it.
#[cfg_attr(not(windows), allow(dead_code))]
fn follow_events(
    mut after: Option<u64>,
    mut ask: impl FnMut(u64) -> Result<(Vec<LoggedEvent>, u64, u64), wait::Unanswered>,
    mut print: impl FnMut(&LoggedEvent),
    installing: impl Fn() -> bool,
    mut pause: impl FnMut(),
    waited: impl Fn() -> std::time::Duration,
) -> wait::Unanswered {
    let mut daemon = None;
    let mut install = None;
    loop {
        match ask(after.unwrap_or(0)) {
            Ok((events, last, started_at)) => {
                // A latest number below the place asked from is a new daemon's.
                let restarted = daemon.replace(started_at).is_some_and(|d| d != started_at);
                if restarted || after.is_some_and(|a| last < a) {
                    after = Some(0);
                    continue;
                }
                if after.is_some() {
                    for e in &events {
                        print(e);
                    }
                }
                after = Some(last);
            }
            Err(_) if wait::outlasts_install(installing(), &mut install, waited()) => {}
            Err(e) => return e,
        }
        pause();
    }
}

#[cfg(not(windows))]
fn events_cmd(after: Option<u64>, _: bool, json: bool) -> ExitCode {
    control(
        &Request::Events {
            after: after.unwrap_or(0),
        },
        json,
    )
}

#[cfg(not(windows))]
fn control(_: &Request, json: bool) -> ExitCode {
    if json {
        return fail_json(ErrorCode::Unsupported, "daifuku runs on Windows only");
    }
    eprintln!("daifuku runs on Windows only");
    ExitCode::FAILURE
}

#[cfg_attr(not(windows), allow(dead_code))]
fn print_status(s: &daifuku_core::protocol::Status) {
    println!(
        "daifuku {}{}",
        s.version,
        if s.elevated {
            ", elevated"
        } else {
            ", not elevated"
        }
    );
    println!("config  {}", s.config);
    if !s.hotkeys.is_empty() {
        println!("\nhotkeys");
        for h in &s.hotkeys {
            println!("  {h}");
        }
    }
    println!("\nfleets");
    if s.fleets.is_empty() {
        println!("  none open");
    }
    for f in &s.fleets {
        println!(
            "  {} on {}: {}",
            f.name,
            f.monitor,
            terminals(f.windows.len())
        );
    }
    println!("\nagents");
    if s.agents.is_empty() {
        println!("  none reporting");
    }
    // Most urgent first and the title before the handle, so a screen reader
    // reaches the agent that needs you in the first words it reads.
    for a in by_urgency(&s.agents) {
        println!("  {}", heading(a));
        for line in details(a) {
            println!("           {line}");
        }
    }
    if !s.peers.is_empty() {
        println!("\npeers");
    }
    for p in &s.peers {
        println!(
            "  {}  {}  ({:#010x})",
            p.label.as_deref().unwrap_or("-"),
            p.directory,
            p.window
        );
    }
    if !s.terminals.is_empty() {
        println!("\nterminals");
    }
    for line in terminal_lines(&s.terminals) {
        println!("  {line}");
    }
    if !s.usage.is_empty() {
        println!("\nusage");
    }
    for u in &s.usage {
        println!("  {}", usage_line(u));
    }
}

/// The terminals Daifuku opened for `daifuku status`: how many are open and
/// how many run an agent, then each one without the agent it should have,
/// and why.
#[cfg_attr(not(windows), allow(dead_code))]
fn terminal_lines(all: &[daifuku_core::protocol::TerminalStatus]) -> Vec<String> {
    if all.is_empty() {
        return Vec::new();
    }
    let with = all.iter().filter(|t| t.agent).count();
    let mut lines = vec![format!(
        "{} open, {with} with an agent",
        terminals(all.len())
    )];
    for t in all {
        if let Some(problem) = &t.problem {
            lines.push(format!(
                "{}  ({:#010x}): {problem}",
                t.label.as_deref().unwrap_or("-"),
                t.window
            ));
        }
    }
    lines
}

/// One account's limits for `daifuku status`: `work  5h 80%, 3 over pace,
/// 1h 2m left; week 35%, 12 under pace, 3d 4h left; 2m 5s ago; past its warn
/// at 77%`.
#[cfg_attr(not(windows), allow(dead_code))]
fn usage_line(u: &daifuku_core::protocol::AccountUsage) -> String {
    use daifuku_core::usage::span;

    let window =
        |name: &str, w: &daifuku_core::protocol::WindowUsage| match (w.resets_in_seconds, w.pace) {
            (Some(left), Some(pace)) => {
                let pace = match pace {
                    0 => "on pace".to_owned(),
                    p if p > 0 => format!("{p} over pace"),
                    p => format!("{} under pace", p.unsigned_abs()),
                };
                format!("{name} {}%, {pace}, {} left", w.used, span(left))
            }
            _ => format!("{name} reset since"),
        };
    let mut parts: Vec<String> = [("5h", u.five_hour), ("week", u.seven_day)]
        .into_iter()
        .filter_map(|(name, w)| Some(window(name, &w?)))
        .collect();
    parts.extend(
        u.unreported
            .iter()
            .map(|name| format!("{name} not reported yet")),
    );
    if let Some(age) = u.age_seconds {
        parts.push(format!("{} ago", since(age)));
    }
    if let Some(warn) = u.warn {
        parts.push(if u.warning {
            format!("past its warn at {warn}%")
        } else {
            format!("warns at {warn}%")
        });
    }
    format!(
        "{}  {}",
        u.account.as_deref().unwrap_or(&u.folder),
        parts.join("; ")
    )
}

/// What `daifuku restore` did, one line a peer.
/// `daifuku task`, for a person: each fleet's backlog, then its tasks, the
/// one going out next marked.
#[cfg_attr(not(windows), allow(dead_code))]
fn tasks_text(fleets: &[daifuku_core::protocol::FleetQueue]) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    if fleets.is_empty() {
        out.push_str("no fleet has a backlog; give one `backlog` in the config\n");
    }
    for f in fleets {
        let _ = writeln!(out, "{}: {}", f.fleet, f.backlog);
        if let Some(e) = &f.error {
            let _ = writeln!(out, "  could not read it: {e}");
            continue;
        }
        if let Some(why) = &f.stopped {
            let _ = writeln!(out, "  no task goes out now: {why}");
        }
        for id in &f.repeated {
            let _ = writeln!(
                out,
                "  more than one task has the id {id}: only the first goes out; give each task its own id"
            );
        }
        if f.tasks.is_empty() {
            out.push_str("  no open tasks\n");
        }
        for t in &f.tasks {
            let mark = if f.next.as_deref() == Some(t.id.as_str()) {
                "next "
            } else {
                ""
            };
            let _ = write!(out, "  {mark}{} {} ({})", t.id, t.title, t.status);
            if let Some(h) = &t.handed_to {
                let who = h
                    .label
                    .clone()
                    .or_else(|| h.window.map(|w| format!("{w:#010x}")))
                    .unwrap_or_else(|| format!("session {}, terminal closed", h.session_id));
                let _ = write!(out, ", with {who}");
                if let Some(age) = h.age_seconds {
                    let _ = write!(out, " for {}", since(age));
                }
            }
            if t.taken {
                out.push_str(", taken by hand");
            }
            out.push('\n');
        }
    }
    out
}

/// `daifuku events` for a person: each event and how long ago it was.
#[cfg_attr(not(windows), allow(dead_code))]
fn events_text(events: &[daifuku_core::protocol::LoggedEvent]) -> String {
    if events.is_empty() {
        return "no events\n".to_owned();
    }
    events
        .iter()
        .map(|e| format!("{} ({} ago)\n", e.event.line(), since(e.age_seconds)))
        .collect()
}

fn print_restored(peers: &[daifuku_core::protocol::RestoredPeer], request: &Request) {
    let (dry_run, forget) = match request {
        Request::Restore { dry_run, forget } => (*dry_run, *forget),
        _ => (false, false),
    };
    if peers.is_empty() {
        println!("no peers to open again");
    }
    for p in peers {
        let name = p.label.as_deref().unwrap_or(&p.directory);
        let what = match (&p.window, &p.error) {
            (Some(w), _) => format!("opened {name} ({w:#010x})"),
            (None, Some(e)) => format!("did not open {name}: {e}"),
            (None, None) if dry_run && forget => format!("would forget {name}"),
            (None, None) if forget => format!("forgot {name}"),
            (None, None) => format!("would open {name}"),
        };
        println!("{what}, session {} in {}", p.session_id, p.directory);
    }
}

/// What `daifuku stop-agents` did, one line a terminal and one a process
/// an agent left running. Labels and folders come from hooks, so each goes
/// through `one_line`.
fn stopped_lines(
    dry_run: bool,
    terminals: &[daifuku_core::protocol::StoppedTerminal],
    leftovers: &[daifuku_core::protocol::Leftover],
) -> Vec<String> {
    let mut lines = Vec::new();
    if terminals.is_empty() {
        lines.push("no agent terminal is open".to_owned());
    }
    for t in terminals {
        let name = t
            .label
            .as_deref()
            .map_or_else(|| format!("{:#010x}", t.window), one_line);
        let what = match (dry_run, t.closed) {
            (true, _) => format!("would close {name}"),
            (false, true) => format!("closed {name}"),
            (false, false) => format!("{name} is still open"),
        };
        let keep = match (&t.session_id, &t.directory) {
            (Some(id), Some(dir)) if t.kept && dry_run => {
                format!(
                    ", would keep session {} in {} for restore",
                    one_line(id),
                    one_line(dir)
                )
            }
            (Some(id), Some(dir)) if t.kept => {
                format!(
                    ", kept session {} in {} for restore",
                    one_line(id),
                    one_line(dir)
                )
            }
            _ => String::new(),
        };
        lines.push(format!("{what}{keep}"));
    }
    for l in leftovers {
        let name = format!("{} ({})", one_line(&l.name), l.pid);
        lines.push(match (&l.reason, l.ended) {
            (Some(why), _) => format!("left {name} running: {}", one_line(why)),
            (None, true) => format!("ended {name}"),
            (None, false) if dry_run => format!("would end {name} if it outlives its terminal"),
            (None, false) => format!("{name} ended with its terminal"),
        });
    }
    lines
}

/// The agents most urgent first: waiting, failed, working, done, and within
/// each the one in that state longest first.
#[cfg_attr(not(windows), allow(dead_code))]
fn by_urgency(
    agents: &[daifuku_core::protocol::AgentWindow],
) -> Vec<&daifuku_core::protocol::AgentWindow> {
    let mut sorted: Vec<_> = agents.iter().collect();
    sorted.sort_by_key(|a| (std::cmp::Reverse(a.state), std::cmp::Reverse(a.for_seconds)));
    sorted
}

/// An agent's line in `daifuku status`: its state, for how long, the window
/// title and the handle. Any program can set the title, so it goes on one
/// line like the details below it.
#[cfg_attr(not(windows), allow(dead_code))]
fn heading(a: &daifuku_core::protocol::AgentWindow) -> String {
    format!(
        "{:<8} {:>8}  {}  ({:#010x})",
        a.state.name(),
        since(a.for_seconds),
        one_line(&a.title),
        a.window
    )
}

/// The lines under an agent in `daifuku status`: its label, its account and
/// whether that is past its warn, the folder it works in, and what it asks
/// while it waits. Each can come from a hook, so each goes through
/// `one_line` and stays on its line.
#[cfg_attr(not(windows), allow(dead_code))]
fn details(a: &daifuku_core::protocol::AgentWindow) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(label) = &a.label {
        lines.push(format!("label {}", one_line(label)));
    }
    // The warning colour has no width of its own, so the words carry it too.
    match (&a.account, a.warning) {
        (Some(account), true) => {
            lines.push(format!("account {}, past its warn", one_line(account)));
        }
        (Some(account), false) => lines.push(format!("account {}", one_line(account))),
        (None, true) => lines.push("its account is past its warn".to_owned()),
        (None, false) => {}
    }
    if let Some(cwd) = &a.cwd {
        lines.push(format!("in {}", one_line(cwd)));
    }
    if a.state == daifuku_core::state::AgentState::Waiting
        && let Some(m) = &a.last_message
    {
        lines.push(format!("asks: {}", one_line(m)));
    }
    lines
}

/// `text` on one line: line breaks, the line and paragraph separators, other
/// control characters and the bidi controls, which reorder how a line reads,
/// become spaces, and the ends are trimmed.
#[cfg_attr(not(windows), allow(dead_code))]
fn one_line(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| {
            let bidi = matches!(
                c,
                '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            );
            let separator = matches!(c, '\u{2028}' | '\u{2029}');
            if c.is_control() || bidi || separator {
                ' '
            } else {
                c
            }
        })
        .collect();
    text.trim().to_owned()
}

/// `1 terminal`, `3 terminals`: how many terminals a fleet has.
#[cfg_attr(not(windows), allow(dead_code))]
fn terminals(n: usize) -> String {
    if n == 1 {
        "1 terminal".to_owned()
    } else {
        format!("{n} terminals")
    }
}

/// `41s`, `3m 12s`, `2h 5m`: how long an agent has been in its state.
#[cfg_attr(not(windows), allow(dead_code))]
fn since(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// What `daifuku config` says once the file is open.
const AFTER_CONFIG: &str = "Every key is optional; what you leave out keeps its default. Daifuku applies the file within two seconds of each save. A file with a mistake is not used, and `daifuku config validate` says what is wrong. While Daifuku runs, the settings from before stay; started with such a file, it uses the defaults until the file is right. A change to `elevated` takes `daifuku install`, twice to turn it on.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_opening_the_config_it_says_what_a_mistake_does() {
        assert!(AFTER_CONFIG.contains("A file with a mistake is not used"));
        assert!(AFTER_CONFIG.contains("`daifuku config validate`"));
    }

    #[test]
    fn after_opening_the_config_it_says_what_elevated_takes() {
        assert!(AFTER_CONFIG.contains("A change to `elevated` takes `daifuku install`, twice"));
    }

    #[test]
    fn a_stop_hook_asks_for_a_task_while_the_config_does_not_read() {
        let mut config = daifuku_core::config::Config::default();
        assert!(!may_work_a_backlog(&Ok(config.clone())));
        config.fleets[0].backlog = Some(std::path::PathBuf::from(r"C:\work\BACKLOG.md"));
        assert!(may_work_a_backlog(&Ok(config)));
        // The daemon then keeps its last good config, whose backlog still hands out tasks.
        assert!(may_work_a_backlog(&Err(
            "line 9 column 20: a comma or a } is missing".into()
        )));
    }

    #[test]
    fn a_bare_program_name_finds_a_script_on_path_as_a_terminal_does() {
        use std::ffi::OsStr;
        let root = std::env::temp_dir().join(format!("daifuku-script-{}", std::process::id()));
        let (first, second, empty) = (root.join("first"), root.join("second"), root.join("empty"));
        for d in [&first, &second, &empty] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(second.join("npm.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(second.join("npm.bat"), "@echo off\r\n").unwrap();
        std::fs::write(first.join("tool.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(second.join("tool.bat"), "@echo off\r\n").unwrap();
        let path = std::env::join_paths([&empty, &first, &second]).unwrap();
        let ext = OsStr::new(".com;.exe;.bat;.cmd");
        let find = |name: &str| script_on_path(OsStr::new(name), Some(&path), Some(ext));
        // In one folder, PATHEXT's order; across folders, PATH's.
        assert_eq!(find("npm"), Some(second.join("npm.bat")));
        assert_eq!(find("tool"), Some(first.join("tool.cmd")));
        // Windows' own PATHEXT is in capitals, its file names in any case.
        let upper = script_on_path(
            OsStr::new("npm"),
            Some(&path),
            Some(OsStr::new(".CMD;.EXE")),
        );
        // Elsewhere only a file system that ignores case, as macOS's does, finds it.
        let in_second = |found: &Option<std::path::PathBuf>, name: &str| {
            found.as_ref().is_none_or(|f| {
                f.parent() == Some(second.as_path())
                    && f.file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
        };
        if cfg!(windows) {
            assert_eq!(upper, Some(second.join("npm.CMD")));
        }
        assert!(in_second(&upper, "npm.cmd"), "{upper:?}");
        assert_eq!(find("missing"), None);
        // A name with a folder in it is not looked up on PATH.
        assert_eq!(
            find(&format!("second{}npm", std::path::MAIN_SEPARATOR)),
            None
        );
        assert_eq!(script_on_path(OsStr::new("npm"), None, Some(ext)), None);
        // Without PATHEXT, the one Windows sets.
        let only = std::env::join_paths([&second]).unwrap();
        let found = script_on_path(OsStr::new("npm"), Some(&only), None);
        if cfg!(windows) {
            assert_eq!(found, Some(second.join("npm.BAT")));
        }
        assert!(in_second(&found, "npm.bat"), "{found:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_daemon_too_busy_to_take_the_command_is_an_ipc_error() {
        assert_eq!(
            reply_error_code(daifuku_core::protocol::WAS_BUSY),
            ErrorCode::Ipc
        );
        assert_eq!(
            reply_error_code("there is no fleet called x"),
            ErrorCode::Daemon
        );
    }

    #[test]
    fn status_shows_an_account_s_use_pace_and_warning() {
        use daifuku_core::protocol::{AccountUsage, WindowUsage};
        let mut u = AccountUsage {
            account: Some("work".into()),
            folder: r"C:\Users\me\.claude-work".into(),
            age_seconds: Some(125),
            five_hour: Some(WindowUsage {
                used: 80,
                resets_at: 0,
                resets_in_seconds: Some(3720),
                pace: Some(3),
            }),
            seven_day: Some(WindowUsage {
                used: 35,
                resets_at: 0,
                resets_in_seconds: Some(3 * 86_400 + 4 * 3600),
                pace: Some(-12),
            }),
            warn: Some(77),
            warning: true,
            unreported: Vec::new(),
        };
        assert_eq!(
            usage_line(&u),
            "work  5h 80%, 3 over pace, 1h 2m left; week 35%, 12 under pace, 3d 4h left; 2m 5s ago; past its warn at 77%"
        );
        u.account = None;
        u.warn = None;
        u.five_hour = u.five_hour.map(|w| WindowUsage {
            resets_in_seconds: None,
            pace: None,
            ..w
        });
        u.seven_day = None;
        assert_eq!(
            usage_line(&u),
            r"C:\Users\me\.claude-work  5h reset since; 2m 5s ago"
        );
        u.unreported = vec!["week".into()];
        assert_eq!(
            usage_line(&u),
            r"C:\Users\me\.claude-work  5h reset since; week not reported yet; 2m 5s ago"
        );
    }

    #[test]
    fn status_counts_the_terminals_and_says_which_lack_their_agent() {
        use daifuku_core::protocol::TerminalStatus;
        let t =
            |window: u64, label: Option<&str>, agent: bool, problem: Option<&str>| TerminalStatus {
                window,
                label: label.map(str::to_owned),
                agent,
                problem: problem.map(str::to_owned),
            };
        assert!(terminal_lines(&[]).is_empty());
        assert_eq!(
            terminal_lines(&[
                t(1, Some("crew 1"), true, None),
                t(
                    0x2a,
                    Some("site"),
                    false,
                    Some("no agent has reported from it")
                ),
                t(3, None, false, None),
            ]),
            [
                "3 terminals open, 1 with an agent",
                "site  (0x0000002a): no agent has reported from it",
            ]
        );
    }

    #[test]
    fn status_lists_the_agent_that_needs_you_first() {
        use daifuku_core::protocol::AgentWindow;
        use daifuku_core::state::AgentState;
        let agent = |window, state, for_seconds| AgentWindow {
            window,
            title: String::new(),
            state,
            for_seconds,
            label: None,
            fleet: None,
            session_id: None,
            cwd: None,
            last_tool: None,
            last_message: None,
            transcript_path: None,
            account: None,
            warning: false,
        };
        let agents = [
            agent(1, AgentState::Done, 90),
            agent(2, AgentState::Waiting, 5),
            agent(3, AgentState::Working, 10),
            agent(4, AgentState::Waiting, 40),
            agent(5, AgentState::Failed, 1),
        ];
        let order: Vec<u64> = by_urgency(&agents).iter().map(|a| a.window).collect();
        assert_eq!(order, [4, 2, 5, 3, 1]);
    }

    #[test]
    fn status_says_where_an_agent_works_and_what_it_asks() {
        use daifuku_core::protocol::AgentWindow;
        use daifuku_core::state::AgentState;
        let mut a = AgentWindow {
            window: 1,
            title: String::new(),
            state: AgentState::Waiting,
            for_seconds: 0,
            label: None,
            fleet: None,
            session_id: None,
            cwd: Some("site".into()),
            last_tool: Some("Bash".into()),
            last_message: Some("may I run\r\nthis? ".into()),
            transcript_path: None,
            account: None,
            warning: false,
        };
        assert_eq!(details(&a), ["in site", "asks: may I run  this?"]);
        // Once it works again, the question is old news.
        a.state = AgentState::Working;
        assert_eq!(details(&a), ["in site"]);
        // The folder is what a hook said too, so it cannot break the listing.
        a.cwd = Some("C:\\src\nfake line\u{1b}[2J".into());
        assert_eq!(details(&a), ["in C:\\src fake line [2J"]);
        // Any program can set a window title, so it cannot break the listing either.
        a.title = "claude\r\nfake line\u{1b}]0;x\u{7}".into();
        assert_eq!(
            heading(&a),
            "working        0s  claude  fake line ]0;x  (0x00000001)"
        );
        // The JSON a script reads keeps every field as it came.
        let json = output::ascii_json(&daifuku_core::protocol::to_line(&a).unwrap());
        assert!(json.contains(r#""title":"claude\r\nfake line\u001b]0;x\u0007""#));
        assert!(json.contains(r#""cwd":"C:\\src\nfake line\u001b[2J""#));
        // Nor reorder what the rest of the line reads like.
        a.cwd = Some("C:\\src\\\u{202e}gpj.exe".into());
        assert_eq!(details(&a), ["in C:\\src\\ gpj.exe"]);
        for c in [
            '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
            '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            a.cwd = Some(format!("a{c}b"));
            assert_eq!(details(&a), ["in a b"], "{:#x}", c as u32);
        }
        // Some terminals break a line at the line and paragraph separators.
        a.cwd = Some("a\u{2028}b\u{2029}c".into());
        assert_eq!(details(&a), ["in a b c"]);
        a.title = "claude\u{2028}fake line\u{2029}x".into();
        assert_eq!(
            heading(&a),
            "working        0s  claude fake line x  (0x00000001)"
        );
        let json = output::ascii_json(&daifuku_core::protocol::to_line(&a).unwrap());
        assert!(json.contains(r#""title":"claude\u2028fake line\u2029x""#));
        assert!(json.contains(r#""cwd":"a\u2028b\u2029c""#));
        a.cwd = None;
        assert!(details(&a).is_empty());
    }

    #[test]
    fn status_names_each_agent_by_its_label() {
        use daifuku_core::protocol::AgentWindow;
        use daifuku_core::state::AgentState;
        let agent = |window, label: Option<&str>| AgentWindow {
            window,
            title: "claude".into(),
            state: AgentState::Working,
            for_seconds: 0,
            label: label.map(str::to_owned),
            fleet: None,
            session_id: None,
            cwd: Some("C:\\src".into()),
            last_tool: None,
            last_message: None,
            transcript_path: None,
            account: None,
            warning: false,
        };
        // Six alike titles: the label is what `wait` and `close --terminal` take.
        let site = agent(0x1005e, Some("site"));
        let lines = [vec![heading(&site)], details(&site)].concat();
        assert!(lines.iter().any(|l| l.contains("site")), "{lines:?}");
        assert_eq!(details(&site), ["label site", "in C:\\src"]);
        // The fleet's name and number stand in for a label, and read the same way.
        assert_eq!(
            details(&agent(2, Some("agents 2"))),
            ["label agents 2", "in C:\\src"]
        );
        // A label comes from a hook's session too, so it stays on its line.
        assert_eq!(
            details(&agent(3, Some("site\r\nfake line\u{202e}x"))),
            ["label site  fake line x", "in C:\\src"]
        );
        assert_eq!(details(&agent(4, None)), ["in C:\\src"]);
    }

    #[test]
    fn status_names_the_account_an_agent_runs_on_and_its_warning() {
        use daifuku_core::protocol::AgentWindow;
        use daifuku_core::state::AgentState;
        let agent = |state, account: Option<&str>, warning| AgentWindow {
            window: 1,
            title: "claude".into(),
            state,
            for_seconds: 0,
            label: None,
            fleet: None,
            session_id: None,
            cwd: None,
            last_tool: None,
            last_message: None,
            transcript_path: None,
            account: account.map(str::to_owned),
            warning,
        };
        // Two fleets on two accounts, one past its warn: the warned border differs only in colour.
        assert_eq!(
            details(&agent(AgentState::Working, Some("work"), true)),
            ["account work, past its warn"]
        );
        assert_eq!(
            details(&agent(AgentState::Working, Some("home"), false)),
            ["account home"]
        );
        // Waiting keeps its own colour, but the account is past its warn all the same.
        assert_eq!(
            details(&agent(AgentState::Waiting, Some("work"), true)),
            ["account work, past its warn"]
        );
        assert_eq!(
            details(&agent(AgentState::Done, None, true)),
            ["its account is past its warn"]
        );
        assert!(details(&agent(AgentState::Done, None, false)).is_empty());
        // An account name is the config's, but it stays on its line like the rest.
        assert_eq!(
            details(&agent(AgentState::Done, Some("a\nb"), false)),
            ["account a b"]
        );
    }
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn durations_read_like_a_person_would_say_them() {
        assert_eq!(since(0), "0s");
        assert_eq!(since(59), "59s");
        assert_eq!(since(192), "3m 12s");
        assert_eq!(since(7500), "2h 5m");
    }

    // Windows only: os error 5 is access denied only on Windows.
    #[cfg(windows)]
    #[test]
    fn a_refused_control_pipe_asks_for_an_administrator_terminal() {
        // What the pipe client returns when Windows refuses the open.
        let denied = std::io::Error::from_raw_os_error(5);
        assert_eq!(
            control_error(&denied, false, "daifuku status --json"),
            "the daemon runs elevated and answers only an administrator terminal: open Terminal as administrator (Win+X, then Terminal (Admin), or Windows PowerShell (Admin) on Windows 10) and run: daifuku status --json"
        );
        // A daemon with the user's rights that is busy is said as it is: an
        // administrator terminal would not help.
        let busy = std::io::Error::new(std::io::ErrorKind::TimedOut, "Daifuku is busy");
        assert_eq!(
            control_error(&busy, false, "daifuku status"),
            "Daifuku is busy"
        );
        // So is a server the client itself turned away.
        let stranger = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the process answering is not the daemon",
        );
        assert_eq!(
            control_error(&stranger, false, "daifuku status"),
            "the process answering is not the daemon"
        );
        // A daemon that is not running is said as it is.
        let missing = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Daifuku is not running; `daifuku doctor` says why",
        );
        assert_eq!(
            control_error(&missing, false, "daifuku status"),
            "Daifuku is not running; `daifuku doctor` says why"
        );
        // Elevated already, the terminal is not the problem.
        let spoofed = std::io::Error::from_raw_os_error(5);
        assert_eq!(
            control_error(&spoofed, true, "daifuku status"),
            "Daifuku could not be reached; try again, and run `daifuku doctor` if it fails again"
        );
    }

    #[test]
    fn a_pipe_failure_windows_gave_no_words_for_is_said_plainly() {
        // What the pipe client returns for a failure it did not name, such as
        // ERROR_BAD_PIPE: Windows's text and its number.
        let failed = std::io::Error::from_raw_os_error(230);
        for elevated in [false, true] {
            assert_eq!(
                control_error(&failed, elevated, "daifuku status"),
                "Daifuku could not be reached; try again, and run `daifuku doctor` if it fails again"
            );
        }
        assert_eq!(control_code(&failed, false), ErrorCode::Ipc);
    }

    #[test]
    fn the_command_to_run_again_is_the_one_that_was_asked() {
        assert_eq!(command_line(&Request::Status, false), "daifuku status");
        assert_eq!(
            command_line(&Request::Status, true),
            "daifuku status --json"
        );
        assert_eq!(
            command_line(
                &Request::Open {
                    fleet: Some("my agents".into())
                },
                true
            ),
            "daifuku open \"my agents\" --json"
        );
        assert_eq!(
            command_line(
                &Request::Open {
                    fleet: Some("mochi".into())
                },
                false
            ),
            "daifuku open mochi"
        );
        assert_eq!(
            command_line(&Request::Open { fleet: None }, false),
            "daifuku open"
        );
        assert_eq!(
            command_line(
                &Request::Close {
                    fleet: Some("agents".into())
                },
                false
            ),
            "daifuku close agents"
        );
        assert_eq!(
            command_line(&Request::CloseAll, false),
            "daifuku close --all"
        );
        assert_eq!(command_line(&Request::Stop, false), "daifuku stop");
        assert_eq!(command_line(&Request::Next, true), "daifuku next --json");
    }

    #[test]
    fn a_terminal_left_open_or_a_peer_not_opened_is_work_left_undone() {
        use daifuku_core::protocol::{Response, RestoredPeer, StoppedTerminal};
        let terminal = |window: u64, closed: bool| StoppedTerminal {
            window,
            label: None,
            fleet: None,
            cell: None,
            session_id: None,
            directory: None,
            kept: false,
            closed,
        };
        let stopped = |dry_run: bool, closed: &[bool]| Response::Stopped {
            dry_run,
            terminals: (0..).zip(closed).map(|(w, &c)| terminal(w, c)).collect(),
            leftovers: Vec::new(),
        };
        let stop = |dry_run: bool| Request::StopAgents { dry_run };
        assert!(left_undone(
            &stopped(false, &[true, false, true]),
            &stop(false)
        ));
        assert!(left_undone(&stopped(false, &[false, false]), &stop(false)));
        assert!(!left_undone(&stopped(false, &[true, true]), &stop(false)));
        assert!(!left_undone(&stopped(false, &[]), &stop(false)));
        // A dry run closes nothing, so every terminal reads as not closed.
        assert!(!left_undone(&stopped(true, &[false, false]), &stop(true)));

        let peer = |error: Option<&str>| RestoredPeer {
            label: None,
            directory: r"C:\work".into(),
            session_id: "made-up-1".into(),
            window: error.is_none().then_some(7),
            error: error.map(str::to_owned),
        };
        let restored = |errors: &[Option<&str>]| Response::Restored {
            peers: errors.iter().map(|&e| peer(e)).collect(),
        };
        let restore = |dry_run: bool, forget: bool| Request::Restore { dry_run, forget };
        let failed = restored(&[None, Some("there is no folder C:\\gone"), None]);
        assert!(left_undone(&failed, &restore(false, false)));
        assert!(!left_undone(
            &restored(&[None, None]),
            &restore(false, false)
        ));
        assert!(!left_undone(&restored(&[]), &restore(false, false)));
        // A session that runs already is never opened again, by design.
        let running = restored(&[None, Some("session made-up-2 runs already")]);
        assert!(!left_undone(&running, &restore(false, false)));
        let both = restored(&[
            Some("session made-up-2 runs already"),
            Some("there is no folder"),
        ]);
        assert!(left_undone(&both, &restore(false, false)));
        // A dry run or forget opens nothing, also for a peer that could not open now.
        assert!(!left_undone(&failed, &restore(true, false)));
        assert!(!left_undone(&failed, &restore(false, true)));
        assert!(!left_undone(
            &Response::Ok { message: None },
            &Request::Snap
        ));
    }

    #[test]
    fn stop_agents_says_what_it_closed_kept_and_ended() {
        use daifuku_core::protocol::{Leftover, StoppedTerminal};
        let terminal = |label: Option<&str>, kept: bool, closed: bool| StoppedTerminal {
            window: 0x1234,
            label: label.map(str::to_owned),
            fleet: Some("crew".into()),
            cell: Some(1),
            session_id: Some("abc-1".into()),
            directory: Some(r"C:\work".into()),
            kept,
            closed,
        };
        let leftover = |ended: bool, reason: Option<&str>| Leftover {
            pid: 42,
            name: "node.exe".into(),
            window: 0x1234,
            ended,
            reason: reason.map(str::to_owned),
        };
        assert_eq!(
            stopped_lines(
                false,
                &[
                    terminal(Some("crew 1"), true, true),
                    terminal(None, false, false)
                ],
                &[
                    leftover(true, None),
                    leftover(false, Some("access is denied"))
                ],
            ),
            [
                r"closed crew 1, kept session abc-1 in C:\work for restore",
                "0x00001234 is still open",
                "ended node.exe (42)",
                "left node.exe (42) running: access is denied",
            ]
        );
        assert_eq!(
            stopped_lines(
                true,
                &[terminal(Some("crew 1"), true, false)],
                &[leftover(false, None)]
            ),
            [
                r"would close crew 1, would keep session abc-1 in C:\work for restore",
                "would end node.exe (42) if it outlives its terminal",
            ]
        );
        assert_eq!(
            stopped_lines(false, &[], &[]),
            ["no agent terminal is open"]
        );
    }

    #[test]
    fn spawn_says_the_cell_a_peer_took() {
        assert_eq!(
            spawned_line(0x1234, Some("Site QA"), Some("crew"), Some(2)),
            "opened Site QA in cell 2 of crew (0x00001234)"
        );
        assert_eq!(
            spawned_line(0x1234, None, None, None),
            "opened a terminal (0x00001234)"
        );
    }

    #[test]
    fn a_reply_this_daifuku_cannot_read_is_said_plainly() {
        // What a newer daemon might answer with a result added after this
        // daifuku.
        assert_eq!(
            read_reply(r#"{"result":"focused","window":1}"#),
            Err(format!(
                "this daifuku is {} and cannot read the daemon's answer: run `daifuku install` from the newer daifuku, which also restarts the daemon",
                env!("CARGO_PKG_VERSION")
            ))
        );
        assert_eq!(
            read_reply(r#"{"result":"ok"}"#),
            Ok(daifuku_core::protocol::Response::Ok { message: None })
        );
    }

    #[test]
    fn a_fleet_name_is_quoted_only_when_it_needs_it() {
        assert_eq!(shell_word("agents-2.b_c"), "agents-2.b_c");
        assert_eq!(shell_word("my agents"), "\"my agents\"");
        assert_eq!(shell_word("a&b"), "\"a&b\"");
        assert_eq!(shell_word(""), "\"\"");
        assert_eq!(shell_word("it's 50%"), "\"it's 50%\"");
        assert_eq!(shell_word("a\\b\\"), "a\\b\\");
    }

    #[test]
    fn a_word_powershell_would_change_in_double_quotes_goes_in_single_quotes() {
        assert_eq!(shell_word("$build"), "'$build'");
        assert_eq!(shell_word("a`b"), "'a`b'");
        assert_eq!(shell_word("say \"hi\""), "'say \"hi\"'");
        assert_eq!(shell_word("\u{201c}q\u{201d}"), "'\u{201c}q\u{201d}'");
        assert_eq!(shell_word("\u{201e}q"), "'\u{201e}q'");
        assert_eq!(shell_word("it's $5"), "'it''s $5'");
        assert_eq!(
            shell_word("\u{2018}$\u{2019}\u{201a}\u{201b}"),
            "'\u{2018}\u{2018}$\u{2019}\u{2019}\u{201a}\u{201a}\u{201b}\u{201b}'"
        );
        assert_eq!(
            command_line(
                &Request::Label {
                    window: 5,
                    label: Some("$build".into())
                },
                false
            ),
            "daifuku label 5 '$build'"
        );
    }

    #[test]
    fn the_spawn_to_run_again_keeps_its_arguments() {
        use daifuku_core::config::{Area, MonitorPick, Priority};
        use daifuku_core::peer::{Cell, Spawn};
        let placed = Spawn {
            directory: r"C:\work\my app".into(),
            label: Some("crew 1".into()),
            resume: Some("0e9b6c1a".into()),
            fleet: Some("agents".into()),
            monitor: Some(MonitorPick::Portrait),
            area: Some(Area::Left),
            priority: Some(Priority::BelowNormal),
            ..Spawn::default()
        };
        assert_eq!(
            command_line(&Request::Spawn(placed), true),
            r#"daifuku spawn --dir "C:\work\my app" --label "crew 1" --resume 0e9b6c1a --fleet agents --monitor portrait --area left --priority below-normal --json"#
        );
        let in_cell = Spawn {
            directory: r"C:\work".into(),
            cell: Some(Cell::At(2)),
            from: Some(7),
            ..Spawn::default()
        };
        assert_eq!(
            command_line(&Request::Spawn(in_cell), false),
            r#"daifuku spawn --dir "C:\work" --cell 2"#
        );
    }

    #[test]
    fn help_and_usage_name_the_command_as_it_is_typed() {
        for args in [&["--help"][..], &["spawn", "--help"], &["spawn", "--bogus"]] {
            let argv = std::iter::once(r"C:\Program Files\Daifuku\daifuku.exe")
                .chain(args.iter().copied());
            let text = Cli::try_parse_from(argv)
                .err()
                .unwrap()
                .render()
                .to_string();
            assert!(text.contains("Usage: daifuku "), "{args:?}: {text}");
            assert!(!text.contains("daifuku.exe"), "{args:?}: {text}");
        }
    }

    #[test]
    fn install_no_start_says_an_elevated_daemon_waits_for_sign_in() {
        let mut cli = Cli::command();
        let help = cli
            .find_subcommand_mut("install")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains("next sign-in"), "{help}");
    }

    #[test]
    fn spawn_arguments_that_do_not_fit_exit_2_with_or_without_json() {
        assert_eq!(spawn_usage("x", true), ExitCode::from(2));
        assert_eq!(spawn_usage("x", false), ExitCode::from(2));
    }

    #[test]
    fn a_wait_or_a_follow_to_run_again_is_the_one_asked() {
        assert_eq!(
            wait_line("crew 1", wait::Until::Done, 60, true),
            "daifuku wait \"crew 1\" --until done --timeout 60 --json"
        );
        assert_eq!(
            events_line(Some(7), false),
            "daifuku events --follow --after 7"
        );
        assert_eq!(events_line(None, true), "daifuku events --follow --json");
        for line in [
            wait_line("0x10064e", wait::Until::Turn, 3600, true),
            events_line(Some(7), true),
        ] {
            let cli =
                Cli::try_parse_from(line.split(' ')).unwrap_or_else(|e| panic!("{line}: {e}"));
            assert_eq!(json_flag(&cli.command), Some(true), "{line}");
        }
    }

    #[test]
    fn every_request_is_named_as_the_command_line_takes_it() {
        // The command printed must parse back to the request it came from.
        for request in [
            Request::Open { fleet: None },
            Request::Open {
                fleet: Some("mochi".into()),
            },
            Request::Snap,
            Request::Close { fleet: None },
            Request::Close {
                fleet: Some("agents".into()),
            },
            Request::CloseAll,
            Request::CloseTerminal {
                terminal: "0x10064e".into(),
            },
            Request::StopAgents { dry_run: false },
            Request::StopAgents { dry_run: true },
            Request::Next,
            Request::Demo,
            Request::Status,
            Request::Tasks,
            Request::TaskRelease { id: "C6".into() },
            Request::Events { after: 0 },
            Request::Events { after: 7 },
            Request::Reload,
            Request::Stop,
        ] {
            let line = command_line(&request, true);
            let cli =
                Cli::try_parse_from(line.split(' ')).unwrap_or_else(|e| panic!("{line}: {e}"));
            assert_eq!(json_flag(&cli.command), Some(true), "{line}");
            let back = match cli.command {
                Command::Open { fleet, .. } => Request::Open { fleet },
                Command::Snap { .. } => Request::Snap,
                Command::Close {
                    terminal: Some(terminal),
                    ..
                } => Request::CloseTerminal { terminal },
                Command::Close { all: true, .. } => Request::CloseAll,
                Command::Close { fleet, .. } => Request::Close { fleet },
                Command::StopAgents { dry_run, .. } => Request::StopAgents { dry_run },
                Command::Next { .. } => Request::Next,
                Command::Demo { .. } => Request::Demo,
                Command::Status { .. } => Request::Status,
                Command::Task {
                    action: Some(TaskAction::Release { id, .. }),
                    ..
                } => Request::TaskRelease { id },
                Command::Task { .. } => Request::Tasks,
                Command::Events { after, .. } => Request::Events {
                    after: after.unwrap_or(0),
                },
                Command::Reload { .. } => Request::Reload,
                Command::Stop { .. } => Request::Stop,
                _ => panic!("{line} is not a daemon command"),
            };
            assert_eq!(back, request, "{line}");
        }
    }

    type EventsAnswer = Result<(Vec<LoggedEvent>, u64, u64), wait::Unanswered>;

    /// [`follow_events`] from `after` on `answers`, one every two seconds,
    /// with `installing` saying from the number of asks so far whether an
    /// install runs: the numbers printed, each `after` asked for, and the end.
    fn follow_events_on(
        after: Option<u64>,
        answers: Vec<EventsAnswer>,
        installing: impl Fn(usize) -> bool,
    ) -> (Vec<u64>, Vec<u64>, ErrorCode) {
        let left = std::cell::RefCell::new(answers.into_iter());
        let asked = std::cell::RefCell::new(Vec::new());
        let mut printed = Vec::new();
        let end = follow_events(
            after,
            |after| {
                asked.borrow_mut().push(after);
                // As the daemon does, only the events above `after`.
                left.borrow_mut().next().unwrap().map(|(events, last, at)| {
                    (
                        events.into_iter().filter(|e| e.seq > after).collect(),
                        last,
                        at,
                    )
                })
            },
            |e| printed.push(e.seq),
            || installing(asked.borrow().len()),
            || {},
            || std::time::Duration::from_secs(2 * asked.borrow().len() as u64),
        );
        (printed, asked.into_inner(), end.code)
    }

    fn logged(seqs: std::ops::RangeInclusive<u64>) -> Vec<LoggedEvent> {
        seqs.map(|seq| LoggedEvent {
            seq,
            age_seconds: 0,
            event: daifuku_core::protocol::FleetEvent::Idle {
                window: 7,
                label: None,
                fleet: "crew".into(),
                task: format!("T{seq}"),
            },
        })
        .collect()
    }

    fn not_running() -> EventsAnswer {
        Err(wait::Unanswered {
            code: ErrorCode::Ipc,
            message: "not running".into(),
            busy: false,
        })
    }

    #[test]
    fn events_follow_outlasts_an_install_but_not_a_stop() {
        let answers = || {
            vec![
                Ok((Vec::new(), 5, 100)),
                not_running(),
                not_running(),
                // The new daemon, three events in by the time it answers.
                Ok((Vec::new(), 3, 200)),
                Ok((logged(1..=3), 3, 200)),
                not_running(),
            ]
        };
        let (printed, asked, end) = follow_events_on(None, answers(), |n| (2..=3).contains(&n));
        assert_eq!(printed, vec![1, 2, 3], "{asked:?}");
        assert_eq!(asked, vec![0, 5, 5, 5, 0, 3]);
        assert_eq!(end, ErrorCode::Ipc, "a stop after the install ends it");
        // `daifuku stop` holds no install: it ends at once.
        let (printed, asked, _) = follow_events_on(None, answers(), |_| false);
        assert_eq!((printed, asked), (Vec::new(), vec![0, 5]));
    }

    #[test]
    fn events_follow_after_a_number_a_new_daemon_has_not_reached_prints_all_of_its() {
        let answers = vec![
            Ok((Vec::new(), 3, 200)),
            Ok((logged(1..=3), 3, 200)),
            Ok((logged(4..=4), 4, 200)),
            not_running(),
        ];
        let (printed, asked, _) = follow_events_on(Some(40), answers, |_| false);
        assert_eq!(printed, vec![1, 2, 3, 4]);
        assert_eq!(asked, vec![40, 0, 3, 4]);
        // One the daemon has reached is a place in its own events.
        let answers = vec![
            Ok((logged(41..=42), 42, 200)),
            Ok((Vec::new(), 42, 200)),
            not_running(),
        ];
        let (printed, asked, _) = follow_events_on(Some(40), answers, |_| false);
        assert_eq!((printed, asked), (vec![41, 42], vec![40, 42, 42]));
    }

    #[test]
    fn json_for_a_script_is_ascii_and_reads_the_same() {
        let reply = "{\"title\":\"\u{2733} Gr\u{fc}ezi \u{1f600}\",\"a\\\\b\":1}\n";
        let ascii = output::ascii_json(reply);
        assert_eq!(
            ascii,
            "{\"title\":\"\\u2733 Gr\\u00fcezi \\ud83d\\ude00\",\"a\\\\b\":1}\n"
        );
        let read = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        assert_eq!(read(&ascii), read(reply));
    }

    #[test]
    fn one_terminal_is_not_plural() {
        assert_eq!(terminals(1), "1 terminal");
        assert_eq!(terminals(0), "0 terminals");
        assert_eq!(terminals(6), "6 terminals");
    }

    #[test]
    fn a_handed_out_task_keeps_the_agent_going() {
        let printed: serde_json::Value =
            serde_json::from_str(&stop_block("Daifuku hands you \"C6\"")).unwrap();
        assert_eq!(
            printed,
            serde_json::json!({"decision": "block", "reason": "Daifuku hands you \"C6\""})
        );
    }

    #[test]
    fn the_task_list_marks_the_next_one_and_who_has_each() {
        use daifuku_core::protocol::{FleetQueue, HandedTo, QueuedTask};
        let task = |id: &str, handed_to| QueuedTask {
            id: id.into(),
            title: "Title".into(),
            status: "open".into(),
            handed_to,
            taken: false,
        };
        let fleets = [
            FleetQueue {
                fleet: "crew".into(),
                backlog: r"C:\work\BACKLOG.md".into(),
                error: None,
                tasks: vec![
                    task(
                        "A1",
                        Some(HandedTo {
                            window: Some(0x1234),
                            label: Some("crew 1".into()),
                            session_id: "s".into(),
                            age_seconds: Some(90),
                        }),
                    ),
                    task("A2", None),
                ],
                next: Some("A2".into()),
                stopped: Some("5h 80%, stops at 75%".into()),
                repeated: vec!["A2".into()],
            },
            FleetQueue {
                fleet: "solo".into(),
                backlog: r"C:\solo\BACKLOG.md".into(),
                error: Some("The system cannot find the file specified.".into()),
                tasks: Vec::new(),
                next: None,
                stopped: None,
                repeated: Vec::new(),
            },
        ];
        assert_eq!(
            tasks_text(&fleets),
            "crew: C:\\work\\BACKLOG.md\n  no task goes out now: 5h 80%, stops at 75%\n  more than one task has the id A2: only the first goes out; give each task its own id\n  A1 Title (open), with crew 1 for 1m 30s\n  next A2 Title (open)\nsolo: C:\\solo\\BACKLOG.md\n  could not read it: The system cannot find the file specified.\n"
        );
        assert!(tasks_text(&[]).starts_with("no fleet has a backlog"));
    }

    #[test]
    fn a_task_taken_by_hand_is_marked_so() {
        let fleets: Vec<daifuku_core::protocol::FleetQueue> =
            serde_json::from_value(serde_json::json!([{
                "fleet": "crew",
                "backlog": r"C:\work\BACKLOG.md",
                "tasks": [
                    { "id": "A1", "title": "Title", "status": "open", "taken": true },
                    { "id": "A2", "title": "Other", "status": "open" }
                ],
                "next": "A2"
            }]))
            .unwrap();
        assert_eq!(
            tasks_text(&fleets),
            "crew: C:\\work\\BACKLOG.md\n  A1 Title (open), taken by hand\n  next A2 Other (open)\n"
        );
    }

    /// The JSON doc and the skill name the commands people see that take
    /// `--json` only with `--dry-run`, and those that take no `--json`.
    #[test]
    fn the_docs_name_the_commands_without_json() {
        let cli = Cli::command();
        let parses = |args: &[&str]| Cli::try_parse_from(["daifuku"].iter().chain(args)).is_ok();
        let quoted = |names: Vec<&str>| names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>();
        let seen = || cli.get_subcommands().filter(|c| !c.is_hide_set());
        let takes_json = |c: &clap::Command| c.get_arguments().any(|a| a.get_id() == "json");
        let dry_run_only = quoted(
            seen()
                .filter(|c| takes_json(c))
                .map(clap::Command::get_name)
                .filter(|n| !parses(&[n, "--json"]) && parses(&[n, "--json", "--dry-run"]))
                .collect(),
        );
        let without = quoted(
            seen()
                .filter(|c| !takes_json(c))
                .map(clap::Command::get_name)
                .collect(),
        );
        assert!(
            !dry_run_only.is_empty(),
            "the docs name commands that take --json only with --dry-run"
        );
        let (last, rest) = without.split_last().expect("a command without --json");
        let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let dry_run = format!(
            "{} take it only with `--dry-run`",
            dry_run_only.join(" and ")
        );
        let json_doc = one_line(include_str!("../../../docs/json-output.md"));
        let skill = one_line(include_str!("../../../site/skill/daifuku/SKILL.md"));
        for (name, text, wanted) in [
            (
                "docs/json-output.md",
                json_doc,
                format!(
                    "or fails. {dry_run}; {} and the hidden commands do not take it",
                    without.join(", ")
                ),
            ),
            (
                "the skill",
                skill,
                format!(
                    "with `--json`: {dry_run}, and {} and {last} not at all.",
                    rest.join(", ")
                ),
            ),
        ] {
            assert!(text.contains(&wanted), "{name} should say: {wanted}");
        }
    }

    #[test]
    fn the_hook_is_not_offered_to_people() {
        let cli = Cli::command();
        let hook = cli.find_subcommand("hook").unwrap();
        assert!(hook.is_hide_set());
    }

    /// An agent looks a command up in the skill's command reference, so every
    /// command people see has a row there.
    #[test]
    fn the_skill_has_a_row_for_every_command() {
        let reference = include_str!("../../../site/skill/daifuku/references/commands.md");
        let rows = |name: &str| -> Vec<&str> {
            reference
                .lines()
                .filter(|l| {
                    l.starts_with(&format!("| `daifuku {name}`"))
                        || l.starts_with(&format!("| `daifuku {name} "))
                })
                .collect()
        };
        let cli = Cli::command();
        let missing: Vec<&str> = cli
            .get_subcommands()
            .filter(|c| !c.is_hide_set())
            .map(clap::Command::get_name)
            .filter(|n| rows(n).is_empty())
            .collect();
        assert!(
            missing.is_empty(),
            "references/commands.md has no row for {missing:?}"
        );
        let stop = cli.find_subcommand("stop-agents").unwrap();
        for flag in stop
            .get_arguments()
            .filter_map(clap::Arg::get_long)
            .filter(|&f| f != "json")
        {
            assert!(
                rows("stop-agents")
                    .iter()
                    .any(|r| r.contains(&format!("--{flag}"))),
                "the stop-agents row should name --{flag}"
            );
        }
    }

    /// `restore` opens, and `--forget` drops, the dormant peers and the closed
    /// ones alike, so every text on it names where each comes from.
    #[test]
    fn every_text_on_restore_names_all_it_opens() {
        let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = |file: &str, text: &str, start: &str| {
            let found = text.lines().find(|l| l.starts_with(start));
            (
                file.to_owned(),
                one_line(found.unwrap_or_else(|| panic!("{file}: {start}"))),
            )
        };
        let paragraph = |file: &str, text: &str, part: &str| {
            // A checkout with CRLF line ends has no "\n\n" between paragraphs.
            let text = text.replace("\r\n", "\n");
            let found = text.split("\n\n").find(|p| p.contains(part));
            (
                file.to_owned(),
                one_line(found.unwrap_or_else(|| panic!("{file}: {part}"))),
            )
        };
        let readme = include_str!("../../../README.md");
        let help = Cli::command()
            .find_subcommand("restore")
            .and_then(clap::Command::get_about)
            .map(ToString::to_string)
            .unwrap();
        let texts = [
            ("the restore help".to_owned(), one_line(&help)),
            line("README.md", readme, "| `daifuku restore"),
            paragraph("README.md", readme, "`daifuku restore` opens"),
            line(
                "docs/json-output.md",
                include_str!("../../../docs/json-output.md")
                    .split("### `restore`")
                    .nth(1)
                    .unwrap(),
                "| `peers` |",
            ),
            line(
                "references/commands.md",
                include_str!("../../../site/skill/daifuku/references/commands.md"),
                "| `daifuku restore",
            ),
            line(
                "docs/security.md",
                include_str!("../../../docs/security.md"),
                "| The peers `daifuku spawn` opened",
            ),
        ];
        let mut missing = Vec::new();
        for (file, text) in texts {
            for source in [
                &["Windows last stopped", "Windows restart"][..],
                &["signed out"],
                &["Windows Terminal"],
                &["fleet"],
                &["stop-agents"],
            ] {
                if !source.iter().any(|s| text.contains(s)) {
                    missing.push(format!("{file} should name {}", source[0]));
                }
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
    }

    /// The commands that go to the daemon on its control pipe, which an
    /// elevated daemon turns away from a terminal that is not elevated.
    fn daemon_commands() -> std::collections::BTreeSet<String> {
        let requests = [
            Request::Open { fleet: None },
            Request::Snap,
            Request::Close { fleet: None },
            Request::CloseAll,
            Request::CloseTerminal {
                terminal: "site".into(),
            },
            Request::StopAgents { dry_run: false },
            Request::Next,
            Request::Demo,
            Request::Spawn(daifuku_core::peer::Spawn::default()),
            Request::Label {
                window: 1,
                label: None,
            },
            Request::Restore {
                dry_run: false,
                forget: false,
            },
            Request::Status,
            Request::Tasks,
            Request::TaskRelease { id: "C6".into() },
            Request::Events { after: 0 },
            Request::Reload,
            Request::Stop,
        ];
        // `wait` asks the daemon for its status on the same pipe.
        requests
            .iter()
            .filter_map(|r| command_line(r, false).split(' ').nth(1).map(str::to_owned))
            .chain(["wait".to_owned()])
            .collect()
    }

    /// An elevated daemon turns every command on its control pipe away from a
    /// terminal that is not elevated, so the skill names each, `status` aside.
    #[test]
    fn the_skill_names_every_command_an_elevated_daemon_turns_away() {
        let skill = include_str!("../../../site/skill/daifuku/SKILL.md");
        let listed = skill
            .split("the daemon commands (")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .expect("SKILL.md lists the daemon commands");
        let missing: Vec<String> = daemon_commands()
            .into_iter()
            .filter(|n| n != "status" && !listed.contains(&format!("`{n}`")))
            .collect();
        assert!(
            missing.is_empty(),
            "SKILL.md rule 4 should name {missing:?}"
        );
    }

    /// The README's commands from `open` to `stop`, but those it names as not
    /// so, are the ones that need an administrator terminal for an elevated
    /// daemon: the daemon's own.
    #[test]
    fn the_readme_says_which_commands_an_elevated_daemon_turns_away() {
        let readme = include_str!("../../../README.md");
        let rows: Vec<&str> = readme
            .lines()
            .filter_map(|l| l.strip_prefix("| `daifuku "))
            .filter_map(|l| l.split([' ', '`']).next())
            .collect();
        let from = rows.iter().position(|&n| n == "open").unwrap();
        let to = rows.iter().position(|&n| n == "stop").unwrap();
        let one_line = readme.split_whitespace().collect::<Vec<_>>().join(" ");
        let said = one_line
            .split("The commands that talk to the daemon, `open` to `stop`")
            .nth(1)
            .and_then(|rest| rest.split(", work from").next())
            .expect("README.md says which commands talk to the daemon");
        let range: std::collections::BTreeSet<String> = rows[from..=to]
            .iter()
            .filter(|n| !said.contains(&format!("`{n}`")))
            .map(|&n| n.to_owned())
            .collect();
        assert_eq!(range, daemon_commands());
    }

    /// The README names the dry runs that work from any terminal, which are
    /// not those of a command an elevated daemon turns away.
    #[test]
    fn the_readme_names_the_dry_runs_that_work_from_any_terminal() {
        let one_line = include_str!("../../../README.md")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let sentence = one_line
            .split(". ")
            .find(|s| s.starts_with("`doctor`") && s.ends_with("work from any terminal"))
            .expect("README.md says what works from any terminal");
        let daemon = daemon_commands();
        let cli = Cli::command();
        for c in cli.get_subcommands().filter(|c| !c.is_hide_set()) {
            if !c.get_arguments().any(|a| a.get_long() == Some("dry-run")) {
                continue;
            }
            let name = c.get_name();
            let named = sentence.contains(&format!("`{name}`"));
            assert_eq!(
                named,
                !daemon.contains(name),
                "README.md: {sentence}; {name} --dry-run"
            );
        }
    }

    #[test]
    fn only_a_console_of_its_own_with_a_keyboard_offers_to_install() {
        assert_eq!(bare(true, true, false), Bare::Offer { elevate: true });
        assert_eq!(bare(true, true, true), Bare::Offer { elevate: false });
        // A terminal: its shell shares the console.
        assert_eq!(bare(false, true, false), Bare::Help);
        assert_eq!(bare(false, true, true), Bare::Help);
        // Input from a file or a pipe: nobody to press Enter.
        assert_eq!(bare(true, false, false), Bare::Help);
        assert_eq!(bare(false, false, true), Bare::Help);
    }

    #[test]
    fn the_offer_promises_a_windows_prompt_only_when_one_follows() {
        assert_eq!(
            go_on(true),
            "Windows asks for permission next. Press Enter to install, or close this window to stop."
        );
        assert_eq!(
            go_on(false),
            "Press Enter to install, or close this window to stop."
        );
    }

    #[test]
    fn config_opens_the_file_and_prints_its_path_on_request() {
        let cli = Cli::parse_from(["daifuku", "config"]);
        assert!(matches!(cli.command, Command::Config { path: false, .. }));
        let cli = Cli::parse_from(["daifuku", "config", "--path"]);
        assert!(matches!(cli.command, Command::Config { path: true, .. }));
    }

    #[test]
    fn config_validate_takes_an_optional_file() {
        let cli = Cli::parse_from(["daifuku", "config", "validate"]);
        assert!(matches!(
            cli.command,
            Command::Config {
                action: Some(ConfigAction::Validate { file: None, .. }),
                path: false,
                ..
            }
        ));
        let cli = Cli::parse_from(["daifuku", "config", "validate", "x.json"]);
        let Command::Config {
            action:
                Some(ConfigAction::Validate {
                    file: Some(file), ..
                }),
            ..
        } = cli.command
        else {
            panic!("config validate with a file did not parse");
        };
        assert_eq!(file, std::path::Path::new("x.json"));
    }

    #[test]
    fn config_options_do_not_mix_with_validate() {
        for args in [
            &["config", "--path", "validate"][..],
            &["config", "--json", "validate"],
            &["config", "validate", "--path"],
            &["config", "validate", "a.json", "b.json"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("daifuku").chain(args.iter().copied()))
                    .is_err(),
                "{args:?} parsed"
            );
        }
    }

    #[test]
    fn the_pause_after_install_is_not_offered_to_people() {
        let cli = Cli::command();
        let install = cli.find_subcommand("install").unwrap();
        let pause = install
            .get_arguments()
            .find(|a| a.get_id() == "pause")
            .unwrap();
        assert!(pause.is_hide_set());
        let cli = Cli::parse_from(["daifuku", "install", "--pause"]);
        assert!(matches!(cli.command, Command::Install { pause: true, .. }));
    }

    /// What the Uninstall button in Settings > Apps runs parses, and is
    /// not offered to people.
    #[cfg(windows)]
    #[test]
    fn the_uninstall_settings_runs_parses_and_is_hidden() {
        let cli = Cli::command();
        let uninstall = cli.find_subcommand("uninstall").unwrap();
        let from_settings = uninstall
            .get_arguments()
            .find(|a| a.get_id() == "from_settings")
            .unwrap();
        assert!(from_settings.is_hide_set());
        let args = install::FROM_SETTINGS.split(' ');
        let cli = Cli::try_parse_from(std::iter::once("daifuku").chain(args)).unwrap();
        assert!(matches!(
            cli.command,
            Command::Uninstall {
                from_settings: true,
                purge: false,
                dry_run: false,
                ..
            }
        ));
        assert!(
            Cli::try_parse_from(["daifuku", "uninstall", "--from-settings", "--dry-run"]).is_err(),
            "a dry run is for a terminal"
        );
    }

    /// The `--json` flag of a command, `None` for one that has none.
    fn json_flag(command: &Command) -> Option<bool> {
        match command {
            Command::Open { format, .. }
            | Command::Snap { format }
            | Command::Close { format, .. }
            | Command::StopAgents { format, .. }
            | Command::Next { format }
            | Command::Demo { format }
            | Command::Spawn { format, .. }
            | Command::Restore { format, .. }
            | Command::Label { format, .. }
            | Command::Wait { format, .. }
            | Command::Status { format }
            | Command::Reload { format }
            | Command::Stop { format }
            | Command::Schema { format }
            | Command::Config {
                action: Some(ConfigAction::Validate { format, .. }),
                ..
            }
            | Command::Config {
                action: None,
                format,
                ..
            }
            | Command::Task {
                action: Some(TaskAction::Release { format, .. }),
                ..
            }
            | Command::Task {
                action: None,
                format,
            }
            | Command::Events { format, .. }
            | Command::Doctor { format } => Some(format.json),
            Command::Install { json, .. } | Command::Uninstall { json, .. } => Some(*json),
            Command::DemoAgent { .. }
            | Command::Hook { .. }
            | Command::StatusLine { .. }
            | Command::Group { .. }
            | Command::ConsoleWindow { .. }
            | Command::Heavy { .. } => None,
        }
    }

    #[test]
    fn spawn_sends_an_absolute_folder_and_checks_what_it_can() {
        use daifuku_core::config::{Area, MonitorPick};
        let here = std::env::current_dir().unwrap();
        let s = spawn_request(None, None, None, None, None, None).unwrap();
        assert_eq!(s.directory, here);
        assert!(!s.placed());
        let s = spawn_request(
            Some("sub".into()),
            Some("Site QA".into()),
            Some("abc-1".into()),
            Some("crew".into()),
            Some("Landscape"),
            Some("RIGHT"),
        )
        .unwrap();
        assert_eq!(s.directory, here.join("sub"));
        assert_eq!(s.monitor, Some(MonitorPick::Landscape));
        assert_eq!(s.area, Some(Area::Right));
        assert_eq!(
            (s.label.as_deref(), s.resume.as_deref(), s.fleet.as_deref()),
            (Some("Site QA"), Some("abc-1"), Some("crew"))
        );
        let s = spawn_request(None, None, None, None, Some(r"\\.\DISPLAY2"), None).unwrap();
        assert_eq!(s.monitor, Some(MonitorPick::Device(r"\\.\DISPLAY2".into())));
        for (monitor, area, resume, says) in [
            (Some("sideways"), None, None, "monitor `sideways`"),
            (None, Some("middle"), None, "`middle` is not an area"),
            (None, None, Some("a;b"), "`a;b` is not a session id"),
        ] {
            let e =
                spawn_request(None, None, resume.map(Into::into), None, monitor, area).unwrap_err();
            assert!(e.starts_with(says), "{e}");
        }
        use daifuku_core::peer::Cell;
        let cell = |args: &[&str]| match Cli::try_parse_from(
            ["daifuku", "spawn", "--fleet", "crew"].iter().chain(args),
        )
        .map(|c| c.command)
        {
            Ok(Command::Spawn { cell, .. }) => Ok(cell),
            Ok(_) => panic!("not spawn"),
            Err(e) => Err(e.kind()),
        };
        assert_eq!(cell(&[]), Ok(None));
        assert_eq!(cell(&["--cell"]), Ok(Some(Cell::Free)));
        assert_eq!(cell(&["--cell", "2"]), Ok(Some(Cell::At(2))));
        assert_eq!(cell(&["--cell", "--json"]), Ok(Some(Cell::Free)));
        assert!(cell(&["--cell", "0"]).is_err());
        // Its fleet's grid places it; a place of its own is a mistake.
        assert!(cell(&["--cell", "--area", "left"]).is_err());
        assert!(cell(&["--cell", "2", "--monitor", "portrait"]).is_err());
        let cli = Cli::try_parse_from(["daifuku", "spawn", "--area", "left", "--dir", r"C:\x"]);
        assert!(matches!(
            cli.unwrap().command,
            Command::Spawn { area: Some(a), dir: Some(_), .. } if a == "left"
        ));
    }

    #[test]
    fn a_timeout_an_event_and_a_process_take_digits_only() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("daifuku").chain(args.iter().copied()))
                .map(|c| c.command)
        };
        let timeout = |args: &[&str]| match parse(args) {
            Ok(Command::Wait { timeout, .. }) => Some(timeout),
            _ => None,
        };
        let after = |args: &[&str]| match parse(args) {
            Ok(Command::Events { after, .. }) => after,
            _ => None,
        };
        let pid = |args: &[&str]| match parse(args) {
            Ok(Command::ConsoleWindow { pid }) => Some(pid),
            _ => None,
        };
        assert_eq!(timeout(&["wait", "a"]), Some(3600));
        assert_eq!(timeout(&["wait", "a", "--timeout", "5"]), Some(5));
        assert_eq!(timeout(&["wait", "a", "--timeout", "05"]), Some(5));
        assert_eq!(after(&["events", "--after", "3"]), Some(3));
        assert_eq!(after(&["events", "--after", "05"]), Some(5));
        assert_eq!(pid(&["console-window", "1234"]), Some(1234));
        assert_eq!(pid(&["console-window", "05"]), Some(5));
        for (args, number) in [
            (&["wait", "a", "--timeout"][..], "+5"),
            (&["events", "--after"], "+3"),
            (&["console-window"], "+1234"),
        ] {
            let refusal = |value: &str| match parse(&[args, &[value]].concat()) {
                Ok(_) => panic!("{args:?} {value} was taken"),
                Err(e) => (e.kind(), e.render().to_string()),
            };
            let (kind, text) = refusal(number);
            let (abc_kind, abc_text) = refusal("abc");
            assert_eq!(kind, clap::error::ErrorKind::ValueValidation, "{text}");
            assert_eq!(kind, abc_kind);
            assert_eq!(text, abc_text.replace("'abc'", &format!("'{number}'")));
        }
    }

    #[test]
    fn every_command_that_reports_or_acts_takes_json_after_its_name() {
        for args in [
            &["status", "--json"][..],
            &["doctor", "--json"],
            &["schema", "--json"],
            &["config", "--json"],
            &["config", "--path", "--json"],
            &["config", "--json", "--path"],
            &["config", "validate", "--json"],
            &["config", "validate", "--json", "x.json"],
            &["config", "validate", "x.json", "--json"],
            &["open", "--json"],
            &["open", "agents", "--json"],
            &["open", "--json", "agents"],
            &["snap", "--json"],
            &["close", "--json"],
            &["close", "agents", "--json"],
            &["close", "--all", "--json"],
            &["next", "--json"],
            &["demo", "--json"],
            &["spawn", "--json"],
            &["restore", "--json"],
            &["label", "0x10", "site", "--json"],
            &["wait", "site", "--json"],
            &[
                "wait",
                "--until",
                "done",
                "--timeout",
                "60",
                "site",
                "--json",
            ],
            &["restore", "--dry-run", "--json"],
            &["spawn", "--dir", "x", "--label", "a b", "--json"],
            &["reload", "--json"],
            &["stop", "--json"],
            &["events", "--json"],
            &["events", "--follow", "--after", "3", "--json"],
            &["install", "--dry-run", "--json"],
            &["install", "--json", "--dry-run", "--no-hooks"],
            &["uninstall", "--dry-run", "--json"],
            &["uninstall", "--purge", "--json", "--dry-run"],
        ] {
            let cli = Cli::try_parse_from(std::iter::once("daifuku").chain(args.iter().copied()))
                .unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert_eq!(json_flag(&cli.command), Some(true), "{args:?}");
        }
        let cli = Cli::try_parse_from(["daifuku", "status"]).unwrap();
        assert_eq!(json_flag(&cli.command), Some(false));
        let cli = Cli::try_parse_from(["daifuku", "config", "--path", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Config {
                action: None,
                path: true,
                format: Format { json: true }
            }
        ));
    }

    #[test]
    fn json_is_refused_where_it_does_not_belong_with_a_usage_error() {
        for args in [&["--json", "status"][..], &["hook", "--json"]] {
            let e = Cli::try_parse_from(std::iter::once("daifuku").chain(args.iter().copied()))
                .err()
                .unwrap_or_else(|| panic!("{args:?} parsed"));
            assert_eq!(
                e.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{args:?}"
            );
            assert_eq!(usage_message(&e), "unexpected argument '--json' found");
        }
        // Install and uninstall take it only for a dry run.
        for command in ["install", "uninstall"] {
            let e = Cli::try_parse_from(["daifuku", command, "--json"])
                .err()
                .unwrap_or_else(|| panic!("{command} --json parsed"));
            assert_eq!(
                e.kind(),
                clap::error::ErrorKind::MissingRequiredArgument,
                "{command}"
            );
            assert!(usage_message(&e).contains("--dry-run"), "{command}");
        }
        let e = Cli::try_parse_from(["daifuku", "open", "a", "b", "--json"])
            .err()
            .unwrap();
        assert!(!usage_message(&e).starts_with("error: "));
        assert!(!usage_message(&e).is_empty());
    }

    #[test]
    fn help_with_json_is_still_help() {
        let e = Cli::try_parse_from(["daifuku", "status", "--json", "--help"])
            .err()
            .unwrap();
        assert_eq!(e.kind(), clap::error::ErrorKind::DisplayHelp);
    }

    // Windows only: os error 5 is access denied only on Windows.
    #[cfg(windows)]
    #[test]
    fn a_daemon_that_could_not_be_asked_has_a_code_for_each_reason() {
        let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "not running");
        assert_eq!(control_code(&missing, false), ErrorCode::DaemonNotRunning);
        assert_eq!(control_code(&missing, true), ErrorCode::DaemonNotRunning);
        let denied = std::io::Error::from_raw_os_error(5);
        assert_eq!(control_code(&denied, false), ErrorCode::NotElevated);
        assert_eq!(control_code(&denied, true), ErrorCode::Ipc);
        let busy = std::io::Error::new(std::io::ErrorKind::TimedOut, "busy");
        assert_eq!(control_code(&busy, false), ErrorCode::Ipc);
    }

    #[cfg(windows)]
    #[test]
    fn a_config_the_user_may_write_opens_without_a_prompt() {
        let file = std::env::temp_dir().join(format!("daifuku-config-{}.json", std::process::id()));
        std::fs::write(&file, "{}").unwrap();
        assert!(writable(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
        let mut read_only = std::fs::metadata(&file).unwrap().permissions();
        read_only.set_readonly(true);
        std::fs::set_permissions(&file, read_only.clone()).unwrap();
        assert!(!writable(&file));
        // On Windows this clears the read-only attribute and nothing more.
        #[allow(clippy::permissions_set_readonly_false)]
        read_only.set_readonly(false);
        std::fs::set_permissions(&file, read_only).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(!writable(&file));
    }

    #[test]
    fn open_takes_an_optional_fleet() {
        let cli = Cli::parse_from(["daifuku", "open", "mochi"]);
        assert!(matches!(cli.command, Command::Open { fleet: Some(ref f), .. } if f == "mochi"));
        let cli = Cli::parse_from(["daifuku", "open"]);
        assert!(matches!(cli.command, Command::Open { fleet: None, .. }));
    }
}
