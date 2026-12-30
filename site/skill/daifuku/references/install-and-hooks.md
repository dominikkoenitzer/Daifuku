# Install, hooks and uninstall

## Requirements

- Windows 10 or 11 with Windows Terminal. Without it, install says so and names the fix: `winget install Microsoft.WindowsTerminal`.
- A signed-in account that is an administrator itself. Install refuses a terminal that runs as another account than the one signed in, as happens when a standard user's prompt takes an administrator's password. Windows 11's Administrator protection is not supported.

## Install

1. Download `daifuku.exe`, or `daifuku-arm64.exe` on an ARM PC (Settings > System > About, System type), from https://portfolio-izanagi.vercel.app/projects/daifuku. It carries the daemon, `daifukud.exe`, inside it, so it is the only file needed.
2. Double-click it, press Enter, approve the Windows prompt. A second window shows what install did; Enter closes it.

From an administrator terminal in the download folder, `.\daifuku.exe install` does the same. The release also has zips, `daifuku-windows-x64.zip` and `daifuku-windows-arm64.zip`, with `daifuku.exe` and `daifukud.exe` as two files; extract one before running `daifuku.exe` from it, which otherwise says to extract it first. The exes are self-contained; no runtime to install.

Install, in order:

1. Stops a running daemon.
2. Copies itself to `C:\Program Files\Daifuku` as `daifuku.exe`, whatever the download was called, puts `daifukud.exe` next to it (the one it carries, or the one next to it from a zip), and adds that folder to the machine `PATH`.
3. Lists Daifuku in Settings > Apps > Installed apps: the key `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Daifuku`, whose Uninstall button runs the installed `daifuku.exe`.
4. Locks `C:\ProgramData\Daifuku` to administrators. A folder there that is not locked that way is renamed to `C:\ProgramData\Daifuku-set-aside` (then `-2` and so on) before the copy in step 2, with everything in it, and a new one is made. Install prints a warning first, and copies the config into the new folder unless another account may have written it or it is behind a link. Nothing in the old folder is deleted, also not by uninstall.
5. Writes `C:\ProgramData\Daifuku\daifuku.json` with the defaults spelled out, unless a config is already there (`kept config`). While the config does not set `"elevated": true`, the user who installs may write the file, though not delete it or change who may, and no other user may; a config that sets it is writable by administrators only. A config the user could write that sets `"elevated": true` is only locked: that install registers no task, starts no daemon and says to check the file and run `daifuku install` again.
6. Writes no logon task for an ordinary daemon, and removes one an earlier version wrote for this user; the daemon runs with the user's own rights, started on demand (step 7). Only when the config sets `"elevated": true` does it register the logon task `\Daifuku\Daemon-<user SID>`, which starts `daifukud.exe` elevated at this user's sign-in, at normal priority, with no time limit, since an elevated daemon needs a start without a prompt. It also removes the task `\Daifuku\Daemon` of earlier versions when that one runs for this user.
7. Starts the daemon, unless `--no-start`: an ordinary one directly, with the signed-in user's own rights even though the install runs elevated; an elevated one through its logon task. When the start fails the install still succeeds and says so. After that the first command line or hook event of any later session starts an ordinary daemon on demand when none is listening.
8. Adds the hooks, unless `--no-hooks` (below).
9. Prints how to open the first fleet, for example `To open your first fleet, press ctrl + alt + return.`, before it that a fleet of `claude` without a `directory` needs a folder first (`daifuku config`), and that after the next sign-in to Windows the keys work once `daifuku open` has run.

To update, run the new `daifuku.exe` the same way. Config and hooks are kept; hooks that call another copy of `daifuku.exe` get the new path.

## Hooks

| Agent | File install writes | Events |
|---|---|---|
| Claude Code | `%USERPROFILE%\.claude\settings.json` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PermissionDenied`, `Notification`, `Elicitation`, `ElicitationResult`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop`, `StopFailure`, `SessionEnd` |
| Codex | `%USERPROFILE%\.codex\hooks.json`, only when the `.codex` folder exists | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `SubagentStart`, `PreCompact`, `PostCompact`, `Stop`, `Interrupt`, `SessionEnd` |

