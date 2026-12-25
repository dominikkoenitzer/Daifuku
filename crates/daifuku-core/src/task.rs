//! The scheduled task that starts the daemon, as Task Scheduler XML.
//!
//! The task runs with the user's own rights (`LeastPrivilege`) unless the
//! config asks for `"elevated": true`, which fleets of administrator
//! terminals need: Windows does not let an ordinary process start, move or
//! frame an administrator's window. Only then is it `HighestAvailable`, which
//! starts the daemon elevated at logon with no prompt; a Run key could not.
//! The task runs only while the user is signed in (`InteractiveToken`): the
//! daemon draws on that user's desktop, and a task that runs whether or not
//! anyone is signed in gets no desktop at all.
//!
//! It runs at normal priority. Task Scheduler's default is below normal, and
//! Windows passes that on to every program the daemon starts: the terminals
//! of an administrator fleet, and every agent and build run in them.

/// The one task per machine that earlier installs registered, for whichever
/// user installed last. Install and uninstall remove it when it is theirs.
pub const LEGACY_TASK_NAME: &str = r"\Daifuku\Daemon";

/// Where the task of the user with SID `user_sid` lives in Task Scheduler.
/// One per user, so one user's install never takes another's autostart. A
/// SID has only letters, digits and dashes, so the name needs no quotes on
/// a command line.
#[must_use]
pub fn task_name(user_sid: &str) -> String {
    format!("{LEGACY_TASK_NAME}-{user_sid}")
}

/// Every `UserId` in a task's XML: the user its logon trigger and principal
/// name, as a SID or as `DOMAIN\name`.
#[must_use]
pub fn task_users(xml: &str) -> Vec<String> {
    const OPEN: &str = "<UserId>";
    const CLOSE: &str = "</UserId>";
    let mut users = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(OPEN) {
        rest = &rest[start + OPEN.len()..];
        let Some(end) = rest.find(CLOSE) else { break };
        users.push(unescape(rest[..end].trim()));
        rest = &rest[end + CLOSE.len()..];
    }
    users
}

/// The task XML for `exe`, run for the user with SID `user_sid`, with
/// administrator rights only when `elevated`.
#[must_use]
pub fn xml(exe: &str, user_sid: &str, elevated: bool) -> String {
    let exe = escape(exe);
    let sid = escape(user_sid);
    let name = escape(&task_name(user_sid));
    let run_level = run_level(elevated);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Daifuku: fleets of agent terminals and their status borders.</Description>
    <URI>{name}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>{run_level}</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// The task's `RunLevel`: elevated only when the config asks for it.
#[must_use]
pub const fn run_level(elevated: bool) -> &'static str {
    if elevated {
        "HighestAvailable"
    } else {
        "LeastPrivilege"
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// [`escape`] undone, `&amp;` last so it cannot make a new entity.
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_user_has_a_task_of_their_own() {
        let a = task_name("S-1-5-21-1-2-3-1001");
        let b = task_name("S-1-5-21-1-2-3-1002");
        assert_eq!(a, r"\Daifuku\Daemon-S-1-5-21-1-2-3-1001");
        assert_ne!(a, b);
        assert_ne!(a, LEGACY_TASK_NAME);
        assert!(!a.contains(' '), "no quotes needed on a command line");
        let x = xml(r"C:\d.exe", "S-1-5-21-1-2-3-1001", false);
        assert!(x.contains(&format!("<URI>{a}</URI>")), "{x}");
    }

    #[test]
    fn the_user_a_task_runs_for_is_read_from_its_xml() {
        let x = xml(r"C:\d.exe", "S-1-5-21-1-2-3-1001", false);
        assert_eq!(
            task_users(&x),
            ["S-1-5-21-1-2-3-1001", "S-1-5-21-1-2-3-1001"]
        );
        // As Task Scheduler may give it back: an account name, escaped.
        let named = "<Principal><UserId> PC\\O&apos;Neill &amp; co </UserId></Principal>";
        assert_eq!(task_users(named), [r"PC\O'Neill & co"]);
        assert!(task_users("<Task></Task>").is_empty());
        assert!(task_users("<UserId>cut short").is_empty());
        // A name shorter than the closing tag, twice.
        assert_eq!(
            task_users(r"<UserId>PC\me</UserId><UserId>PC\me</UserId>"),
            [r"PC\me", r"PC\me"]
        );
    }

    #[test]
    fn runs_at_logon_for_that_user_only_and_never_times_out() {
        for elevated in [false, true] {
            let x = xml(
                r"C:\Program Files\Daifuku\daifukud.exe",
                "S-1-5-21-1-2-3-1001",
                elevated,
            );
            assert!(x.contains("<LogonType>InteractiveToken</LogonType>"));
            assert!(
                x.contains("<LogonTrigger>")
                    && x.matches("<UserId>S-1-5-21-1-2-3-1001</UserId>").count() == 2
            );
            assert!(x.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
            // The trigger and the task itself, on battery as well.
            assert_eq!(x.matches("<Enabled>true</Enabled>").count(), 2);
            assert!(x.contains("<DisallowStartIfOnBatteries>false</"));
            assert!(x.contains("<StopIfGoingOnBatteries>false</"));
            assert!(x.contains(r"<Command>C:\Program Files\Daifuku\daifukud.exe</Command>"));
        }
    }

    #[test]
    fn runs_with_the_users_own_rights_unless_elevation_is_asked_for() {
        let exe = r"C:\Program Files\Daifuku\daifukud.exe";
        let plain = xml(exe, "S", false);
        assert!(
            plain.contains("<RunLevel>LeastPrivilege</RunLevel>"),
            "{plain}"
        );
        assert!(!plain.contains("HighestAvailable"), "{plain}");
        let elevated = xml(exe, "S", true);
        assert!(
            elevated.contains("<RunLevel>HighestAvailable</RunLevel>"),
            "{elevated}"
        );
        assert!(!elevated.contains("LeastPrivilege"), "{elevated}");
        // The run level is the only difference between the two.
        assert_eq!(
            plain.replace("LeastPrivilege", "HighestAvailable"),
            elevated
        );
    }

    /// 4 to 6 are the normal class; 7, the default, is below normal.
    #[test]
    fn runs_at_normal_priority() {
        let x = xml(r"C:\Program Files\Daifuku\daifukud.exe", "S", false);
        assert!(x.contains("<Priority>4</Priority>"));
    }

    #[test]
    fn a_path_cannot_break_out_of_the_xml() {
        let x = xml(r#"C:\a&b<c>"d'.exe"#, "S", false);
        assert!(x.contains(r"<Command>C:\a&amp;b&lt;c&gt;&quot;d&apos;.exe</Command>"));
    }
}
