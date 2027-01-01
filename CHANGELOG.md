# Changelog

## Unreleased

- A backlog whose lines end with a lone carriage return is read line by line.
  The whole file counted as one task.
- A task heading may stand up to three spaces in, or have a tab after `###`.
  Such a task never went out.
- When a fleet's config names another backlog and then its first one again, a
  single read caught in the middle of a save no longer lets go of a task that
  is being worked on.
- When a fleet moves to a copy of its backlog, another fleet that works through
  the first file is not given the task that is still being worked on, and
  `daifuku task` shows there who has it.
- An agent that ends just as the daemon starts is no longer shown as working.
- A usage file that does not read is no longer saved over. A damaged one is kept
  under its name with `.unreadable` after it, and new numbers are saved again.
  One that another program holds stays as it is until the daemon starts again.
- A second tasks file that does not read no longer replaces the first one put
  aside: it is kept next to it as `.unreadable.2`, the next as `.3`.

## 0.4.10, 2026-12-31

- The last line of `install` says to give a Claude Code fleet a folder first.
  Without one, every terminal asks whether you trust your profile folder.
- A new config has the fleet's `directory` in it, empty, and install's last line
  shows how to write a path there.
- A path in the config with single backslashes is always refused, with how to
  write it. `C:\repos\trading` or `C:\temp` passed the check, with a tab or line
  break in it, and the fleet opened in your profile folder.
  The same goes for a path in a fleet's `command`, such as `C:\tools\new.bat`.
  `install` and `daifuku config validate` name the line, and an update stops
  before it changes anything, so the version you have and its fleets run on
  until the path is mended.
- `daifuku config` says that a file with a mistake is not used, and which
  command says what is wrong.
- `daifuku task` marks a task as taken by hand when `claims` has a folder with
  its id, and `--json` has it as `taken`. It looked free.
- With 256 tasks handed out, the most at once, `daifuku task` names no next one
  and says why. It named one that did not go out.
- The schema for the config has the same limits for numbers as the program, so
  an editor shows a wrong one while you type.
- When a window ends a little later than first reported and its stop is told
  again in between, `daifuku events` tells the later reset too. It was missing,
  so the stop seemed to hold on.
- `daifuku group` and `daifuku heavy` find a script by its bare name, so
  `daifuku heavy -- npm test` runs `npm.cmd`.
- `stop-agents` ends with exit code 1 when a terminal it closes is still open,
  and `restore` when a terminal did not open, unless its session runs already.
  Both ended with 0, so a script went on.
- A terminal opens when the path of its shell or of `daifuku.exe` holds a
  semicolon. Windows Terminal cut the command there.
- `daifuku wait` with a label that two terminals share stops and says so, as
  `close` does. It waited for one of the two.
- An empty command in PowerShell opens the shell. It got an option without a
  value.
- When a terminal of one fleet does not show in time, the fleets that open with
  it start none after it, and the answer names them. The late window could be
  taken for a terminal of the next fleet.
- A fleet's key pressed right before a reload no longer does what its place in
  the config stands for afterwards, such as closing every fleet.
- `daifuku doctor` says from any terminal when the daemon runs elevated and the
  config does not ask for it, and names the log folder of the daemon that runs.
- Opening several large fleets at once no longer ends with "did not answer in
  time", and doctor no longer calls a daemon stuck that is still opening them.
- `uninstall` names each settings file it could not take its hooks out of, and
  says to delete them by hand. The agents went on calling a program that was
  gone.
- `uninstall --purge` goes on when a file in one data folder is in use, removes
  the other, and says which one to delete by hand.
- After an install, terminals keep the labels `daifuku label` gave them, and one
  whose account is past its `warn` keeps the warning colour. Both were gone once
  the new daemon had started.
- `daifuku wait` and `daifuku events --follow` go on through an install. They
  ended with "not running" while it replaced the daemon.
- `daifuku events --follow --after` with a number past the latest starts with
  the new daemon's first event. After an install it stayed silent.
- `daifuku status` shows each agent's label, its account when that is one in
  the config, and when the account is past its warning. Only `--json` had them.

## 0.4.9, 2026-12-30

- `install` and `uninstall` change nothing while the daemon is busy with
  another command, such as opening a fleet, and does not stop. They say so and
  to try again. They went on and replaced or removed the program under it.
- `daifuku doctor` calls a busy daemon stuck only after 222 seconds, as long
  as opening the largest fleet may take. It gave up after about 20 seconds and
  told you to end a daemon that was still opening terminals. With `--json` it
  says on standard error that it waits.
- With `--json`, a command that the daemon was too busy to take ends with the
  error code `ipc`, the one a script may try again. It ended with `daemon`.
- An agent whose terminal was closed no longer comes back in the fleet when
  its last report arrives late.
- An account name written twice in the config is refused. The first of the two
  was dropped without a word.
- While the config has a mistake, an agent that finishes still gets its next
  task from the backlog.
- When a step of the install fails, the message names the file and the reason
  in words, without an error number.

## 0.4.8, 2026-12-27

- Starting with a mistake in the config no longer takes the terminals of a
  fleet with `resume`, or spawned into a cell, out of their cells for good:
  they are back in them once the file loads. The fleet's key opened new agents
  over them.
- Without Windows Terminal, install ends with installing that first, and
  `daifuku open` and `spawn` say how to get it.
- Every text on `"elevated": true` says that it takes two installs: the first
  locks the config, the second starts the elevated daemon. A double click that
  did the first no longer ends with "Daifuku is installed", and `daifuku
  doctor` no longer names a logon task that is not there.
- `install` and `uninstall` without administrator rights name the double click
  and Settings first, which ask Windows for them. An account that is no
  administrator itself is told that it needs to be one, and the offer to
  install says so before it starts.
- On a PC without Daifuku, `status` and the other commands say that it is not
  installed. They asked for an administrator terminal or for `daifuku doctor`.
- Where a message names the administrator terminal, it also names Windows
  PowerShell (Admin), which is what Windows 10 calls it.
- With several subagents at work, a question from one of them is no longer
  missed when another one's report comes in first, and a border no longer stays
  on waiting after the answer.
- An agent that was handed a task shows working at once. It showed done until
  its first tool, and `daifuku wait` took that for the end.
- A task heading inside an HTML comment in a backlog is not handed out.
- Uninstall takes only your own part while another user of the PC still has
  Daifuku, and says so. It removed the program for everyone, whose hooks then
  called a missing file. The last one to uninstall removes it.
- What an agent reports while an update runs is no longer lost: the hook waits
  up to five seconds for the new daemon.
- Agent hooks and `daifuku status-line` report only to a daemon that runs
  elevated or as you. Another user signed in to the same PC could take the
  pipe's name before the daemon started, and read folders and questions.
  `doctor` says when someone did.