For each event, install appends one group to `hooks.<Event>` and leaves every other hook, key and order as it was. A file that does not exist is created. Running install twice changes nothing the second time.

Claude Code entry:

```json
{ "hooks": [ { "type": "command", "command": "C:\\Program Files\\Daifuku\\daifuku.exe", "args": ["hook"], "async": true, "timeout": 10 } ] }
```

The `Stop` entry differs: `"args": ["hook", "--ask"]` and no `async`, so the agent waits for its answer.

Codex entry:

```json
{ "hooks": [ { "type": "command", "command": "& \"C:\\Program Files\\Daifuku\\daifuku.exe\" hook", "async": true, "timeout": 10 } ] }
```

Claude Code's `Stop` entry is the exception: `"args": ["hook", "--ask"]` and no `async`, so Claude Code waits for it, as the hook that may hand the agent its next task from a fleet's `backlog`.

Codex limits `SessionEnd` and `Interrupt` hooks, so there the timeout is `3`, and the `SessionEnd` entry has no `async`.

A hook is Daifuku's when it runs a program named exactly `daifuku.exe` with `hook`. Uninstall removes exactly those.

Two hooks make the agent wait: Claude Code's `Stop`, up to five seconds for the daemon's answer when a fleet has a `backlog`, and Codex's `SessionEnd`, which Codex runs in the foreground. All others run in the background. A hook finds the Windows Terminal window it runs in and sends the state to the daemon over a pipe, normally within 100 ms. The first event without a running daemon starts it, which can take up to four seconds. It prints nothing but a task the daemon hands that `Stop` hook, and always exits 0, so a stopped daemon never disturbs an agent.

Install leaves a settings file alone, and says why, when:

- the file or its folder is a link that leads out of the user's profile;
- the file is not valid JSON, or `hooks` in it is not an object;
- no desktop shell is running to borrow the user's own rights from, as on a build server.

Install also writes the same files in the folders of each account under `accounts` in the config, once the agent has made that folder by signing in, and only inside the profile. Uninstall removes them there.

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` set any other way move an agent's settings. Install still writes only the files in the profile and the accounts' folders, and prints which file the agent reads instead. Copy the Daifuku entries into that file by hand, after showing the user the change, and remove them there by hand after an uninstall. `daifuku doctor` checks the file the variable points to.

After install, Claude Code sessions already open normally pick the hooks up; restart one that still shows no border. Codex runs new hooks only after the user trusts them in its `/hooks` menu.

## Uninstall

Settings > Apps > Installed apps > Daifuku > Uninstall does the same as the command below: Windows asks for permission, and the window lists each step. From an administrator terminal:

```powershell
daifuku uninstall
```

It stops the daemon, removes any logon task, removes Daifuku's hooks from `%USERPROFILE%\.claude\settings.json` and `%USERPROFILE%\.codex\hooks.json`, removes `C:\Program Files\Daifuku` from the machine `PATH`, deletes that folder and removes the Settings > Apps entry. It keeps `C:\ProgramData\Daifuku` (config, logs, saved state) and `%LocalAppData%\Daifuku` (the logs and saved state of a daemon with the user's own rights). `daifuku uninstall --purge` deletes both folders too.

One install serves every user of the PC. While another user still has Daifuku, uninstall takes only this user's part: the daemon, the logon task and the hooks. It then prints `kept         C:\Program Files\Daifuku: C:\Users\ben still has Daifuku; the last user to uninstall removes the program`, naming the other user's profile. With `--purge` it also deletes this user's own files, and leaves the shared config. Install notes each user in `C:\Program Files\Daifuku\users`; a user from before that note is known by Daifuku's hooks in the profile or by the logon task. To remove the program although that user is still there, uninstall from that account too, or take the hooks out of its settings and delete its file in `users`.

A file it cannot remove is listed with `left`. Hooks in a file that `CLAUDE_CONFIG_DIR` or `CODEX_HOME` points to stay; remove those by hand.
