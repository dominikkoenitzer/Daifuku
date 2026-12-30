//! Finding Windows Terminal and opening windows in it.
//!
//! The daemon may run elevated, so where it finds its programs matters:
//! anything it starts may start as administrator. It therefore never searches `PATH`,
//! which has folders an ordinary process can write to. Windows Terminal is
//! looked up through its package, and only a package the system installed
//! from a signed source counts: one registered from loose files in developer
//! mode can sit in any folder, including one the user can write. PowerShell is
//! found through the Program Files and System32 known folders.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SERVICE_DISABLED, ERROR_SUCCESS, HANDLE, WIN32_ERROR,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY,
    TokenPrimary,
};
use windows::Win32::Storage::Packaging::Appx::{
    FindPackagesByPackageFamily, GetPackagePathByFullName, GetStagedPackageOrigin,
    PACKAGE_FILTER_HEAD, PackageOrigin, PackageOrigin_Inbox, PackageOrigin_LineOfBusiness,
    PackageOrigin_Store,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, CreateProcessWithTokenW,
    LOGON_WITH_PROFILE, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, FOLDERID_System, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetShellWindow, GetWindowThreadProcessId, SW_SHOWNOACTIVATE,
};
use windows::core::{PCWSTR, PWSTR};

use daifuku_core::config::Priority;

use crate::wide::{from_wide, to_wide};

/// The package families Windows Terminal ships as, stable first.
const FAMILIES: [&str; 3] = [
    "Microsoft.WindowsTerminal_8wekyb3d8bbwe",
    "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe",
    "Microsoft.WindowsTerminalCanary_8wekyb3d8bbwe",
];

/// The window class every Windows Terminal window has.
pub const WINDOW_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";

/// `wt.exe` inside the installed Windows Terminal package.
#[must_use]
pub fn find() -> Option<PathBuf> {
    FAMILIES
        .iter()
        .find_map(|family| package_path(family))
        .map(|p| p.join("wt.exe"))
        .filter(|p| p.is_file())
}

fn package_path(family: &str) -> Option<PathBuf> {
    let family_w = to_wide(family);
    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: the first call only reports sizes; the second fills buffers of
    // exactly those sizes.
    unsafe {
        let _ = FindPackagesByPackageFamily(
            PCWSTR(family_w.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &raw mut count,
            None,
            &raw mut len,
            None,
            None,
        );
        if count == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buffer = vec![0u16; len as usize];
        let status = FindPackagesByPackageFamily(
            PCWSTR(family_w.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &raw mut count,
            Some(names.as_mut_ptr()),
            &raw mut len,
            Some(PWSTR(buffer.as_mut_ptr())),
            None,
        );
        if status.is_err() {
            return None;
        }
        let full_name = names.first().copied()?;
        let mut origin = PackageOrigin::default();
        if GetStagedPackageOrigin(PCWSTR(full_name.0), &raw mut origin).is_err()
            || !trusted_origin(origin)
        {
            return None;
        }
        let mut path_len = 0u32;
        let _ = GetPackagePathByFullName(PCWSTR(full_name.0), &raw mut path_len, None);
        let mut path = vec![0u16; path_len as usize];
        GetPackagePathByFullName(
            PCWSTR(full_name.0),
            &raw mut path_len,
            Some(PWSTR(path.as_mut_ptr())),
        )
        .ok()
        .ok()?;
        Some(PathBuf::from(from_wide(&path)))
    }
}

/// Whether a package came from where only the system puts packages: shipped
/// with Windows, from the Store, or a signed package installed the ordinary
/// way. Not a developer-mode registration, signed or not, and not an unsigned
/// package.
fn trusted_origin(origin: PackageOrigin) -> bool {
    [
        PackageOrigin_Inbox,
        PackageOrigin_Store,
        PackageOrigin_LineOfBusiness,
    ]
    .contains(&origin)
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is freed with CoTaskMemFree as documented.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0.cast()));
        Some(PathBuf::from(s))
    }
}

/// The PowerShell a fleet command runs in: PowerShell 7 if it is installed in
/// Program Files, else Windows PowerShell from System32.
#[must_use]
pub fn shell() -> Option<PathBuf> {
    let seven = known_folder(&FOLDERID_ProgramFiles).map(|p| p.join(r"PowerShell\7\pwsh.exe"));
    let five =
        known_folder(&FOLDERID_System).map(|p| p.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    [seven, five].into_iter().flatten().find(|p| p.is_file())
}

/// Where the organisation sets Windows PowerShell's execution policy, for the
/// machine and for the user. A policy set there wins over the command line.
const ORGANISATION_POLICY: [HKEY; 2] = [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER];

/// Where the user and the machine set it, the user first.
const OWN_POLICY: [HKEY; 2] = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];