- `daifuku wait` keeps to its `--timeout` when the daemon hangs, and says
  `exited`, not `closed`, when an agent ended in a terminal of your own that
  is still open.
- Uninstall names each settings file whose status line still calls Daifuku.
- A terminal whose agent reported within a second of its start closes with
  that agent again. Its shell was taken for a second agent.
- A sandboxed program, below medium integrity, can no longer open Daifuku's
  pipes to read, which held up commands for seconds at a time.
- Daifuku now refuses a list where the config needs an object. It read the
  list by position and used it without a word.
- A backlog file that starts with a byte order mark is read from its first
  task on.
- Errors about the config and from the daemon stay on one line, also when a
  name in them holds a line break.
- `daifuku uninstall` over SSH, or in any other session than the desktop where
  Daifuku runs, removes nothing and says where to run it. It left the daemon
  running without its files.
- The assistant skill covers `backlog`, `stop_at`, `daifuku task` and `daifuku
  events`.

## 0.4.7, 2026-12-25

- Signing out of Windows no longer loses the terminals `daifuku restore` and
  a fleet with `resume` open again. Windows does not restart then, so each of
  them counted as closed by hand.
- Opening a fleet with `resume` no longer lets go of a session whose terminal
  did not open, such as one in a folder on a drive that is not there yet. Its
  cell stays empty, the answer says why, and the next `open` tries it again.
  A session whose window is late is not started a second time, also not by
  a daemon that starts in between, and nothing else starts right after it.
- A terminal that closes only after you answered Windows Terminal's question
  is kept for `daifuku restore` like the others its fleet, or `daifuku
  stop-agents`, closed. After five seconds it counted as closed by hand.
- `daifuku stop-agents` right after an update keeps the sessions of idle
  agents and ends what they left running. The new daemon knew an agent's
  process only once its next hook ran. This holds from the update after this
  one on, as the older version saved no processes; `daifuku stop-agents
  --dry-run` shows what would be kept.
- A line in a backlog that starts with inline code in three backticks no
  longer hides every task below it.
- An agent that runs another one in a tool, as with `claude -p` or `codex
  exec`, no longer loses its next task, its state, its label or its place in
  `daifuku restore` to it.
- A window you open while a fleet with a `priority` opens is no longer taken
  for one of its terminals, put into a cell and closed with them.
- `daifuku wait` goes on when the daemon is busy with another command, such
  as opening a fleet, instead of giving up on the agent. `daifuku status`
  waits for a busy daemon, up to half a minute, and then says that it is
  busy, not that you need an administrator terminal.
- `daifuku open` that starts fewer terminals than asked, and `daifuku close`
  that leaves one open, fail and say how many, with `--json` too.
- Updating with a mistake in the config of an elevated daemon keeps its logon
  task and the config's access list, and says where the mistake is. It took
  the task away and let your ordinary programs write the config.
- A terminal whose agent ended stays open while a shell of your own runs in
  another pane or tab of it.
- On a PC with several users, Daifuku no longer runs a config that another
  account may change: that person could choose what it starts as you. It runs
  on the defaults and says why; `daifuku install` makes the config yours.
- An idle terminal that shows an old usage number again no longer lifts a
  `stop_at` stop or a warning, nor repeats its event.
- A daemon that a hook or a command starts from inside `daifuku group` or
  `daifuku heavy` no longer ends with that terminal. Any program that asks
  Windows to leave such a group may now, and then does not end with it.
- When Windows Terminal itself ends, by a fault or an update, the sessions of
  spawned terminals and of a fleet with `resume` are kept for `daifuku
  restore`, and that fleet's key opens them again. For a few seconds after
  such an end the key may answer that this is not known yet.
- Saving the kept terminals or the tasks is tried again when it failed.
- A terminal `daifuku spawn` opened without `--fleet` is opened again from the
  same fleet, and in a cell by that fleet's key.
- Closing a fleet with `resume` keeps its sessions also while the config has a
  mistake.
- `daifuku restore` and a fleet with `resume` leave `--continue`, or a session
  named in the fleet's `command`, out of the line they start. It opened every
  terminal on the newest session, and Codex on a line it does not read.
- `daifuku install`, as `daifuku doctor` tells you to run it, writes the
  daemon again when it is missing or older than the installed program. It said
  it had installed and changed nothing.
- A backlog that moved to another file keeps the tasks handed out from it: one
  that ran went out a second time, and its agent got no other. An agent that
  takes its finished task out of the file is told as idle, not left without a
  word.
- Updating no longer deletes a `ProgramData\Daifuku` folder whose rights were
  changed, with the config in it. It warns before it touches anything, renames
  the folder to `Daifuku-set-aside` and copies your config into the new one,
  unless another account may have written it or it is behind a link. In the `install --dry-run
  --json` plan, `set_aside_folder` takes the place of `replace_folder`.
- `daifuku open` and `close` say when the config file cannot be used and the
  last good config or the defaults are. They named a fleet that is in
  the file as missing, or opened the built-in one without a word.
- A fleet whose `directory` is not there says so when it opens, and `daifuku
  doctor` names the folder. Its terminals still start in your profile.
- Install, the README and the site say that after a sign-in to Windows the
  keys work once `daifuku open` or an agent has started the daemon.
- `daifuku doctor` says what to do when no agent came up in a terminal, such as
  when `claude` is not installed, and uninstall no longer names a command it
  has just removed.

## 0.4.6, 2026-12-24

- Repairs the shared grid of 0.4.5, which left a fleet open alone on half of
  its area. Fleets that go on the same monitor and fill the same area share a
  grid only while they are open, planned for all the terminals of the open
  fleets, and a fleet open alone fills the area again.
  When one of them opens or closes, the others that are open are snapped
  into their new cells, also when `daifuku spawn` or `restore` opens a
  closed fleet with a peer in one of its cells. Fleets open during the update
  stay where they are; the snap hotkey puts them on the new grid.
- A tasks file that does not read is no longer written over, which lost the
  tasks handed out. One whose text is no list of tasks is put aside under its
  name with `.unreadable` after it, and new ones are saved again. One that
  cannot be opened stays as it is until the daemon starts again.
- A backlog that two fleets share is settled once per check, so a task missing
  from one read is not taken for gone.
- `daifuku task` shows a task list of more than 256 KB, which it refused
  before.
- Installing and uninstalling ask a daemon that is busy with another command
  again before they give up on stopping it.
- Account folders written in another case count as the same account, also
  with letters such as ü or é.
- The message about a hotkey bound twice names both places, and the schema
  takes a `priority` in any case, as the config always did.
- The command `daifuku doctor` prints for closing a terminal works as
  written, also for a name with quotes in it.
