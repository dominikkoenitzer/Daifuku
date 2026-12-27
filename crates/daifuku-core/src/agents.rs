//! Adding Daifuku's hooks to an agent's settings, and taking them out again,
//! without touching anything else in the file.
//!
//! Two agents, one file format: Claude Code's `~/.claude/settings.json` and
//! Codex's `~/.codex/hooks.json` both keep hooks as
//! `hooks.<Event>[] = { matcher?, hooks: [ { type: "command", ... } ] }`.
//! They differ in the event names and in how a command is written: Claude
//! Code takes a program and its arguments, Codex one command line.
//!
//! The file is the user's. Other hooks stay exactly where they are, keys keep
//! their order, and installing twice changes nothing the second time. A
//! Daifuku hook is recognised by running a program called exactly
//! `daifuku.exe` with `hook`, so an uninstall removes exactly those, and an
//! install that finds them calling another copy rewrites only their path.

use serde_json::{Map, Value, json};

/// One agent's hook dialect.
pub struct Agent {
    /// For messages: `Claude Code`, `Codex`.
    pub name: &'static str,
    /// The events that move an agent between states. Anything else would only
    /// cost a process start per event for nothing.
    pub events: &'static [&'static str],
    style: Style,
}

enum Style {
    /// `"command": "<exe>", "args": ["hook"]`.
    ProgramAndArgs,
    /// `"command": "& \"<exe>\" hook"`: one command line, which Codex runs
    /// in PowerShell on Windows. PowerShell reads a quoted path as a string,
    /// not a program, so it needs the call operator `&` in front.
    CommandLine,
}

/// The command line Codex runs for Daifuku's hook.
fn command_line(exe: &str) -> String {
    format!("& \"{exe}\" hook")
}

/// Claude Code, `~/.claude/settings.json`.
pub const CLAUDE: Agent = Agent {
    name: "Claude Code",
    events: &[
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PermissionRequest",
        "PermissionDenied",
        "Notification",
        "Elicitation",
        "ElicitationResult",
        "SubagentStart",
        "SubagentStop",
        "PreCompact",
        "PostCompact",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ],
    style: Style::ProgramAndArgs,
};

/// Codex, `~/.codex/hooks.json`.
pub const CODEX: Agent = Agent {
    name: "Codex",
    events: &[
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "SubagentStart",
        "PreCompact",
        "PostCompact",
        "Stop",
        "Interrupt",
        "SessionEnd",
    ],
    style: Style::CommandLine,
};

/// The longest Codex lets a `SessionEnd` or `Interrupt` hook run, in seconds.
const CODEX_SHORT_TIMEOUT: u64 = 3;

/// Brings a Codex hook on `event` within what Codex allows there, which it
/// otherwise warns about at every session start: at most
/// [`CODEX_SHORT_TIMEOUT`] on `SessionEnd` and `Interrupt`, and no `async` on
/// `SessionEnd`, which Codex always runs in the foreground. A shorter
/// timeout stays. Says whether anything changed.
fn fit_codex_limits(event: &str, hook: &mut Value) -> bool {
    let Some(hook) = hook.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    let too_long = hook
        .get("timeout")
        .and_then(Value::as_u64)
        .is_some_and(|t| t > CODEX_SHORT_TIMEOUT);
    if matches!(event, "SessionEnd" | "Interrupt") && too_long {
        hook.insert("timeout".to_owned(), json!(CODEX_SHORT_TIMEOUT));
        changed = true;
    }
    if event == "SessionEnd" && hook.get("async") == Some(&Value::Bool(true)) {
        hook.shift_remove("async");
        changed = true;
    }
    changed
}

/// The shortest a Claude Code `Stop` hook that asks may run, in seconds:
/// enough for the five it waits for the daemon's answer.
const ASK_TIMEOUT: u64 = 10;