/// Whether Windows PowerShell, left to the execution policy set on this
/// machine, refuses to run a local script, as it does until a policy says it
/// may. The daemon runs as the signed-in user, so the user's own policy is
/// the one their terminals get.
#[must_use]
pub fn windows_powershell_refuses_scripts() -> bool {
    let read = |roots: [HKEY; 2], key: &str| roots.map(|root| registry_text(root, key));
    let organisation = read(
        ORGANISATION_POLICY,
        r"SOFTWARE\Policies\Microsoft\Windows\PowerShell",
    );
    let own = read(
        OWN_POLICY,
        r"SOFTWARE\Microsoft\PowerShell\1\ShellIds\Microsoft.PowerShell",
    );
    refuses_scripts(
        &organisation.each_ref().map(Option::as_deref),
        &own.each_ref().map(Option::as_deref),
    )
}

/// Whether the execution policy the scopes decide on refuses a local script,
/// each list most specific scope first. A scope set to `Undefined`, or not
/// set at all, leaves the decision to the next; with none left, Windows
/// PowerShell is `Restricted`. A policy the organisation set is never asked
/// to give way: the command line could not override it anyway.
fn refuses_scripts(organisation: &[Option<&str>], own: &[Option<&str>]) -> bool {
    if organisation.iter().any(|&p| decisive(p).is_some()) {
        return false;
    }
    own.iter()
        .find_map(|&p| decisive(p))
        .is_none_or(|p| p.eq_ignore_ascii_case("Restricted"))
}

/// A scope's policy, `None` when it leaves the decision to the next scope.
fn decisive(policy: Option<&str>) -> Option<&str> {
    policy
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("Undefined"))
}

/// The `ExecutionPolicy` text under `key`, `None` when it is not there or is
/// not text. Read from the 64-bit view, which the Windows PowerShell in
/// System32 reads too.
fn registry_text(root: HKEY, key: &str) -> Option<String> {
    let key = to_wide(key);
    let value = to_wide("ExecutionPolicy");
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut len = 0u32;
    // SAFETY: both names are NUL terminated; the first call only reports the
    // size in bytes, the second writes at most that many into a buffer of
    // that size.
    unsafe {
        let sized = RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            None,
            Some(&raw mut len),
        );
        if sized != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let read = RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&raw mut len),
        );
        if read != ERROR_SUCCESS {
            return None;
        }
        buf.truncate(len as usize / 2);
        Some(from_wide(&buf))
    }
}

/// What to open in one new Windows Terminal window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    /// Folder the tab starts in.
    pub directory: Option<PathBuf>,
    /// Windows Terminal profile name.
    pub profile: Option<String>,
    /// A command to run in PowerShell, which stays open after it exits.
    pub command: Option<String>,
    /// The tab title until the program inside sets its own.
    pub title: Option<String>,
    /// Skip the PowerShell profile: a faster start, and nothing from the
    /// user's own setup on screen.
    pub clean: bool,
    /// Run the shell inside `daifuku group` at this priority, from the
    /// `daifuku.exe` given, so the whole tree in the tab ends with it.
    pub group: Option<(PathBuf, Priority)>,
    /// Variables set in the shell before the command runs, such as the
    /// folder an agent keeps its account in. With no command the shell
    /// still opens with them set.
    pub environment: Vec<(String, String)>,
}