- Uninstalling calls `ping` by its full path, not whatever carries that name
  in the current folder.

## 0.4.5, 2026-12-09

- `daifuku task`, its `--json` and `daifuku doctor` name task ids a backlog
  gives to more than one task. Only the first of them was ever handed out,
  and nothing said why the others waited.
- A hotkey of shift and a key that types or edits, such as `shift+a` or
  `shift+tab`, is refused: it would take that key from every program.
  Add ctrl, alt or win.
- `daifuku status` says `week not reported yet` (or `5h`) for an account whose
  `stop_at` rule names a window no status line has reported yet. Such a rule
  stops nothing until the number arrives, and its silence no longer reads as
  room to spare. `--json` has it as `usage[].unreported`.
- A new config links its schema from Daifuku's new address. A config that
  still links the old one loads as before.
- Other accounts on the same PC can no longer read the saved state, the
  peers file, the tasks handed out and the usage numbers an elevated daemon
  keeps in `ProgramData\Daifuku`, which name your sessions, your fleets, the
  folders `daifuku spawn` opened and what your accounts used. They took the
  access of that folder, which every user may read. The daemon now writes
  them with an access list of their own that lets in only you, SYSTEM and
  Administrators.
- Fleets that go on the same monitor and fill the same area share one grid
  instead of each filling all of it on top of the others. Each takes its
  cells in the order the fleets are listed, whether the others are open or
  not, so six terminals and four more on a portrait monitor fill it two by
  five. A fleet that goes where the cursor is keeps a grid of its own.
- serde_json is now 1.0.157, which fixes three advisories in how it parses
  JSON, and serde and pin-project-lite move off versions that were yanked.

## 0.4.4, 2026-11-21

- While an agent compacts its conversation, the saved state marks that
  session with `"compacting"` and the trigger its hook sent, `auto` or
  `manual`, so a program reading the file can tell a compaction from other
  work. The mark goes with the main thread's next event, whether that is
  the end of the compaction or anything after it when that end never came.
  Nothing on screen changes: a compaction still shows as working.
- When a compaction never ends and no later event comes, the mark stays
  until the agent's window closes, so a reader should give it a time limit
  of its own.

## 0.4.3, 2026-11-14

- Nothing Daifuku keeps holds a clock time any more. The daemon's log
  lines carry no time, and the log is one `daifukud.log` that starts over
  at 1 MiB, with the six before it kept as `daifukud.1.log` to
  `daifukud.6.log`; the logs earlier versions wrote, a file a day, are
  removed. `install.log` lines carry no time either.
- The saved state and the peers file know a start of Windows by its boot
  id, and the age of a handed out task or an account's numbers by the time
  since that start, so `daifuku status` shows an age only for what was
  reported since Windows last started. The first start after the update
  reads no saved fleet state and takes back only the peers whose terminals
  are still open.
- The times Windows keeps on the files Daifuku writes hold the day and
  nothing finer. After each save the state, peers, usage and task files,
  the logs, `install.log` and the folders they sit in carry the start of
  that day as their created, written, accessed and changed times, and
  reading them back leaves those times as they are.
- When the daemon did not start, `daifuku install` now ends by saying to
  run `daifuku open`, where it used to name a key that only a running
  daemon listens for.
- `daifuku uninstall --purge` no longer warns that the config did not
  read when it read fine. The warning came from the purge deleting the
  config before it was checked; it now shows only for a config that
  really does not read, in the dry run as well.

## 0.4.2, 2026-11-09

- `daifuku install` no longer fails with "could not write daifuku.exe"
  while a terminal Daifuku opened is still open. Each such terminal runs
  a job from the installed `daifuku.exe`, and Windows does not let a
  running program be overwritten, so install now renames the old file
  aside in the same folder and writes the new one. The old file goes at
  the next install or uninstall, once nothing runs from it, or at the
  next restart of Windows.
- A failed `install` or `uninstall` writes its cause as one line to
  `install.log` in the Daifuku logs folder, so a run with no console
  still leaves the reason behind.
- A fleet's or a peer's terminal now closes by itself when its agent ends.
  Before, the shell it ran in stayed at its prompt and the tab stayed open
  with no agent in it. The daemon waits six seconds, and keeps the tab
  while anything the agent started still runs in it, such as a dev server;
  a fleet without a command, which opens a shell, is left alone, as is
  every terminal Daifuku did not open. Nothing closes while Windows signs
  out or shuts down, so `restore` still opens them again.
- `daifuku close --terminal` also ends what the terminal's agent started
  and left running, as `stop-agents` does: by process, after the terminal
  closed, and never a process that shows a window of its own.
- `daifuku status` lists the terminals Daifuku opened under `terminals`,
  says how many run an agent, and names each one that should and does
  not, with why. `daifuku doctor` warns about each, with the command that
  closes it.
- A label now stays with the session it was given to. Before, it stayed
  with the terminal window, so after a resume one label could show on two
  terminals, or name a job the terminal no longer ran. A terminal that
  resumes a labelled session now shows its label, and a peer that moves
  on to another session leaves its label with the one it named.
- `daifuku status` no longer shows a session a terminal has left. When an
  agent started or resumed another session, as `/resume` does, the old
  one stayed with the terminal and could still be the `session_id`
  shown, even with no transcript of its own. The new session now ends
  every other session of the same agent.
- When a terminal held more than one session in the same state, `status`,
  `doctor` and the wait before a terminal closes named the one with the
  lowest id, which could be a session an older version left behind. They
  now name the session that entered that state last.
- Fleet and peer terminals carry the window property `NoTiling` (value 1)
  while the daemon holds them, so a tiling window manager can leave them in
  their cells. The daemon sets it as soon as it finds a new terminal and
  takes it off again when it lets the terminal go or stops. Your own
  terminals never get it.
- `daifuku uninstall --purge` no longer ends with "could not remove" and
  exit code 1 when there is no `C:\ProgramData\Daifuku` folder. Uninstall
  and its dry run leave that folder out when it is not there, as they do
  the user's own data folder.
- A terminal that a fleet or `daifuku spawn` opens while nobody is at the
  desk no longer keeps the screen saver off. Windows starts the saver's
  countdown over when a new window comes up, so peers opened a few minutes
  apart at night kept the screen lit; the daemon now starts the saver when
  it was due, unless a program holds the display on. A focus retry no
  longer counts as input while the saver is due.
- A config file that is only a list, such as `[]`, no longer loads as the
  default config. The config check refuses it, as it does a file that is
  only text or a number.
- A config or backlog that cannot be read says why in the words Windows has
  for it, without the error number after them, in `daifuku status`,
  `doctor`, `task` and `config validate`.