/// Makes a Claude Code `Stop` hook as an earlier install wrote it, in the
/// background with `hook` alone, wait for the agent and ask for its next
/// task: only a hook the agent waits for can keep it going. A timeout below
/// [`ASK_TIMEOUT`] is raised to it, so the answer is not cut off. One whose
/// arguments the user changed stays. Says whether anything changed.
fn fit_claude_stop(event: &str, hook: &mut Value) -> bool {
    let Some(hook) = hook.as_object_mut() else {
        return false;
    };
    if event != "Stop" || hook.get("args") != Some(&json!(["hook"])) {
        return false;
    }
    hook.insert("args".to_owned(), json!(["hook", "--ask"]));
    hook.shift_remove("async");
    let too_short = hook
        .get("timeout")
        .and_then(Value::as_u64)
        .is_some_and(|t| t < ASK_TIMEOUT);
    if too_short {
        hook.insert("timeout".to_owned(), json!(ASK_TIMEOUT));
    }
    true
}

impl Agent {
    fn entry(&self, event: &str, exe: &str) -> Value {
        match self.style {
            Style::ProgramAndArgs => {
                let mut entry = json!({
                    "type": "command",
                    "command": exe,
                    "args": ["hook"],
                    "async": true,
                    "timeout": 10
                });
                fit_claude_stop(event, &mut entry);
                entry
            }
            Style::CommandLine => {
                let mut entry = json!({
                    "type": "command",
                    "command": command_line(exe),
                    "async": true,
                    "timeout": 10
                });
                fit_codex_limits(event, &mut entry);
                entry
            }
        }
    }

    /// Adds a Daifuku hook for every event in [`Agent::events`], calling
    /// `exe`. Returns how many events gained one; zero means the file already
    /// had them all.
    ///
    /// The hook runs `async`, so the agent never waits for it, with a short
    /// timeout for the case where something does go wrong. Claude Code's
    /// `Stop` hook is the one it waits for, as that hook can hand the agent
    /// its next task from a fleet's backlog. Codex runs
    /// `SessionEnd` hooks in the foreground whatever they say, and gives
    /// them and `Interrupt` ones three seconds at most, so its hooks there
    /// ask for just that.
    ///
    /// # Errors
    ///
    /// When `settings` is not a JSON object, or its `hooks` is not one.
    pub fn add_hooks(&self, settings: &mut Value, exe: &str) -> Result<usize, String> {
        let root = settings
            .as_object_mut()
            .ok_or("the settings file is not a JSON object")?;
        let hooks = root
            .entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()));
        let hooks = hooks
            .as_object_mut()
            .ok_or("`hooks` in the settings file is not an object")?;
        let mut added = 0;
        for &event in self.events {
            let groups = hooks
                .entry(event)
                .or_insert_with(|| Value::Array(Vec::new()));
            let Some(groups) = groups.as_array_mut() else {
                return Err(format!(
                    "`hooks.{event}` in the settings file is not a list"
                ));
            };
            let present = groups.iter().any(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hs| hs.iter().any(is_ours))
            });
            if present {
                continue;
            }
            groups.push(json!({ "hooks": [self.entry(event, exe)] }));
            added += 1;
        }
        Ok(added)
    }
}

/// Whether `hook` runs `daifuku.exe hook`, as a program with its arguments
/// or as one command line with the program quoted.
fn is_ours(hook: &Value) -> bool {
    style_of_ours(hook).is_some()
}

/// How `hook` runs `daifuku.exe hook`, or `None` when it runs something
/// else.
fn style_of_ours(hook: &Value) -> Option<Style> {
    let command = hook.get("command").and_then(Value::as_str).unwrap_or("");
    let first_arg = hook
        .get("args")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str);
    if first_arg == Some("hook") && is_daifuku(command) {
        return Some(Style::ProgramAndArgs);
    }
    // Installs before the call operator wrote the line without it.
    let line = command.strip_prefix("& ").unwrap_or(command);
    line.strip_suffix("\" hook")
        .and_then(|c| c.strip_prefix('"'))
        .is_some_and(|program| !program.contains('"') && is_daifuku(program))
        .then_some(Style::CommandLine)
}

/// Whether `path` names a file called `daifuku.exe`, in any folder and in
/// any case. A program that only ends in the same letters is someone else's.
fn is_daifuku(path: &str) -> bool {
    path.rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("daifuku.exe"))
}