impl Launch {
    /// The arguments for `wt.exe`, given the shell to run a command in and
    /// whether Windows PowerShell's own execution policy refuses a local
    /// script, as [`windows_powershell_refuses_scripts`] reads it.
    #[must_use]
    pub fn args(&self, shell: Option<&Path>, scripts_refused: bool) -> Vec<OsString> {
        let mut a: Vec<OsString> = ["-w", "new", "new-tab"]
            .iter()
            .map(OsString::from)
            .collect();
        if let Some(p) = &self.profile {
            a.push("--profile".into());
            a.push(escape(p).into());
        }
        if let Some(d) = &self.directory {
            a.push("--startingDirectory".into());
            a.push(escape(&d.to_string_lossy()).into());
        }
        if let Some(t) = &self.title {
            a.push("--title".into());
            a.push(escape(t).into());
        }
        if let (Some(cmd), Some(shell)) = (self.script(), shell) {
            if let Some((exe, priority)) = &self.group {
                a.push(escape(&exe.to_string_lossy()).into());
                for s in ["group", "--priority", priority.name(), "--"] {
                    a.push(s.into());
                }
            }
            a.push(escape(&shell.to_string_lossy()).into());
            if self.clean {
                a.push("-NoProfile".into());
            }
            // Windows PowerShell runs no scripts until a policy says it may,
            // and a `claude` installed with npm is one. Only then is one set,
            // for this process alone: a policy the user chose, stricter or
            // looser, stays as they chose it. PowerShell 7 allows local
            // scripts already, and a policy set by the organisation wins
            // over the command line either way.
            if scripts_refused
                && shell
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("powershell.exe"))
            {
                a.push("-ExecutionPolicy".into());
                a.push("RemoteSigned".into());
            }
            for s in ["-NoLogo", "-NoExit"] {
                a.push(s.into());
            }
            // An empty argument does not reach PowerShell, so an empty script is left out.
            if !cmd.is_empty() {
                a.push("-EncodedCommand".into());
                a.push(encoded(&cmd).into());
            }
        }
        a
    }

    /// What PowerShell runs: the variables set first, each value quoted so
    /// nothing in it is read as code, then the command. `None` when there
    /// is neither, and the profile's own shell opens untouched.
    fn script(&self) -> Option<String> {
        let mut script: String = self
            .environment
            .iter()
            .map(|(name, value)| format!("$env:{name}={};", quoted(value)))
            .collect();
        match &self.command {
            Some(cmd) => script.push_str(cmd),
            None if script.is_empty() => return None,
            None => {}
        }
        Some(script)
    }
}