- The rarer errors from Windows leave out the error number too: an agent's
  settings file that install or doctor cannot read or write, an install,
  removal or editor that Windows could not start, and `daifuku group` and
  `heavy` when they cannot start the program or take their turn.
- So do the lines install and uninstall print for a step Windows refused,
  and what `daifuku stop-agents` says of a program it could not end.
- An agent's settings file that is not valid JSON, an empty one included,
  makes install and uninstall say only that, as their dry runs do, without
  the parser's message and position after it.
- A config or backlog saved in another encoding than UTF-8 or UTF-16 names
  the line that is not UTF-8 and says to save the file as UTF-8, instead of
  a byte index.
- Help and usage errors name the command `daifuku`, as it is typed, not
  `daifuku.exe`.
- `daifuku spawn --json` with a monitor or area it does not know exits
  with 2, as the JSON output page says and as it does without `--json`.
  It used to exit with 1.
- `daifuku wait` and `daifuku events --follow` name themselves in the
  command to run from an administrator terminal. `wait` used to name
  `daifuku status`, and `events --follow` left out `--follow`.
- When `daifuku spawn` needs an administrator terminal, the command it says
  to run there keeps the folder, label, fleet and every other argument
  given. It used to say only `daifuku spawn`, which opened the agent in the
  administrator terminal's own folder.
- A config file that does not read as JSON says what is wrong in plain
  words, such as a missing closing brace, a comment, a single backslash or
  text where a number goes, instead of the parser's own terms.
- `hours` in a `stop_at` rule with a `+` in it, such as `+8-18`, no longer
  loads as `8-18`. The config check refuses it, as it does other hours
  that are not two numbers 0 to 24.
- A cell or a window handle with a `+` in it, such as `--cell +3` or
  `0x+10064e`, no longer reads as the number without it.
- `daifuku wait --timeout` and `daifuku events --after` refuse a number
  with a `+` in front, such as `+5`, as they refuse `abc`, instead of
  reading it as 5.
- `daifuku stop-agents` stops every agent at once: it closes every fleet's
  terminals and every spawned one, keeps the session of each for
  `daifuku restore`, which opens it again in its folder and in its cell,
  and ends what the agents started that still runs once their terminals
  closed. A program that shows a window of its own is left running.
  `--dry-run` says what it would do, `--json` prints it as documented in
  the JSON output page.
- The daemon no longer saves over its peers file when it cannot read it at
  start, such as one a later version wrote. It logs a warning, keeps the
  terminals of this run in memory only and leaves the file as it is, so the
  next start still reads the terminals in it for `daifuku restore`. A file
  another program holds for a moment after signing in is read again for up
  to half a second.
- `install --dry-run` and `uninstall --dry-run` list `remove_task` only
  when there is a logon task to remove, this user's own or the one earlier
  installs shared. When Task Scheduler cannot be asked, both are listed.
- Install and uninstall no longer remove the task earlier installs shared
  when it runs for a local user who only shares a name with a domain
  account signed in.
- When `daifuku` and the daemon differ in version and one cannot read what
  the other sent, the message names the version that could not and says to
  run `daifuku install` from the newer `daifuku`, in place of the JSON
  parser's words. The daemon log keeps those for a command it could not
  read.
- A daemon that closes the pipe before it reads a command now gets the
  same "Daifuku stopped before it answered" as one that closes it while it
  answers. Any other failure Windows reports on the pipe says "Daifuku
  could not be reached; try again, and run `daifuku doctor` if it fails
  again" in place of the Windows text and its error number. The `--json`
  error code stays `ipc`.
- The command to run again from an administrator terminal keeps a fleet
  name or label with `$` or a backtick as it is. It used to put them in
  double quotes, where PowerShell reads a variable or an escape.
- A border colour with a `+` in it, such as `#+f+0+0`, no longer loads.
  The config check refuses it, as the schema always did.
- While the daemon runs with the user's own rights, install lets the user
  who installs write `C:\ProgramData\Daifuku\daifuku.json`, though not
  delete it or change who may, and no other user. `daifuku config` then
  opens the editor without asking Windows for permission. A config that
  sets `"elevated": true` stays writable by administrators only.
- A config the user could write that sets `"elevated": true` is only locked
  to administrators by the install that finds it, which writes no logon
  task and starts no daemon. Check it with `daifuku config`, then run
  `daifuku install` again, which registers the elevated daemon.
- `daifuku uninstall` without `--purge` takes the user's write off the
  config it keeps. The next install still treats the file as one the user
  could write.
- `daifuku status` lists, for each agent, the folder its session works in
  and, while it waits, the text of its last notification (what it asks
  permission for). `daifuku status --json` also gives the tool it ran last
  and its transcript file, so a coordinating agent can see what each peer
  is doing without reading its terminal. These are `cwd`, `last_message`,
  `last_tool` and `transcript_path`, each left out until a hook of the
  session names it.
- Install and uninstall no longer take a logon task for gone when Task
  Scheduler could not be asked, as with its service stopped. They stop
  with "could not remove the logon task" and the reason, as for a task
  that could not be deleted. When Task Scheduler cannot be asked about the
  task earlier installs shared, `\Daifuku\Daemon`, they report it as left,
  with the reason, rather than pass over it.
- `daifuku events` lists what the daemon noticed since it started: an
  account that reached its `stop_at`, a window that started over or whose
  stop rose so it may take more, and an agent in a fleet terminal that
  finished its turn holding no task while its backlog has one for it.
  `--follow` prints each new one as it comes, one JSON object per line
  with `--json`, and `--after` picks up from an event's number.
- A fleet's `backlog` names a markdown file of tasks, and its Claude Code
  agents work through it: when an agent's main thread stops and it holds
  no task, Daifuku hands it the next open one, and the agent goes on with
  it instead of stopping. A task stays with its session, or with its
  terminal once that session ended there, until the file marks it done or
  closed.
  An account's `stop_at` rules say how much of each limit its agents may
  use before no more tasks go out, by window, day, hour, or the minutes
  before a reset. `daifuku task` lists each backlog's open tasks, who has
  which and what goes out next, and `daifuku task release <id>` takes one
  back, though not an id that two fleets' backlogs have out at once.
  Claude Code's `Stop` hook now waits for the daemon so that it can
  hand over a task: run `daifuku install` again to update it.
- A task whose terminal is gone stays with its session alone, also when
  the daemon only finds the terminal gone on its regular check or after a
  restart. A new window that Windows gave the old terminal's handle no
  longer counts as holding the task, and `daifuku task` no longer names
  the closed terminal as its holder.