/// Points every Daifuku hook at `exe`, the `daifuku.exe` being installed, so
/// hooks an earlier install left calling another copy work again. Each
/// keeps its form and everything else in it, and hooks that are not
/// Daifuku's are not touched. Codex's, the one-command-line form, are also
/// brought within the timeouts Codex allows, and Claude Code's `Stop` hook
/// made to ask for tasks, as a new install writes them.
/// Returns how many were rewritten. The same for both agents.
pub fn update_hooks(settings: &mut Value, exe: &str) -> usize {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };
    let mut updated = 0;
    for (event, groups) in hooks.iter_mut() {
        let groups = groups.as_array_mut().into_iter().flatten();
        let all = groups.filter_map(|g| g.get_mut("hooks").and_then(Value::as_array_mut));
        for hook in all.flatten() {
            let (wanted, fitted) = match style_of_ours(hook) {
                Some(Style::ProgramAndArgs) => (exe.to_owned(), fit_claude_stop(event, hook)),
                Some(Style::CommandLine) => (command_line(exe), fit_codex_limits(event, hook)),
                None => continue,
            };
            let current = hook.get("command").and_then(Value::as_str).unwrap_or("");
            let moved = !current.eq_ignore_ascii_case(&wanted);
            if moved {
                hook["command"] = Value::String(wanted);
            }
            if moved || fitted {
                updated += 1;
            }
        }
    }
    updated
}

/// Removes every Daifuku hook, and any group or event list that held only
/// Daifuku's. Returns how many hooks were removed. The same for both agents.
///
/// A group or list that was empty before stays: only removing Daifuku's
/// hooks makes one go.
pub fn remove_hooks(settings: &mut Value) -> usize {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };
    let mut removed = 0;
    hooks.retain(|_, groups| {
        let Some(groups) = groups.as_array_mut() else {
            return true;
        };
        let had_groups = !groups.is_empty();
        groups.retain_mut(|group| {
            let Some(hs) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = hs.len();
            hs.retain(|h| !is_ours(h));
            removed += before - hs.len();
            before == 0 || !hs.is_empty()
        });
        !had_groups || !groups.is_empty()
    });
    removed
}