/// A PowerShell string that reads back as `value`: in single quotes, with
/// every quote mark doubled, the curly ones PowerShell also ends a string on
/// among them, so nothing inside runs.
fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A PowerShell command as `-EncodedCommand` takes it: Base64 of its UTF-16.
///
/// The command passes through two command lines, Windows Terminal's and
/// PowerShell's. Windows Terminal splits its own on `;`, and when it starts
/// the shell it wraps an argument with spaces in quotes without escaping the
/// quotes inside, so `-Value "a b"` reaches PowerShell broken. Base64 has no
/// space, quote or `;` for either of them to act on.
fn encoded(command: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = command.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Windows Terminal splits its command line on `;` into separate actions.
/// A literal one has to be written `\;`.
fn escape(s: &str) -> String {
    s.replace(';', r"\;")
}

/// What both starts hand `wt.exe` about the window it opens: show it in its
/// normal place and size without activating it.
///
/// Without `STARTF_USESHOWWINDOW` the program gets `SW_SHOWDEFAULT`, and the
/// new terminal takes the front. With it the front stays where it was,
/// unless a Windows Terminal window is in front: Windows Terminal runs all
/// its windows on one thread, and that thread gives each new one the front
/// whatever show command it was started with.
fn startup_info() -> STARTUPINFOW {
    STARTUPINFOW {
        cb: u32::try_from(size_of::<STARTUPINFOW>()).unwrap_or(0),
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNOACTIVATE.0 as u16,
        ..Default::default()
    }
}

/// Opens one window, elevated if this process is, in the environment
/// [`crate::user_env::for_terminal`] builds.
///
/// # Errors
///
/// When `wt.exe` cannot be started.
pub fn open(wt: &Path, launch: &Launch) -> std::io::Result<()> {
    let args = launch.args(shell().as_deref(), windows_powershell_refuses_scripts());
    let mut line_w = to_wide(&command_line(wt, &args));
    let app = to_wide(&wt.to_string_lossy());
    let environment = crate::user_env::block(&crate::user_env::for_terminal());
    let si = startup_info();
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: the strings and the environment are NUL terminated and outlive
    // the call; `false` passes none of this process's handles on, and both
    // handles returned are closed.
    unsafe {
        // CREATE_NO_WINDOW: wt.exe itself is a console program that only
        // hands the request to the Windows Terminal process; without the
        // flag it flashes a console of its own.
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(line_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            PCWSTR::null(),
            &raw const si,
            &raw mut pi,
        )
        .map_err(std::io::Error::other)?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Opens one window **without** administrator rights, from an elevated
/// process, by starting it with the shell's own token: the desktop's
/// `explorer.exe` runs unelevated for the signed-in user.
///
/// # Errors
///
/// When there is no shell (a session without Explorer) or the start fails.
pub fn open_unelevated(wt: &Path, launch: &Launch) -> std::io::Result<()> {
    let args = launch.args(shell().as_deref(), windows_powershell_refuses_scripts());
    let mut line_w = token_command_line(wt, &args)?;
    let app = to_wide(&wt.to_string_lossy());
    // SAFETY: every handle opened here is closed before returning; the
    // strings are NUL terminated and outlive the call.
    unsafe {
        let shell_window = GetShellWindow();
        if shell_window.is_invalid() {
            return Err(std::io::Error::other(
                "no desktop shell to borrow a token from",
            ));
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell_window, Some(&raw mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(std::io::Error::other)?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_DUPLICATE, &raw mut token);
        let _ = CloseHandle(process);
        opened.map_err(std::io::Error::other)?;
        let mut primary = HANDLE::default();
        let access = TOKEN_ACCESS_MASK(
            TOKEN_QUERY.0
                | TOKEN_ASSIGN_PRIMARY.0
                | TOKEN_DUPLICATE.0
                | TOKEN_IMPERSONATE.0
                | TOKEN_ADJUST_DEFAULT.0
                | TOKEN_ADJUST_SESSIONID.0,
        );
        let duplicated = DuplicateTokenEx(
            token,
            access,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &raw mut primary,
        );
        let _ = CloseHandle(token);
        duplicated.map_err(std::io::Error::other)?;
        let si = startup_info();
        let mut pi = PROCESS_INFORMATION::default();
        // The user's environment without the agents' variables. Without a
        // block Windows builds the same from the profile, agents' included.
        let environment = crate::user_env::block_for(primary);
        let started = CreateProcessWithTokenW(
            primary,
            LOGON_WITH_PROFILE,
            PCWSTR(app.as_ptr()),
            Some(PWSTR(line_w.as_mut_ptr())),
            CREATE_UNICODE_ENVIRONMENT,
            environment.as_ref().map(|b| b.as_ptr().cast()),
            PCWSTR::null(),
            &raw const si,
            &raw mut pi,
        );
        let _ = CloseHandle(primary);
        started.map_err(start_error)?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Why `CreateProcessWithTokenW` failed, in words that lead somewhere.
///
/// Windows starts a process with a borrowed token through the Secondary
/// Logon service, which hardening scripts often disable. Its own message then
/// names no service, and administrator fleets, which do not need it, keep
/// working, so the cause is hard to guess.
fn start_error(e: windows::core::Error) -> std::io::Error {
    if WIN32_ERROR::from_error(&e) == Some(ERROR_SERVICE_DISABLED) {
        return std::io::Error::other(
            "terminals without administrator rights are started through the Secondary Logon \
             service (seclogon), which is disabled: set its startup type to Manual, or give the \
             fleet \"admin\": true",
        );
    }
    std::io::Error::other(e)
}

/// The most UTF-16 units, the terminating NUL included, that
/// `CreateProcessWithTokenW` takes as a command line. An ordinary start takes
/// 32767.
const MAX_TOKEN_COMMAND_LINE: usize = 1024;

/// The NUL-terminated command line that starts `wt` with `args` through a
/// borrowed token.
///
/// The encoded command takes nearly three characters for each one of the
/// fleet's command, so a command of a few hundred characters already passes
/// what `CreateProcessWithTokenW` takes. Such a line is refused here, with
/// the reason, instead of failing in Windows or reaching PowerShell cut short.
fn token_command_line(wt: &Path, args: &[OsString]) -> std::io::Result<Vec<u16>> {
    let line = to_wide(&command_line(wt, args));
    if line.len() > MAX_TOKEN_COMMAND_LINE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the command line for a terminal without administrator rights is longer than the \
             1024 characters Windows allows there; shorten the fleet's command or its account's \
             folders",
        ));
    }
    Ok(line)
}

/// The program's path and then each argument, quoted by [`quote`].
fn command_line(program: &Path, args: &[OsString]) -> String {
    let mut line = quote(program.as_os_str());
    for arg in args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line
}

/// Quotes one argument the way the Microsoft C runtime splits a command line:
/// backslashes are literal except before a quote, where they escape it.
fn quote(arg: &std::ffi::OsStr) -> String {
    let s = arg.to_string_lossy();
    if !s.is_empty() && !s.contains([' ', '\t', '"']) {
        return s.into_owned();
    }
    let mut out = String::from('"');
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn a_bare_launch_opens_a_new_window_with_the_default_profile() {
        assert_eq!(
            strs(&Launch::default().args(None, true)),
            ["-w", "new", "new-tab"]
        );
    }

    #[test]
    fn a_command_runs_in_powershell_that_stays_open() {
        let l = Launch {
            directory: Some(r"C:\src\Mochi".into()),
            command: Some("claude".into()),
            title: Some("agents 1".into()),
            profile: None,
            clean: false,
            group: None,
            environment: Vec::new(),
        };
        assert_eq!(
            strs(&l.args(
                Some(Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe")),
                true
            )),
            [
                "-w",
                "new",
                "new-tab",
                "--startingDirectory",
                r"C:\src\Mochi",
                "--title",
                "agents 1",
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                "-NoLogo",
                "-NoExit",
                "-EncodedCommand",
                "YwBsAGEAdQBkAGUA",
            ]
        );
    }

    #[test]
    fn a_command_without_a_shell_is_dropped_rather_than_run_bare() {
        let l = Launch {
            command: Some("claude".into()),
            ..Launch::default()
        };
        assert_eq!(strs(&l.args(None, true)), ["-w", "new", "new-tab"]);
    }

    #[test]
    fn a_command_reaches_powershell_with_nothing_either_command_line_acts_on() {
        let l = Launch {
            command: Some(r#"cd x; Set-Content a -Value "b c""#.into()),
            ..Launch::default()
        };
        let args = strs(&l.args(Some(Path::new("pwsh.exe")), true));
        let last = args.last().unwrap();
        assert!(
            last.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)),
            "{last}"
        );
    }

    #[test]
    fn variables_are_set_quoted_before_the_command() {
        let l = Launch {
            command: Some("claude".into()),
            environment: vec![
                (
                    "CLAUDE_CONFIG_DIR".into(),
                    r"C:\Users\me\.claude-work".into(),
                ),
                ("CODEX_HOME".into(), r"C:\it's; $(here)".into()),
            ],
            ..Launch::default()
        };
        assert_eq!(
            l.script().as_deref(),
            Some(
                r"$env:CLAUDE_CONFIG_DIR='C:\Users\me\.claude-work';$env:CODEX_HOME='C:\it''s; $(here)';claude"
            )
        );
        let args = strs(&l.args(Some(Path::new("pwsh.exe")), true));
        assert_eq!(args.last().unwrap(), &encoded(&l.script().unwrap()));
    }

    #[test]
    fn an_empty_command_opens_the_shell_without_an_empty_argument() {
        let l = Launch {
            command: Some(String::new()),
            ..Launch::default()
        };
        assert_eq!(
            strs(&l.args(Some(Path::new("pwsh.exe")), true)),
            ["-w", "new", "new-tab", "pwsh.exe", "-NoLogo", "-NoExit"]
        );
    }

    #[test]
    fn variables_alone_still_open_the_shell_with_them_set() {
        let l = Launch {
            environment: vec![("CODEX_HOME".into(), r"D:\codex".into())],
            ..Launch::default()
        };
        assert_eq!(l.script().as_deref(), Some(r"$env:CODEX_HOME='D:\codex';"));
        assert!(strs(&l.args(Some(Path::new("pwsh.exe")), true)).contains(&"-NoExit".to_owned()));
        assert_eq!(Launch::default().script(), None);
    }

    #[test]
    fn every_quote_powershell_ends_a_string_on_is_doubled() {
        assert_eq!(quoted("a'b\u{2019}c"), "'a''b\u{2019}\u{2019}c'");
        assert_eq!(quoted(""), "''");
    }

    #[test]
    fn the_encoding_is_base64_of_utf16() {
        assert_eq!(encoded("claude"), "YwBsAGEAdQBkAGUA");
        assert_eq!(encoded("\u{e4}"), "5AA=");
        assert_eq!(encoded(""), "");
    }

    #[test]
    fn the_encoding_pads_and_keeps_surrogate_pairs() {
        assert_eq!(encoded("ab"), "YQBiAA==");
        assert_eq!(encoded("\u{1f600}"), "PdgA3g==");
    }

    #[test]
    fn a_launch_with_a_priority_runs_its_shell_inside_a_group() {
        let l = Launch {
            command: Some("claude".into()),
            group: Some((
                r"C:\Program Files\Daifuku\daifuku.exe".into(),
                Priority::BelowNormal,
            )),
            ..Launch::default()
        };
        let shell = Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe");
        let args = strs(&l.args(Some(shell), false));
        let at = args
            .iter()
            .position(|a| a.ends_with("daifuku.exe"))
            .unwrap();
        assert_eq!(
            args[at..at + 6],
            [
                r"C:\Program Files\Daifuku\daifuku.exe",
                "group",
                "--priority",
                "below-normal",
                "--",
                r"C:\Program Files\PowerShell\7\pwsh.exe",
            ]
        );
        // Without a command there is no shell to put in a group.
        let bare = Launch { command: None, ..l };
        assert!(
            !strs(&bare.args(Some(shell), false))
                .iter()
                .any(|a| a == "group")
        );
    }

    #[test]
    fn a_clean_launch_skips_the_profile_and_escapes_every_semicolon() {
        let l = Launch {
            profile: Some("a;b".into()),
            title: Some("x;y".into()),
            command: Some("claude".into()),
            clean: true,
            ..Launch::default()
        };
        assert_eq!(
            strs(&l.args(Some(Path::new("pwsh.exe")), true)),
            [
                "-w",
                "new",
                "new-tab",
                "--profile",
                r"a\;b",
                "--title",
                r"x\;y",
                "pwsh.exe",
                "-NoProfile",
                "-NoLogo",
                "-NoExit",
                "-EncodedCommand",
                "YwBsAGEAdQBkAGUA",
            ]
        );
    }

    #[test]
    fn a_semicolon_in_the_folder_cannot_split_it_either() {
        let l = Launch {
            directory: Some(r"C:\src\a;b".into()),
            ..Launch::default()
        };
        let args = strs(&l.args(None, true));
        assert!(args.contains(&r"C:\src\a\;b".to_owned()), "{args:?}");
    }

    #[test]
    fn a_semicolon_in_the_program_paths_cannot_split_the_line() {
        let l = Launch {
            command: Some("claude".into()),
            group: Some((
                r"C:\Users\me\Downloads\v2;x\daifuku.exe".into(),
                Priority::Idle,
            )),
            ..Launch::default()
        };
        let args = strs(&l.args(Some(Path::new(r"D:\tools\;y\pwsh.exe")), true));
        assert!(
            args.contains(&r"C:\Users\me\Downloads\v2\;x\daifuku.exe".to_owned()),
            "{args:?}"
        );
        assert!(
            args.contains(&r"D:\tools\\;y\pwsh.exe".to_owned()),
            "{args:?}"
        );
    }

    #[test]
    fn windows_powershell_may_run_a_local_script_and_powershell_7_is_left_alone() {
        let l = Launch {
            command: Some("claude".into()),
            ..Launch::default()
        };
        let five = Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let refused = strs(&l.args(Some(five), true));
        assert!(
            refused
                .windows(2)
                .any(|w| w == ["-ExecutionPolicy", "RemoteSigned"]),
            "{refused:?}"
        );
        // A policy the user set is theirs to keep.
        let chosen = strs(&l.args(Some(five), false));
        assert!(
            !chosen.iter().any(|a| a == "-ExecutionPolicy"),
            "{chosen:?}"
        );
        let seven = Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe");
        let seven = strs(&l.args(Some(seven), true));
        assert!(!seven.iter().any(|a| a == "-ExecutionPolicy"), "{seven:?}");
    }

    #[test]
    fn only_a_policy_that_refuses_scripts_is_set_aside() {
        let own = |user: Option<&str>, machine: Option<&str>| {
            refuses_scripts(&[None, None], &[user, machine])
        };
        // Nothing set is Restricted, as is a scope that says so.
        assert!(own(None, None));
        assert!(own(Some("Undefined"), Some("")));
        assert!(own(None, Some("Restricted")));
        assert!(own(Some("restricted"), Some("Unrestricted")));
        for chosen in ["AllSigned", "RemoteSigned", "Unrestricted", "Bypass"] {
            assert!(!own(Some(chosen), None), "{chosen}");
            assert!(!own(None, Some(chosen)), "{chosen}");
            assert!(!own(Some("Undefined"), Some(chosen)), "{chosen}");
        }
        // The user's own policy decides before the machine's.
        assert!(!own(Some("AllSigned"), Some("Restricted")));
        // A policy the organisation set wins over the command line anyway.
        assert!(!refuses_scripts(&[Some("Restricted"), None], &[None, None]));
        assert!(!refuses_scripts(&[None, Some("AllSigned")], &[None, None]));
        assert!(refuses_scripts(&[Some("Undefined"), None], &[None, None]));
    }

    #[test]
    fn the_policy_on_this_machine_reads_without_failing() {
        // Whatever it is: reading the registry must neither fail nor hang.
        let _ = windows_powershell_refuses_scripts();
    }

    #[test]
    fn only_packages_the_system_installed_count() {
        use windows::Win32::Storage::Packaging::Appx::{
            PackageOrigin_DeveloperSigned, PackageOrigin_DeveloperUnsigned, PackageOrigin_Unknown,
            PackageOrigin_Unsigned,
        };
        assert!(trusted_origin(PackageOrigin_Store));
        assert!(trusted_origin(PackageOrigin_Inbox));
        assert!(trusted_origin(PackageOrigin_LineOfBusiness));
        for o in [
            PackageOrigin_DeveloperSigned,
            PackageOrigin_DeveloperUnsigned,
            PackageOrigin_Unsigned,
            PackageOrigin_Unknown,
        ] {
            assert!(!trusted_origin(o), "{o:?}");
        }
    }

    #[test]
    fn quoting_follows_the_c_runtime_rules() {
        let q = |s: &str| quote(std::ffi::OsStr::new(s));
        assert_eq!(q("plain"), "plain");
        assert_eq!(q(""), "\"\"");
        assert_eq!(q(r"C:\Program Files\x.exe"), r#""C:\Program Files\x.exe""#);
        assert_eq!(q(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(q(r"ends in \"), r#""ends in \\""#);
        assert_eq!(q(r#"a\"b c"#), r#""a\\\"b c""#);
    }

    #[test]
    fn a_started_terminal_shows_without_taking_the_front() {
        let si = startup_info();
        assert_eq!(si.cb as usize, size_of::<STARTUPINFOW>());
        assert!(
            si.dwFlags.contains(STARTF_USESHOWWINDOW),
            "{:?}",
            si.dwFlags
        );
        assert_eq!(i32::from(si.wShowWindow), SW_SHOWNOACTIVATE.0);
    }

    #[test]
    fn a_borrowed_token_takes_1024_characters_with_the_nul() {
        let line = |n: usize| token_command_line(Path::new("w"), &["a".repeat(n).into()]);
        // `w`, a space and the argument, then the NUL.
        assert_eq!(line(1021).unwrap().len(), 1024);
        assert_eq!(
            line(1022).map_err(|e| e.kind()),
            Err(std::io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    fn a_command_of_a_few_hundred_characters_is_too_long_for_a_borrowed_token() {
        let wt = Path::new(
            r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.23.12811.0_x64__8wekyb3d8bbwe\wt.exe",
        );
        let shell = Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe");
        let args = |n: usize| {
            Launch {
                command: Some("c".repeat(n)),
                ..Launch::default()
            }
            .args(Some(shell), true)
        };
        let short = token_command_line(wt, &args(100)).unwrap();
        assert_eq!(short.last(), Some(&0));
        let long = token_command_line(wt, &args(400)).unwrap_err();
        assert_eq!(long.kind(), std::io::ErrorKind::InvalidInput);
        assert!(long.to_string().contains("shorten"), "{long}");
    }

    #[test]
    fn a_disabled_secondary_logon_service_is_named() {
        let disabled = start_error(windows::core::Error::from(ERROR_SERVICE_DISABLED));
        assert!(disabled.to_string().contains("(seclogon)"), "{disabled}");
        let other = windows::core::Error::from(windows::Win32::Foundation::ERROR_ACCESS_DENIED);
        assert_eq!(start_error(other.clone()).to_string(), other.to_string());
    }

    #[test]
    fn found_paths_live_where_only_the_system_writes() {
        if let Some(wt) = find() {
            assert!(
                wt.to_string_lossy().contains("WindowsApps"),
                "{}",
                wt.display()
            );
        }
        if let Some(sh) = shell() {
            let s = sh.to_string_lossy().to_ascii_lowercase();
            assert!(s.contains("program files") || s.contains("system32"), "{s}");
        }
    }
}