- A fleet can sign its agents in to an account other than the one in your
  profile: `accounts` names each by a name of your own, with the folder
  Claude Code takes from `CLAUDE_CONFIG_DIR`, the one Codex takes from
  `CODEX_HOME`, or both, and a fleet's `account` picks one. Its terminals
  start with those variables set, as do the ones `restore` and `spawn`
  open for it, so one config runs fleets on two accounts side by side. A
  fleet naming an account that is not there, a name or a folder two
  accounts share in any case, or a folder that is not a full path makes
  the config invalid.
- `daifuku spawn` without `--fleet` takes the fleet of the terminal it runs
  in, and with it that fleet's account, so a peer an agent opens signs in
  where the agent did. Outside a fleet it still takes the first one.
- `daifuku install` adds the hooks to each account's folders too, once the
  agent has made them, and `uninstall` removes them. `daifuku doctor`
  checks them, and says when an agent has not signed in to an account yet;
  install says so too, so it can be run again once the agent has.
- A fleet with `resume` keeps each of its terminals with the last session
  its agent reported from inside it, as `spawn` keeps a peer. Opening the fleet
  first opens again every terminal it had when Windows last stopped or
  when it was closed, each in its own cell resuming its session, and then
  starts the cells left afresh, so a lead, its crew and a fleet on another
  account come back as they were on one key. It needs a `command`.
- `daifuku status-line`, set as Claude Code's status line, reports how much
  of its 5-hour and weekly limits the agent's account has used and shows
  it as one line; `--quiet` only reports, for a status line of your own.
  `daifuku status` then lists each account's use, reset times, pace and
  how old the numbers are, and an account's `warn` turns the borders of its
  working and done terminals the new `warning` colour once either window
  reaches that share, until it resets.
- A backlog read with no task in it, as when an agent or an editor is
  writing it anew, no longer takes back the tasks handed out from it. The
  terminal holding one could get a second task at its next stop, and a
  task its agent had not marked yet could go out again.
- A fleet whose gaps leave its terminals no room keeps every terminal
  inside its area, with narrower gaps. Its last terminals were placed past
  the edge of the area, on another monitor or off the screen.
- `daifuku open`, `spawn`, `restore` and `demo` leave the window in front
  where it was, so a script that runs them no longer pulls a terminal to the
  front. A fleet's key still brings its first terminal to the front, and
  `next` its agent's. When a Windows Terminal window is in front, the new
  terminal still takes it: Windows Terminal runs all its windows on one
  thread, which gives each new one the front however it was started.

## 0.4.1, 2026-10-22

- The ordinary install writes no logon task, and one an earlier version
  wrote for an ordinary daemon is removed. The daemon starts on demand
  instead: the first `daifuku` command or agent hook of a session that
  finds none listening starts `daifukud` and asks again. Until then the
  hotkeys do nothing, so after signing in they work once an agent has
  started or a command has run. `daifuku status` and `daifuku stop` never
  start it. A logon task is written only when the config sets
  `"elevated": true`, which needs a start at sign-in to run elevated without
  a prompt.
- The daemon started on demand runs with the user's own rights, also when
  the command that starts it runs as administrator, as install does. It
  keeps none of that command's handles, so an agent that reads a hook's
  output is not left waiting, and it starts in its own folder with the
  user's environment, without the agents' variables.
- While install or uninstall changes the binaries, no hook starts the
  daemon from the old ones.
- `daifuku doctor` checks for a logon task only when the config asks for an
  elevated daemon. When an ordinary one is not running, it says to run
  `daifuku reload`, which starts it.

## 0.4.0, 2026-10-21

- The daemon runs with the user's own rights by default. The logon task
  asks for highest privileges only when the config sets `"elevated": true`,
  a new top-level key that `daifuku install` reads when it registers the
  task; change it, then run install again.
- `admin` defaults to `false`: a fleet that does not name the key now
  opens its terminals with the user's own rights, where it opened them as
  administrator before. A fleet with `"admin": true` needs
  `"elevated": true` in `daifuku.json`; without it, a daemon refuses to
  open or `spawn` from that fleet, with a message that names both ways
  out, and install and `daifuku doctor` name such fleets too. To keep
  administrator fleets after updating, set `"admin": true` on them and
  `"elevated": true` at the top, then run install again.
- A daemon with the user's own rights answers the user's own terminals: its
  control pipe lets in the signed-in user by their SID at medium integrity,
  and nobody else but SYSTEM and Administrators. The command line checks
  that the daemon it reaches runs elevated or as the same user before it
  sends anything. `daifuku status` from an ordinary terminal shows fleets,
  agents and hotkeys of such a daemon; against an elevated one it still
  prints the local status.
- Such a daemon keeps its saved state, peers and logs in
  `%LocalAppData%\Daifuku`; an elevated one keeps them in
  `C:\ProgramData\Daifuku` as before and never reads the other folder, so
  state is not carried across a switch. `daifuku uninstall --purge` removes
  both.
- `daifuku doctor` checks that administrator fleets have an elevated daemon
  and that the daemon runs with the rights the config asks for, and reads
  the logs of the daemon the config describes.

## 0.3.0, 2026-10-20

- `daifuku spawn --cell` puts the terminal in a cell of its fleet's grid,
  the first free one, or with `--cell 2` that one while it is free, and
  makes it one of the fleet's terminals: `snap` puts it back there,
  `close <fleet>` and the close key close it, it is numbered as that cell,
  `{n}` included, and `status` calls it by the fleet's name and number
  until it has a label. It stays one of them when the daemon restarts,
  however long the daemon was stopped. A lead on the left half can fill a
  crew of three on the right half one task at a time. The answer names the
  `fleet` and `cell`; with every cell taken it fails and opens nothing.
- `daifuku restore` puts such a terminal back in its cell. When every cell
  has a terminal in it by then, as after the fleet was opened afresh, it
  opens the terminal beside the fleet instead.
- Terminals closed with their fleet, by `daifuku close` or the close key,
  are kept for `daifuku restore` when their agent reported a session, as
  ones open when Windows stopped are. One closed by hand, or with
  `close --terminal`, is not.
- `daifuku close --terminal <window or label>` closes one terminal Daifuku
  knows, a fleet's, a peer or one an agent reports from, and nothing else.
  A label is looked for first, so one such as `2` names its terminal; a
  label two terminals share is refused with both windows named. When the
  terminal is still open after the wait, as when Windows Terminal asks
  whether to close its tabs, it fails.
- A resumed session goes right after the agent's program, in the statement
  that starts it: a command that sets a variable or changes folder first
  keeps those as they are, `npx @anthropic-ai/claude-code` resumes after
  the package, and Codex resumes as `codex resume <id>`. A command with no
  agent in it gets `--resume <id>` at its end, as before.
- `daifuku spawn` looks for the folder of a terminal without administrator
  rights as the user, as fleets do, so a `subst` or mapped drive of the
  user's works there too.

