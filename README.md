# Daifuku

Daifuku opens six Claude Code terminals in a grid on Windows with one key.
The colour of each window's border shows whether its agent is working,
waiting for you, done or stopped by an error. It works with Codex too.

![Six agents in a grid, their borders changing colour as they work, wait, fail and finish](docs/demo.gif)

Daifuku itself never goes online. It runs with your own rights unless you
change that; only installing and uninstalling ask for administrator rights.
Installing adds hooks to the settings of Claude Code, and of Codex if you have
it, so the agents can report what they do. Your own hooks stay as they are,
and uninstalling takes Daifuku's out again.

## Start

1. [Download Daifuku](https://portfolio-izanagi.vercel.app/projects/daifuku)
   and double-click it. It is not signed, so Windows may say "Windows
   protected your PC": click More info, then Run anyway.
2. Open a new terminal and type `daifuku demo`. Six scripted agents show how
   it looks, without a real one. Ctrl+Alt+F4 closes them again.
3. Run `daifuku config` and give the fleet your project's folder as
   `"directory": "C:\\src\\app"`, with every backslash twice. Save the file.
   Without a folder, Claude Code asks in every terminal, every time, whether
   you trust it.
4. Press Ctrl+Alt+Enter for six terminals running Claude Code. Ctrl+Alt+F4
   closes these too, all at once and without asking, even while an agent
   works.

After you sign in to Windows again, type `daifuku open` once; the keys work
from then on.

You need Windows 10 or 11 with Windows Terminal, signed in with an account
that is an administrator itself; Windows 11's Administrator protection is not
supported. A PC with an ARM processor takes the ARM64 download under Other
ways to install.

## What it does

| Key | |
|---|---|
| Ctrl+Alt+Enter | opens six terminals running Claude Code, in a grid on the monitor you choose |
| Ctrl+Alt+N | visits the waiting agents first, longest waiting first, then the failed ones; press it again for the next one |
| Ctrl+Alt+Backspace | puts every terminal back in its cell |
| Ctrl+Alt+F4 | closes every fleet at once, without asking: an agent still working ends with its terminal |

Each border shows its agent: blue working, yellow waiting for you at a
permission prompt or a question, green done (its turn is over, or it has just
started), red its turn ended on an error, such as a rate limit.

It works with Claude Code and Codex, in Windows Terminal. The daemon and its
fleets run with your own rights by default. For fleets that open as
administrator, which also keeps them out of a tiling window manager's reach,
set `"elevated": true` at the top of the config and `"admin": true` on those
fleets, then run `daifuku install` twice from an administrator terminal: the
first locks the config, the second, once you have looked through it, starts
the elevated daemon. The agent in such a terminal, and every command it runs,
then runs as administrator.

After install, `daifuku` works by name in every new terminal, and
`daifuku doctor` checks the whole setup and says how to fix anything that is
wrong. To see it work without a real agent, `daifuku demo` opens six
scripted ones.

## Configure

Every key is optional, but give a Claude Code fleet a `directory`, as said
below. `daifuku config` opens `C:\ProgramData\Daifuku\daifuku.json` in your
editor for `.json` files, or Notepad when there is none. While the daemon
runs with your own rights, install lets you write that file. Once it sets
`"elevated": true` only administrators may, so from an ordinary terminal
Windows asks for permission first. The daemon picks up every saved change
within two seconds; `daifuku reload` from an administrator terminal applies
it at once.

Do not take ownership of the folder or give your account write access to it:
the next install would set it aside and start a new one. An editor that reads the
linked schema completes and checks the keys, and `daifuku config validate`
checks the file the way the daemon reads it, from any terminal; give it a
path to check another file first.
[docs/configuration.md](docs/configuration.md) has every key.

```json
{
  "fleets": [
    { "name": "agents", "count": 6, "monitor": "portrait", "directory": "C:\\src\\app" },
    {
      "name": "site",
      "count": 4,
      "monitor": "primary",
      "directory": "C:\\src\\site",
      "hotkey": "ctrl + alt + w"
    }
  ]
}
```

| Fleet key | Default | |
|---|---|---|
| `count` | `6` | 1 to 16 terminals |
| `monitor` | `"portrait"` | `portrait`, `landscape`, `primary`, `secondary`, `cursor`, or a device name |
| `area` | `"full"` | the part of the monitor it fills: `full`, `left`, `right`, `top`, `bottom`, or `{ "x", "y", "width", "height" }` in fractions |
| `command` | `"claude"` | the PowerShell command each terminal runs; `{n}` is its number; `null` for a plain shell |
| `directory` | your profile | where the terminals start, your profile too when the folder is not there; `{n}` is its number |
| `admin` | `false` | open as administrator; needs `"elevated": true` |
| `hotkey` | `"ctrl + alt + return"` | the key that opens this fleet; a second fleet needs its own, or `null` |
| `shape` | automatic | force a grid, `{ "columns": 3, "rows": 2 }` |
| `with` | none | other fleets, by name, that open with this one |
| `priority` | none | `idle`, `below-normal` or `normal`; the whole tree in each terminal runs at it and ends with it, but for a program that asks Windows to leave |

Gaps are in `gaps`, the look of the borders in `border`, the global keys in
`hotkeys`, and `"sound": true` plays Windows' Asterisk sound when an agent
starts waiting.

Give a Claude Code fleet a `directory`: Claude Code does not remember that
you trust your profile folder, so a fleet started there asks for trust in
every terminal, every time.

## Accessibility

Colour is never the only signal. Every state has its own border width, so the
states read in greyscale and to every kind of colour vision:

| State | Width at the default of 4 px | Catppuccin | Colour-blind palette |
|---|---|---|---|
| done | 2 px | green | bluish green |
| working | 4 px | blue | sky blue |
| failed | 6 px | red | vermilion |
| waiting | 8 px, breathing slowly | yellow | orange |

- `"border": { "palette": "colorblind" }` switches to the Okabe-Ito colours,
  chosen to stay distinct for deuteranopia, protanopia and tritanopia. Your
  own four colours go in `"colours"`.
- The warning colour of an account past its `warn` keeps the state's width:
  `daifuku status` says it in words, `past its warn` under each of its agents.
- With a high contrast theme on, the borders take the theme's system colours,
  each state keeps its own width, and nothing breathes.
- With "Show animations in Windows" off, the waiting border stops breathing.
  `"pulse": false` turns it off either way.
- `"sound": true` for a chime when an agent starts waiting for you: the
  Asterisk sound of your own sound scheme.
- Everything works from the keyboard, and `daifuku status` lists every agent
  and its state in plain text, for a screen reader or a script
  (`--json`).

## How agents report

The agent calls `daifuku hook` on every change of state, in the background but
for two hooks. The hook finds the terminal window it runs in and tells
the daemon, which colours that window's border. Several agents in tabs of one
window show the most urgent of their states.

The agent waits for Claude Code's `Stop` hook: when its fleet has a
[`backlog`](docs/configuration.md#backlog), the answer can be its next task,
which it goes on with instead of stopping, and may take up to five seconds. It
also waits for Codex's `SessionEnd`, which Codex runs in the foreground. An
event that finds no daemon running starts it, which can take four seconds more.

No hook reports your answer at a permission prompt, so after you approve one
the border stays yellow until the approved tool has run. A Claude Code turn
you interrupt, with Esc or by saying no at a permission prompt, turns green
once Claude Code reports its prompt idle, about a minute later.

## Commands

| | |
|---|---|
| `daifuku open [fleet]` | open a fleet, or bring it back |
| `daifuku snap` | put every terminal back in its cell |
| `daifuku next` | focus the agent that has waited longest, then failed ones |
| `daifuku close [fleet]` | close a fleet |
| `daifuku close --all` | close every open fleet |
| `daifuku close --terminal <window or label>` | close one terminal and end what its agent left running |
| `daifuku stop-agents [--dry-run]` | close every fleet terminal and every spawned one, keep its session for `restore`, end what the agents left running |
| `daifuku status` | fleets, agents, hotkeys and each account's use of its limits |
| `daifuku status-line [--quiet]` | report an account's limits from Claude Code's status line |
| `daifuku demo` | six scripted agents |
| `daifuku spawn [--dir] [--label] [--resume] [--cell]` | one agent terminal on its own, in a folder, or in a cell of a fleet |
| `daifuku restore [--dry-run] [--forget]` | open the spawned terminals again that were open when Windows restarted, you signed out or Windows Terminal ended, and those closed with their fleet or by `stop-agents` |
| `daifuku label <window> [label]` | give an agent's terminal a label |
| `daifuku wait <window or label> [--until done]` | wait until an agent stops working, or reaches one state |
| `daifuku task [release <id>]` | each backlog's open tasks and who has which, or take one back |
| `daifuku events [--follow]` | limits reached or reset, and agents idle while a task waits |
| `daifuku group [--priority] -- <program>` | run a program and all it starts at one priority, ending together, but for a program that asks Windows to leave |
| `daifuku heavy -- <program>` | run a build at idle priority, one at a time with the other heavy jobs |
| `daifuku reload` | re-read the config |
| `daifuku stop` | stop the daemon |
| `daifuku config` | open the config file |
| `daifuku config --path` | print where the config file is |
| `daifuku config validate [path]` | check a config file without the daemon |
| `daifuku schema` | print the config's JSON schema |
| `daifuku doctor` | check the setup |
| `daifuku install [--no-hooks] [--no-start]` | install, or update in place |
| `daifuku install --dry-run` | list what install would change |
| `daifuku uninstall [--purge]` | remove it again |
| `daifuku uninstall --dry-run [--purge]` | list what uninstall would remove |

The commands that talk to the daemon, `open` to `stop` but for `status-line`,
`group` and `heavy`, work from your own terminals. With `"elevated": true`
the daemon answers only elevated
processes, so they need an administrator terminal: from an ordinary one they
stop with an error that names the command to run, except `status`, which
says what it can tell without the daemon: installed or not, the daemon
process, the logon task and the config. `doctor`, `config validate`, `schema`,
`config --path` and the dry runs of `install` and `uninstall` work from any
terminal. The hotkeys work
from anywhere while the daemon runs. Without `"elevated": true` it does not
start with Windows: after you sign in, the first `daifuku open`, or the first
event of an agent, starts it, and the keys work from then on.

## Use it from a script or an AI assistant

Every command in the table but `status-line`, `group` and `heavy` takes
`--json`, `install` and `uninstall` only with `--dry-run`: it prints one
JSON document on standard output, errors included, for a script or an
assistant to read. These work from any terminal:

```powershell
daifuku status --json
daifuku doctor --json
daifuku config validate --json
daifuku install --dry-run --json
```

[docs/json-output.md](docs/json-output.md) lists each shape and the error
codes.

An agent that hands out work opens the others one at a time, each in its
own folder, and waits for each turn to end:

```powershell
daifuku spawn --dir C:\src\site --label site --area right --json
daifuku wait site --json
daifuku status --json
```

`wait` returns when the agent's next turn ends, with the state it ended in.
After Windows restarts, you signed out or Windows Terminal itself ended,
`daifuku restore` opens the spawned terminals that were open again, and
those closed with their fleet or by `stop-agents`, each resuming its session
in its own folder.

A lead with a crew: with a fleet `crew` of three stacked on the right half,
`--cell` puts each spawned terminal in the next free cell of its grid, where
`snap` and `close crew` treat it as one of the crew, also after the daemon
restarts, and `restore` puts it back in the same cell. While the crew is
open, a spawn from it with none of `--cell`, `--monitor` and `--area` takes
a free cell too; with every cell taken, or the crew closed, it fills the
right half. A terminal whose agent ended closes by itself once nothing
the agent started, and no shell of your own in another pane or tab, still
runs in it; `close --terminal` closes one at any
time, and ends what its agent left running.
A fleet with `"resume": true` keeps every one of its terminals that way, so
its key opens each back in its cell, resuming, after the fleet was closed;
after Windows restarts `daifuku open` with its name does, as the keys do not
work yet. With `daifuku status-line` as Claude Code's status line, `daifuku
status` shows how much of its limits each account has used, and an account's
`warn` colours its terminals' borders as it nears a cap
([usage](docs/configuration.md#usage)).

```powershell
daifuku spawn --fleet crew --cell --dir C:\src\site --label site --json
daifuku spawn --fleet crew --cell --dir C:\src\docs --label docs --json
daifuku close --terminal site
```

## Other ways to install

On a PC with an ARM processor (Settings > System > About says "ARM-based
processor" under System type), download
[daifuku-arm64.exe](https://portfolio-izanagi.vercel.app/projects/daifuku)
and double-click it the same way.

The zips hold the same program as two files, `daifuku.exe` and
`daifukud.exe`, for x64 and ARM64, both on the
[download page](https://portfolio-izanagi.vercel.app/projects/daifuku).
Right-click one, choose Extract All, and double-click `daifuku.exe` in the
new folder.

From an administrator terminal in its folder, `.\daifuku.exe install` does
the same as the double click. `--no-hooks` leaves Claude Code's and Codex's
settings alone, and `--no-start` stops a running daemon and
leaves it to start with the next `daifuku` command or agent hook, an elevated
one with its logon task at the next sign-in. `.\daifuku.exe install --dry-run`
lists every file, folder, `PATH` entry, task, hook and Settings entry it
would create or change, and changes nothing; it runs from any terminal.

To install a build of your own, see [Build from source](#build-from-source).

## Your data, updates and removal

Install copies Daifuku to `C:\Program Files\Daifuku`, lists it in Settings >
Apps > Installed apps, adds that folder to the machine `PATH`, starts it, and
adds its hooks to
`%USERPROFILE%\.claude\settings.json` (and to Codex's
`%USERPROFILE%\.codex\hooks.json`, if Codex is installed). Your own hooks stay
exactly as they are. Claude Code sessions that are already open normally pick
the hooks up by themselves; restart one that still shows no border. Codex runs
new hooks only after you trust them in its `/hooks` menu.

A settings file behind a link that leads out of your profile is left alone,
and the installer says so; make it a real file in your profile and install
again. Install adds hooks to these two files, and to the same files in
the folders of each account your config names under
[`accounts`](docs/configuration.md#accounts). If `CLAUDE_CONFIG_DIR` or
`CODEX_HOME` moves an agent's settings anywhere else, copy Daifuku's hooks
into the file there yourself, and remove them there when you uninstall;
install names that file, and doctor names it when the hooks there are
missing.

The config lives in `C:\ProgramData\Daifuku`. The daemon keeps its saved
state and its log, in a `logs` folder, in
`%LocalAppData%\Daifuku`, or beside the config when the config sets
`"elevated": true`.

To update, download the new `daifuku.exe` and double-click it again; your
config and hooks are kept. A `ProgramData\Daifuku` folder that is
not locked to administrators the way install leaves it, such as one another
program made or one whose owner or access list was changed, is renamed to
`Daifuku-set-aside` next to it, with everything in it, and a new one takes its
place. Install warns before it does that, and copies your config into the new
folder unless another account may have written it or it is behind a link.

To remove Daifuku, open Settings > Apps > Installed apps, click the three
dots next to Daifuku and choose Uninstall (on Windows 10, Settings > Apps >
Apps & features, Daifuku, Uninstall). Windows asks for permission, and a
window lists what was removed. Uninstall takes out the program, its entry in
Settings, the `PATH` entry, any logon task and the hooks, and keeps your
config, logs and saved state. While another user of the PC still has Daifuku,
it takes out only your part, the daemon, logon task and hooks, and the last
one to uninstall removes the program. From an administrator terminal,
`daifuku uninstall` does the same, and `daifuku uninstall --purge` removes
those too, except the config the others share. While Daifuku runs on your
desktop, uninstall it there: over SSH it refuses and removes nothing.
`daifuku uninstall --dry-run`, with `--purge` or without, lists what it would
remove. The downloaded `daifuku.exe`, or the folder you extracted a zip into,
can be deleted at any time.

## Build from source

Windows only. In PowerShell, install the C++ build tools with the Windows
SDK, then Rust and Git:

```powershell
winget install --id Microsoft.VisualStudio.BuildTools -e --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install --id Rustlang.Rustup -e
winget install --id Git.Git -e
```

Then, in a new terminal:

```powershell
git clone https://github.com/dominikkoenitzer/Daifuku
cd Daifuku
cargo build --release --locked
```

The first `cargo` command in the folder fetches the stable toolchain that
`rust-toolchain.toml` names; `Cargo.toml` needs Rust 1.96 or newer. To
install what you built, double-click `target\release\daifuku.exe`, or run
`.\target\release\daifuku.exe install` from an administrator terminal.
`cargo test` runs the suite.

Both exes are self-contained: the C runtime is linked in, so they run on any
Windows PC without installing a runtime.

## Security

The daemon runs with your own rights unless the config sets
`"elevated": true`. An elevated daemon runs as
administrator, so nothing an ordinary program can change decides what it
starts:

- the binaries live in `Program Files`;
- the config lives in a folder only administrators can write, owned by the
  Administrators group, and is writable by administrators only;
- its commands arrive on a pipe only elevated processes can open;
- Windows Terminal is found through its package and PowerShell through the
  system folders, never through `PATH`.

Hooks use a separate pipe, open to the signed-in user, that can do nothing but
set the state shown for a window: its border, the chime, and its place in the
next key's queue.

The full threat model is in [docs/security.md](docs/security.md); report
vulnerabilities as described in [SECURITY.md](SECURITY.md).

## Docs

[Configuration](docs/configuration.md), [JSON output](docs/json-output.md),
[threat model](docs/security.md) and [changelog](CHANGELOG.md).

## Licence

[GPL-3.0-only](LICENSE).