/// Whether the settings have a status line that runs `daifuku status-line`,
/// by itself or in a longer line. The user wrote it there, not install.
#[must_use]
pub fn calls_status_line(settings: &Value) -> bool {
    let line = settings
        .get("statusLine")
        .and_then(|s| s.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    line.split_once("daifuku")
        .is_some_and(|(_, after)| after.contains("status-line"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_line_that_runs_daifuku_is_known_in_every_form() {
        let calls = |command: &str| {
            calls_status_line(&json!({"statusLine": {"type": "command", "command": command}}))
        };
        assert!(calls("daifuku status-line"));
        assert!(calls(
            r#""C:\Program Files\Daifuku\Daifuku.exe" status-line --quiet"#
        ));
        assert!(calls("tee x | daifuku status-line --quiet"));
        for other in [
            "",
            "my-status-line",
            "status-line daifuku",
            "daifuku status",
        ] {
            assert!(!calls(other), "{other}");
        }
        assert!(!calls_status_line(&json!({})));
        assert!(!calls_status_line(
            &json!({"statusLine": "daifuku status-line"})
        ));
    }

    #[test]
    fn only_daifuku_running_hook_counts_as_ours() {
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "C:/x/daifuku.exe", "args": ["status"]},
            {"type": "command", "command": "C:/x/other.exe", "args": ["hook"]}
        ]}]}});
        assert_eq!(remove_hooks(&mut s), 0, "neither is a Daifuku hook");
    }

    #[test]
    fn a_program_whose_name_only_ends_in_daifuku_is_not_ours() {
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": r"C:\tools\notdaifuku.exe", "args": ["hook"]},
            {"type": "command", "command": r#""C:\tools\notdaifuku.exe" hook"#},
            {"type": "command", "command": r#""C:\tools\x.exe" "C:\daifuku.exe" hook"#}
        ]}]}});
        let before = s.clone();
        assert_eq!(remove_hooks(&mut s), 0, "none of them is a Daifuku hook");
        assert_eq!(s, before);
    }

    #[test]
    fn daifuku_is_ours_whatever_the_case_and_separator() {
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": r"C:\Program Files\Daifuku\Daifuku.EXE", "args": ["hook"]},
            {"type": "command", "command": "C:/x/daifuku.exe", "args": ["hook"]},
            {"type": "command", "command": "daifuku.exe", "args": ["hook"]},
            {"type": "command", "command": r#""C:\x\daifuku.exe" hook"#}
        ]}]}});
        assert_eq!(remove_hooks(&mut s), 4);
    }

    const EXE: &str = r"C:\Program Files\Daifuku\daifuku.exe";

    #[test]
    fn a_codex_hook_from_before_the_call_operator_is_ours_and_gets_it() {
        let old = format!("\"{EXE}\" hook");
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": old, "async": true}
        ]}]}});
        assert_eq!(update_hooks(&mut s, EXE), 1);
        assert_eq!(
            s["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!("& \"{EXE}\" hook")
        );
        assert_eq!(update_hooks(&mut s, EXE), 0, "already current");
        assert_eq!(remove_hooks(&mut s), 1);
    }

    /// A settings file with a hook of the user's own and keys in a
    /// deliberate order.
    fn users_file() -> Value {
        serde_json::from_str(
            r#"{
              "theme": "dark",
              "hooks": {
                "PreToolUse": [
                  { "matcher": "Bash", "hooks": [ { "type": "command", "command": "C:/check.exe", "args": ["x"] } ] }
                ]
              },
              "effortLevel": "high"
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn adds_one_hook_per_event_and_keeps_the_users_own() {
        let mut s = users_file();
        assert_eq!(CLAUDE.add_hooks(&mut s, EXE), Ok(CLAUDE.events.len()));
        let pre = s["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "the user's group stays, ours is appended");
        assert_eq!(pre[0]["hooks"][0]["command"], "C:/check.exe");
        assert_eq!(pre[1]["hooks"][0]["command"], EXE);
        assert_eq!(pre[1]["hooks"][0]["async"], true);
        for &e in CLAUDE.events {
            assert!(s["hooks"][e].is_array(), "{e}");
        }
    }

    #[test]
    fn installing_twice_changes_nothing() {
        let mut s = users_file();
        CLAUDE.add_hooks(&mut s, EXE).unwrap();
        let once = s.clone();
        assert_eq!(CLAUDE.add_hooks(&mut s, EXE), Ok(0));
        assert_eq!(s, once);
    }

    #[test]
    fn an_update_points_daifukus_hooks_at_the_current_exe() {
        let mut s = users_file();
        CLAUDE.add_hooks(&mut s, r"C:\old\daifuku.exe").unwrap();
        s["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(30);
        assert_eq!(update_hooks(&mut s, EXE), CLAUDE.events.len());
        assert_eq!(CLAUDE.add_hooks(&mut s, EXE), Ok(0));
        let mut fresh = users_file();
        CLAUDE.add_hooks(&mut fresh, EXE).unwrap();
        fresh["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(30);
        assert_eq!(s, fresh, "only the path changed, the user's own hook too");
        assert_eq!(update_hooks(&mut s, EXE), 0, "nothing left to update");
        assert_eq!(update_hooks(&mut s, &EXE.to_uppercase()), 0, "same file");
    }

    #[test]
    fn an_update_keeps_the_command_line_form() {
        let mut s = json!({});
        CODEX.add_hooks(&mut s, r"C:\old\daifuku.exe").unwrap();
        assert_eq!(update_hooks(&mut s, EXE), CODEX.events.len());
        let mut fresh = json!({});
        CODEX.add_hooks(&mut fresh, EXE).unwrap();
        assert_eq!(s, fresh);
    }

    #[test]
    fn key_order_survives() {
        let mut s = users_file();
        CLAUDE.add_hooks(&mut s, EXE).unwrap();
        let keys: Vec<_> = s.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["theme", "hooks", "effortLevel"]);
    }

    #[test]
    fn uninstall_removes_exactly_ours() {
        let mut s = users_file();
        CLAUDE.add_hooks(&mut s, EXE).unwrap();
        assert_eq!(remove_hooks(&mut s), CLAUDE.events.len());
        assert_eq!(s, users_file(), "back to the file as the user had it");
    }

    #[test]
    fn uninstall_keeps_the_users_empty_groups_and_lists() {
        // `TeammateIdle` is not one of Daifuku's events.
        let users = json!({"hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": []}],
            "TeammateIdle": [],
            "Notification": [{"matcher": "x"}]
        }});
        let mut s = users.clone();
        CLAUDE.add_hooks(&mut s, EXE).unwrap();
        assert_eq!(remove_hooks(&mut s), CLAUDE.events.len());
        assert_eq!(s, users, "only what Daifuku emptied goes");
    }

    #[test]
    fn uninstall_keeps_an_event_that_is_not_a_list() {
        let users = json!({"hooks": {"Custom": "left as it is"}});
        let mut s = users.clone();
        assert_eq!(remove_hooks(&mut s), 0);
        assert_eq!(s, users);
    }

    #[test]
    fn uninstall_keeps_the_users_hook_in_a_group_it_shares_with_ours() {
        let users = json!({"type": "command", "command": "C:/x/other.exe", "args": ["hook"]});
        let mut s = json!({"hooks": {"Stop": [{"matcher": "", "hooks": [
            {"type": "command", "command": "C:/x/daifuku.exe", "args": ["hook"]},
            users.clone()
        ]}]}});
        assert_eq!(remove_hooks(&mut s), 1);
        assert_eq!(
            s,
            json!({"hooks": {"Stop": [{"matcher": "", "hooks": [users]}]}})
        );
    }

    #[test]
    fn an_empty_file_gets_a_hooks_section() {
        let mut s = json!({});
        CLAUDE.add_hooks(&mut s, EXE).unwrap();
        assert_eq!(s["hooks"].as_object().unwrap().len(), CLAUDE.events.len());
        remove_hooks(&mut s);
        assert_eq!(s, json!({"hooks": {}}));
    }

    #[test]
    fn a_malformed_file_is_refused_not_overwritten() {
        assert!(CLAUDE.add_hooks(&mut json!([]), EXE).is_err());
        assert!(CLAUDE.add_hooks(&mut json!({"hooks": []}), EXE).is_err());
        assert!(
            CLAUDE
                .add_hooks(&mut json!({"hooks": {"Stop": {}}}), EXE)
                .is_err()
        );
    }

    #[test]
    fn codex_gets_one_command_line_per_event_and_uninstalls_cleanly() {
        let mut s = json!({});
        assert_eq!(CODEX.add_hooks(&mut s, EXE), Ok(CODEX.events.len()));
        let stop = &s["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(stop["command"], format!("& \"{EXE}\" hook"));
        assert!(stop.get("args").is_none());
        assert_eq!(CODEX.add_hooks(&mut s, EXE), Ok(0), "idempotent");
        assert_eq!(remove_hooks(&mut s), CODEX.events.len());
    }

    #[test]
    fn codex_hooks_ask_for_no_more_than_codex_allows() {
        let mut s = json!({});
        CODEX.add_hooks(&mut s, EXE).unwrap();
        let hook = |e: &str| s["hooks"][e][0]["hooks"][0].clone();
        assert_eq!(hook("SessionEnd")["timeout"], 3);
        assert!(hook("SessionEnd").get("async").is_none(), "never async");
        assert_eq!(hook("Interrupt")["timeout"], 3);
        assert_eq!(hook("Interrupt")["async"], true);
        assert_eq!(hook("Stop")["timeout"], 10);
        // Claude Code has no such limits.
        let mut c = json!({});
        CLAUDE.add_hooks(&mut c, EXE).unwrap();
        assert_eq!(c["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"], 10);
        assert_eq!(update_hooks(&mut c, EXE), 0);
    }

    #[test]
    fn an_update_brings_codex_hooks_written_before_within_its_limits() {
        let old = json!({"type": "command", "command": format!("& \"{EXE}\" hook"),
            "async": true, "timeout": 10});
        let mut s = json!({"hooks": {
            "SessionEnd": [{"hooks": [old.clone()]}],
            "Interrupt": [{"hooks": [old.clone()]}],
            "Stop": [{"hooks": [old]}]
        }});
        assert_eq!(update_hooks(&mut s, EXE), 2);
        let mut fresh = json!({});
        CODEX.add_hooks(&mut fresh, EXE).unwrap();
        for e in ["SessionEnd", "Interrupt", "Stop"] {
            assert_eq!(s["hooks"][e], fresh["hooks"][e], "{e}");
        }
        assert_eq!(update_hooks(&mut s, EXE), 0, "nothing left to update");
        // A shorter timeout of the user's own stays.
        s["hooks"]["Interrupt"][0]["hooks"][0]["timeout"] = json!(2);
        assert_eq!(update_hooks(&mut s, EXE), 0);
    }

    #[test]
    fn only_claude_codes_stop_hook_waits_and_asks_for_a_task() {
        let mut c = json!({});
        CLAUDE.add_hooks(&mut c, EXE).unwrap();
        let stop = &c["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(stop["args"], json!(["hook", "--ask"]));
        assert!(stop.get("async").is_none(), "the agent reads its answer");
        assert_eq!(stop["timeout"], 10);
        for &e in CLAUDE.events.iter().filter(|&&e| e != "Stop") {
            let hook = &c["hooks"][e][0]["hooks"][0];
            assert_eq!(hook["args"], json!(["hook"]), "{e}");
            assert_eq!(hook["async"], true, "{e}");
        }
        let mut x = json!({});
        CODEX.add_hooks(&mut x, EXE).unwrap();
        assert_eq!(x["hooks"]["Stop"][0]["hooks"][0]["async"], true);
    }

    #[test]
    fn an_update_makes_an_earlier_stop_hook_ask() {
        let old = json!({"type": "command", "command": EXE, "args": ["hook"],
            "async": true, "timeout": 10});
        let mut s = json!({"hooks": {
            "Stop": [{"hooks": [old.clone()]}],
            "SessionEnd": [{"hooks": [old]}]
        }});
        assert_eq!(update_hooks(&mut s, EXE), 1);
        let mut fresh = json!({});
        CLAUDE.add_hooks(&mut fresh, EXE).unwrap();
        assert_eq!(s["hooks"]["Stop"], fresh["hooks"]["Stop"]);
        assert_eq!(s["hooks"]["SessionEnd"], fresh["hooks"]["SessionEnd"]);
        assert_eq!(update_hooks(&mut s, EXE), 0, "nothing left to update");
        // One the user changed stays as they have it.
        s["hooks"]["Stop"][0]["hooks"][0]["args"] = json!(["hook", "--quiet"]);
        assert_eq!(update_hooks(&mut s, EXE), 0);
    }

    #[test]
    fn an_asking_stop_hook_gets_time_for_its_answer() {
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": EXE, "args": ["hook"], "async": true, "timeout": 3}
        ]}]}});
        assert_eq!(update_hooks(&mut s, EXE), 1);
        assert_eq!(s["hooks"]["Stop"][0]["hooks"][0]["timeout"], ASK_TIMEOUT);
        // A longer one stays.
        let mut s = json!({"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": EXE, "args": ["hook"], "async": true, "timeout": 30}
        ]}]}});
        assert_eq!(update_hooks(&mut s, EXE), 1);
        assert_eq!(s["hooks"]["Stop"][0]["hooks"][0]["timeout"], 30);
    }

    #[test]
    fn both_agents_say_when_a_compact_is_over() {
        // A session start after a compaction says nothing, so this is the
        // only sign that a `/compact` you ran is finished.
        for agent in [&CLAUDE, &CODEX] {
            assert!(agent.events.contains(&"PostCompact"), "{}", agent.name);
        }
    }

    #[test]
    fn every_listed_event_changes_a_state() {
        use crate::state::{HookEvent, Transition};
        for &e in CLAUDE.events.iter().chain(CODEX.events) {
            let t = HookEvent {
                session_id: "s".into(),
                hook_event_name: e.into(),
                notification_type: Some("permission_prompt".into()),
                ..HookEvent::default()
            }
            .transition();
            assert_ne!(
                t,
                Transition::Ignore,
                "{e} would cost a process start for nothing"
            );
        }
    }
}