## 0.2.0, 2026-10-17

- A fleet can fill part of its monitor with the new `area` key: `"left"`,
  `"right"`, `"top"` or `"bottom"` for a half, or
  `{ "x": 0.5, "y": 0, "width": 0.5, "height": 1 }` for any rectangle in
  fractions of the monitor. The default, `"full"`, is the whole monitor as
  before. Snapping, following a monitor change and the demo keep to it.
- A fleet can open others with it: `"with": ["crew"]` opens or brings back
  the fleet `crew` whenever this one opens, first, so the one asked for opens
  last and asks for the focus.
- `daifuku spawn` opens one agent terminal on its own: `--dir` is the folder
  it works in, this one when left out, `--label` its title, `--resume` a
  session to resume, and `--fleet` the fleet whose command, profile and
  administrator setting it takes, the first one by default. `--monitor` and
  `--area` place it. `daifuku status` lists these terminals under `peers`.
- The daemon keeps the terminals `daifuku spawn` opened in
  `ProgramData\Daifuku\peers-<SID>.json`, with the last session each one ran.
  After Windows restarts, `daifuku restore` opens the ones that were open
  when it stopped again, each resuming its session in its own folder, and
  never a session that runs already; `--dry-run` lists them and `--forget`
  drops them. A peer closed by hand leaves the file at once, and older peers
  expire with the next restart. A peer takes a session only from a hook that
  ran inside its own terminal.
- `daifuku status --json` gives each agent a `label`, its `fleet` and the
  `session_id` its state comes from, and each peer its last `session_id`.
  A fleet's terminals are called by the fleet's name and their number,
  `agents 2`, until `daifuku label <window> <label>` names them.
- `daifuku wait <window or label>` waits until the agent's next turn ends,
  or with `--until stopped`, `done`, `waiting` or `failed` for that state,
  and says which state it reached, `exited` when the agent ended and its
  terminal stayed; `--timeout` gives up after so many seconds with the new
  error code `timeout`.
- A border goes when its agent's process ends, even when the terminal stays
  open, as a Windows Terminal tab does when its shell is killed. The hook
  names the agent's process, and the daemon forgets the sessions it reported
  once it ends.
- The saved state is kept per user, in `state-<SID>.json` beside the old
  `state.json`, which is read once when a user's own file is missing.
- `daifuku group [--priority idle|below-normal|normal] -- <program>` runs a
  program in a job object of its own: everything it starts runs at that
  priority and cannot raise it, and ends when the program does or its
  terminal closes. Ctrl+C reaches the program, not the group.
- `daifuku heavy -- <program>` does the same at idle priority and one at a
  time with every other heavy job in the session, so two builds never run
  side by side. A heavy job started inside one has its turn already.
- When a grouped terminal closes, the group gives its program up to four
  seconds to shut down, so an agent's last hooks run.
- The fleet key `priority` and `daifuku spawn --priority` run each terminal's
  shell inside `daifuku group`, so an agent's whole tree runs at that
  priority and nothing it started outlives its terminal.
- Terminals start in the environment Windows builds for the user, with
  `PATH` as last saved, and without any `CLAUDE` variable, so an agent that
  starts another does not hand it its own session.
- A config that uses `area`, `with` or `priority` does not load in 0.1.3 or
  earlier, which keeps its last good config or the defaults instead.

## 0.1.3, 2026-10-10

- `daifuku status` works from a terminal that is not elevated. It leaves
  the daemon's pipe alone there and says whether Daifuku is installed and
  which version, whether the daemon process runs, whether the logon task is
  there, and where the config is and whether it loads, and that fleets,
  agents and hotkeys need an administrator terminal. With `--json` that is
  one document with `"result": "local_status"` and
  `"live_state": "needs_administrator_terminal"`; without, one line. It
  exits 0 instead of failing with `not_elevated`. The daemon still answers
  only elevated processes.
- Daifuku shows up in Settings > Apps > Installed apps, and its Uninstall
  button removes it: Windows asks for permission, and a window says what was
  removed and closes by itself after half a minute. `daifuku uninstall`
  still does the same from an administrator terminal, and the dry runs list
  the entry. Uninstall refuses to run as another account than the one signed
  in, as install does, and deletes its own `daifuku.exe` once it has exited.
- Each user gets a logon task of their own, `\Daifuku\Daemon-<SID>`, so one
  user's install no longer takes over another's autostart. Install and
  uninstall remove the one task earlier installs shared, `\Daifuku\Daemon`,
  when it runs for that user; another user's stays theirs until they install
  again.
- Fleets and agent states survive a daemon restart. The daemon saves them to
  `ProgramData\Daifuku\state.json` and takes them back after an install or a
  restart on error, within the same start of Windows, checking every window
  again.
- A window with several tabs waits since the tab still waiting, and a second
  tab that asks chimes too.
- A clock set back no longer makes the daemon take every later event as late:
  hook events carry the interrupt time.
- Install and uninstall change Claude Code's and Codex's settings only with
  the signed-in user's own rights, and say how to go on when there is no
  desktop shell to borrow them from.
- Windows PowerShell gets `-ExecutionPolicy RemoteSigned` only when the
  policy in the registry would refuse a local script, so a policy you or
  your organisation set is kept.
- `daifuku doctor` waits about twenty seconds for a busy daemon and reports
  one that stays busy, with how to restart it. The restart hint ends only
  this session's daemon.
- The daemon's elevated check fails when another process holds its control
  pipe.
- The schema takes every monitor word the config loader takes, in any case.
- Double-clicking `daifuku.exe` installs it: it says what install does,
  waits for Enter, and asks Windows for permission. Run from a terminal
  with no arguments, it prints the help as before. Run from inside the zip,
  it says to extract the zip first.
- Install adds `C:\Program Files\Daifuku` to the machine `PATH`, so
  `daifuku` works by name in a new terminal; uninstall removes exactly that
  entry, and `daifuku doctor` checks it.
- `daifuku config` opens the config file in your editor for `.json` files,
  asking Windows for permission from an ordinary terminal.
  `daifuku config --path` prints where it is, as `daifuku config` did.
- The release zips have fixed names, `daifuku-windows-x64.zip` and
  `daifuku-windows-arm64.zip`, so the link to the latest download never
  changes.
- Every command that reports state or acts takes `--json`: one JSON document
  on standard output, an error as an `error` object with a `code` and a
  `message`, and a non-zero exit code. `docs/json-output.md` lists each shape
  and code. `daifuku status --json` keeps its shape; its errors take the new
  one.
- A daemon command from a terminal that is not elevated names the command
  to run in an administrator terminal, `--json` and fleet name included.
- `daifuku config validate [file]` checks a config file the way the daemon
  reads it, from any terminal, with `--json` too, and changes nothing.
- `daifuku install --dry-run` and `daifuku uninstall --dry-run` print every
  file, folder, `PATH` entry, task and hook the real command would change,
  and change nothing; with `--json` too. The real commands run the same plan.
- Each release has one file to download, `daifuku.exe` (`daifuku-arm64.exe`
  on ARM), with the daemon inside it: double-click it and it installs, no
  zip to extract. Install writes out the daemon it carries and copies itself
  to Program Files as `daifuku.exe`, whatever the download was called. The
  zips stay, with the two programs as files.

## 0.1.2, 2026-10-02

- Ctrl+Alt+F4, `close` in `hotkeys`, closes the terminals of every open
  fleet, the demo's too, and `daifuku close --all` does the same. Neither
  asks: agents still working end with their terminals. Only a window with
  several tabs may stay open, as Windows Terminal asks about those first, and
  it stays in its fleet. With no fleet open, the key beeps. F4 because Alt+F4
  closes one window, and Ctrl+Alt with a letter would block a character
  typed with AltGr on German, Swiss and French keyboards. A config that
  already gives Ctrl+Alt+F4 to a fleet is invalid until `close` gets another
  key or `null`.
- A question from one of Claude Code's subagents keeps its window waiting
  while the main thread or other subagents go on working; it clears when
  that subagent goes on, stops, or you type a new prompt. Daifuku now also
  hooks `SubagentStop`.
- Codex hooks work on Windows. Codex runs a hook's command line in
  PowerShell, which read the quoted path as a string and never started
  Daifuku; the line now starts with PowerShell's `&`. Codex also no longer
  warns at every session start about Daifuku's `SessionEnd` and `Interrupt`
  hooks: they ask for 3 seconds at most, and `SessionEnd` no longer for
  `async`. `daifuku install` updates hooks written before, and Codex asks to
  trust them again in `/hooks`.
- The next key moves on down the queue only when pressed again from the
  terminal it just brought up, while that agent still waits. From a waiting
  terminal that was in front anyway, such as the last one the demo opened,
  or one whose agent had been approved and then failed, it used to skip the
  agents that had waited longest, as far as a failed one Enter cannot approve.
- A second zip for Windows on ARM, built and checked in every release.
- A pre-release tag, such as v0.2.0-rc.1, is published as a pre-release, so
  the link to the latest release never leads to one, and build provenance
  is attested only for a release run on its own tag.
- `{n}` works in a fleet's `directory` as it does in its `command`, so each
  agent can start in a folder of its own, such as its own git worktree.
- A terminal reopened in a fleet goes back into its own cell with its own
  number; before, it took the last number and moved the others.
- A fleet whose opening fails part way keeps the terminals it had and the
  ones it started, instead of forgetting them.
- A fleet on the `cursor` monitor stays on that monitor when it is snapped,
  and goes back to it when it was unplugged and returns. Snap also lets go
  of terminals past a lowered `count`, as opening does.
- After a monitor change, only the fleets whose cells it moved, or whose
  monitor's scale it changed, go back into their grid, and terminals you
  minimised or maximised stay that way.
- Opening a fleet fails when Windows Terminal shows no terminal for it in
  time, so its key beeps and `daifuku open` exits 1. Only a new terminal as
  elevated as the fleet's is taken into it, and the message says to close
  any that show up late, as they are not part of the fleet.
- `daifuku close` with a fleet name the config does not know, or with no
  fleets in the config, fails as `open` does. It counts only the terminals
  that went; one that Windows Terminal keeps open, to ask about closing its
  tabs, stays in the fleet.
- A fleet whose terminals were all closed by hand is no longer listed as
  open.
- An `"admin": false` fleet finds its folder on a mapped or `subst` drive.
- A command that waits more than 30 seconds behind a long one, such as a
  fleet a hotkey opens, is withdrawn and says nothing was done, instead of
  running later; a slow `daifuku open` gets its real result instead of "did
  not answer in time".
- `daifuku demo` says so when a fleet in the config is called `demo` or
  daifuku.exe is missing next to the daemon, and works from a folder with
  an apostrophe in its path. A demo agent stopped with Ctrl+C ends its
  session, so its border goes.
- `daifuku status` and `daifuku reload` say the defaults are in use when the
  daemon started with an invalid config.
- The config is read again after a save the daemon could not read at once.
- `daifuku status` times a window right after a tab moves out of it.
- The limit of 512 tracked agent sessions counts sessions, so one window can
  no longer add them without end. The daemon also ignores a report whose
  session or subagent id is longer than 128 bytes, and keeps at most 32
  threads of one session waiting, so made-up reports cannot make it grow
  without end.
- A terminal that stopped responding no longer holds up the daemon: it is
  moved later and skipped when focusing.
- The installer replaces a `ProgramData\Daifuku` folder that is not locked
  to administrators, config and all, never follows a link there, finds
  ProgramData without the environment, and registers the logon task from
  inside that locked folder.
- The hook pipe lets the signed-in user write, not listen, and no one else:
  while the daemon runs, no other process can add a server to it. Clients
  connect for identification only, and a report sent just before the daemon
  was ready is no longer lost.
- A client that connects to a pipe and stays silent, or never reads its
  reply, is cut off after a deadline, so one connection holds a pipe only
  briefly; a hook gives up on a pipe that does not take its line in time;
  `daifuku stop` always gets its reply.
- Daemon commands from a normal terminal say they need an administrator one,
  instead of "Access is denied".
- A command whose reply the daemon cut short by exiting fails with "Daifuku
  stopped before it answered", where `status --json` printed nothing or part
  of a reply and exited 0.
- `daifuku status --json` exits 1 when the daemon answers with an error,
  and writes characters past ASCII as `\u` escapes, so a PowerShell script
  reads titles intact.
- Hooks that fire while every pipe instance is taken get through: one that
  loses the race for a freed instance waits for the next one, within its
  short deadline, instead of dropping its report.
- daifukud started without administrator rights logs that it must run
  elevated, and how to start it, instead of blaming another daifukud.
- Bringing a terminal to the front no longer taps Alt, which opened the
  menu bar of the window still in front, could latch Sticky Keys, and let
  go of an Alt still held from the hotkey.
- An `"admin": false` fleet whose command line is longer than the 1024
  characters Windows takes for a terminal without administrator rights, as
  a `command` of about 250 characters makes it, is refused with a message
  that names the limit. With the Secondary Logon service (seclogon)
  disabled, an `"admin": false` fleet says that it needs this service.
- The config and the agents' settings files are read when saved with a byte
  order mark.
- The installer points Daifuku's hooks at the installed `daifuku.exe` when
  they call another copy, replaces a settings file whole instead of
  rewriting it in place, and edits it only when it really is in your
  profile, not behind a link out of it.
- The installer edits Claude Code's and Codex's settings with your own
  rights, borrowed from the desktop shell, not an administrator's; with no
  desktop shell, as on a build server, it edits them with its own. It
  refuses to run when the terminal belongs to another account than the
  desktop, and names Windows Administrator protection, which Daifuku does
  not support, as one cause.
- Uninstall removes only hooks that run a program called `daifuku.exe`, and
  keeps the empty hook groups and lists you had.
- `daifuku uninstall` says what it could not remove from Program Files
  instead of calling the folder removed. A running copy it cannot move to
  the temp folder is renamed next to the folder and deleted at the next
  restart.
- The logon task starts the daemon at normal priority. Task Scheduler's
  default, below normal, passed on to administrator fleets and everything
  run in them. Install again to update the task.
- `daifuku doctor` no longer sends you to `daifuku install` for a settings
  file install leaves alone, one behind a link out of your profile or one
  that is not valid JSON, and says what to do instead.
- With `CLAUDE_CONFIG_DIR` or `CODEX_HOME` set, install says the agent
  reads another file, which it does not write, and doctor checks the hooks
  in that file instead of reporting the default one as fine.
- The installer's last line names the key your config binds to the first
  fleet, or `daifuku open` when it has none, and with `--no-start` says it
  applies after your next sign-in. The help for `--no-start` says that it
  stops a running daemon.
- Errors from Task Scheduler keep their accents on non-English Windows.
- Windows Terminal counts only when the system installed it from a signed
  source, and a `;` in a fleet's folder no longer splits the command.
- A border stays above its terminal when the terminal is brought to the
  front, and no longer flashes over other windows while it moves.
- A border can no longer be left on screen when its drawing failed, or when
  a config reload or display change came just as its terminal closed or
  was minimised, and a frame whose terminal has gone no longer floats over
  every window when another one comes to the front.
- A border is drawn again at once after a graphics driver update or GPU
  reset, and one that could not be drawn, its brush or its window included,
  is tried again on the next pass.
- Borders follow a contrast theme switched or edited while high contrast
  stays on.
- The waiting border stops breathing while the session is locked, a screen
  saver is up or another account is switched to.
- An agent that resumes by itself after a rate limit shows as working again.
- A Claude Code turn you interrupt, with Esc or by saying no at a
  permission prompt, shows done once Claude Code reports its prompt idle,
  about a minute later. It used to stay working or waiting until the next
  prompt.
- A compaction in the middle of a turn keeps the agent working; it showed
  done until the next tool call. A `/compact` you run ends done. Daifuku now
  also hooks `PostCompact`; run `daifuku install` again to add it.
- A question Codex asks with its `request_user_input` tool shows as waiting;
  it showed as working.
- A background session asking for input while Claude Code's agent view is
  open no longer turns that terminal yellow; nothing cleared it once
  answered.
- A hook reads an event of any size. A tool event over 1 MiB, such as one
  for a large file edit, used to be dropped, so an approved edit could keep
  showing waiting.
- Hooks stamp the time they start, and the daemon drops an event that
  arrives after a newer one of its session, so a late tool hook cannot leave
  a finished agent looking busy.
- Idle, the daemon costs next to nothing: it listens for window moves only
  while an agent session is open and borders are on, a waiting border's
  pulse only recolours the frames it has, spare borders give their bitmaps
  back, and a border already in place is not restacked.
- The waiting border breathes down to 70 % instead of 45 %, so its contrast
  holds, and in high contrast it does not breathe and every state keeps its
  own width.
- A maximised terminal gets no border, which used to spill onto the taskbar
  or the next monitor; borders repaint when display scaling changes.
- A fleet command with double quotes in it runs as written: Windows
  Terminal used to hand it to PowerShell with its quotes broken.
- `border.offset` must be -64 to 64 and the gaps at most 1000.
- At a `border.width` of 1, or 0, which draws as 1, the states are 1, 2, 3
  and 4 pixels wide, in high contrast too; done, working and failed were
  all 1.
- A fleet `monitor` that is neither a keyword nor a device name such as
  `\\.\DISPLAY2` is an error, which `daifuku status` and `doctor` show,
  instead of opening the fleet on the primary monitor. A config with such a
  typo is no longer used, so check `daifuku doctor` after updating. The
  schema flags it in editors.
- `border.colours` with only some states set keeps the palette's colours
  for the others: with `"palette": "colorblind"` they stay Okabe-Ito instead
  of turning Catppuccin.
- `daifuku doctor` also checks that the hooks call the installed copy, that
  the daemon runs the same version, and that the config can be read, and it
  says where the logs are.
- A command sent while the daemon is busy with another one, such as opening
  a fleet, says Daifuku is busy instead of not running or a raw Windows
  error, and `daifuku doctor` calls such a daemon busy instead of telling you
  to restart it.
- `daifuku doctor` no longer reports a hotkey as refused because a fleet is
  called `refused`.
- `daifuku status` lists the agent that needs you first, its title before
  its window handle.
- A config saved as UTF-16, as Windows PowerShell's `>` writes it, is read.
- A hotkey that did nothing beeps, and the reason is in the log: a fleet
  that could not open, the next key with no agent waiting or failed, the
  snap key with no fleet open.
- Without PowerShell 7, fleets start Windows PowerShell with
  `-ExecutionPolicy RemoteSigned`, so a `claude` installed with npm runs;
  Windows Terminal Canary is found as well.
- `daifuku hook` is hidden from the help, and counts of one read "1 terminal".

## 0.1.1, 2026-09-30

- The daemon reloads the config by itself within two seconds of a save.
- When a monitor is plugged in, unplugged or changes resolution, open fleets
  move back into the grid of the monitor they belong on.
- `daifuku status` shows how long each agent has been in its state.
- The release checks wait for the windowless daemon before reading its
  version; the first 0.1.0 run failed there, the code was fine.

## 0.1.0, 2026-09-30

The first release.

- One hotkey opens a fleet of Windows Terminal windows in a grid on a chosen
  monitor, placed by their visible edge so the gaps are exact.
- Each terminal's border shows its agent's state: working, waiting for you,
  done or failed, each at its own width as well as in its own colour.
- Claude Code and Codex report through hooks that find their own terminal
  window; `daifuku install` adds them and keeps every hook already there.
- Ctrl+Alt+N jumps to the agent that has waited longest, Ctrl+Alt+Backspace
  puts every terminal back in its cell.
- A colour-blind palette, high contrast colours, a pulse that stops when
  Windows shows no animations, and an optional chime.
- `daifuku demo` opens six scripted agents to try it without a real one.
- The daemon runs elevated; its binaries, config and command pipe are locked
  to administrators.
