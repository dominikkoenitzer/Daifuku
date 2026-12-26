//! Named pipes, one JSON line each way.
//!
//! Daifuku has two, and their security is the point of having two:
//!
//! | pipe | who may connect | why |
//! |---|---|---|
//! | hook | the signed-in user, at medium integrity or above | a hook runs at its agent's level, the medium label keeps low-integrity processes out, and the most a hook can do is colour a border |
//! | control, elevated daemon | Administrators, elevated | a request can open administrator terminals |
//! | control, daemon with the user's rights | the signed-in user, at medium integrity or above | a request can do no more than the user can already |
//!
//! A pipe created by an elevated process carries a high mandatory label, and
//! Windows' no-write-up rule then stops every ordinary process from writing to
//! it whatever the access list says. The hook pipe therefore sets a medium
//! label explicitly; the elevated daemon's control pipe keeps the high one.
//!
//! Both are created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a process that
//! grabbed the name first makes the daemon fail loudly instead of sharing it,
//! and a client checks before it sends anything that whoever answers is
//! elevated or runs as the same account as the client.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::PCWSTR;

use crate::process;
use crate::wide::to_wide;

/// Which of the two pipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    /// Agent hooks report here.
    Hook,
    /// The command line sends requests here.
    Control,
}

/// The longest line either side accepts. A status reply for sixteen fleets of
/// sixteen terminals is a few kilobytes; anything past this is not Daifuku.
const MAX_LINE: usize = 256 * 1024;

/// The longest reply the command line reads: a task list can run past [`MAX_LINE`].
const MAX_REPLY: usize = 64 * 1024 * 1024;

impl Pipe {
    /// The pipe's full name, per Remote Desktop session so two people signed
    /// in at once each talk to their own daemon.
    #[must_use]
    pub fn name(self) -> String {
        let kind = match self {
            Self::Hook => "hook",
            Self::Control => "control",
        };
        format!(r"\\.\pipe\daifuku-{}-{kind}", process::session())
    }

    /// The security descriptor, in SDDL, for a daemon that runs `elevated`
    /// or not.
    ///
    /// - Hook: full access for SYSTEM and Administrators, read and write for
    ///   the signed-in user alone, by their SID (another person signed in at
    ///   the same time is not let in), and a medium label that keeps
    ///   processes below it from opening the pipe at all: one that could only
    ///   read would still take an instance. For a pipe, generic write
    ///   includes the right to create server instances, so the
    ///   elevated daemon grants the user `FILE_GENERIC_READ` and
    ///   `FILE_WRITE_DATA` only (`0x12008b`): otherwise any of the user's
    ///   processes could add a server of its own and collect hook lines. A
    ///   daemon that is not elevated keeps generic write, since it creates
    ///   its further instances as that same user.
    /// - Control, elevated: full access for SYSTEM and Administrators only,
    ///   high label.
    /// - Control, not elevated: as the hook pipe of such a daemon. It has a
    ///   single instance, created before any client can connect, so no other
    ///   process can add one.
    fn sddl(self, elevated: bool) -> String {
        // Without a SID, which only a broken token gives, no user entry at
        // all; `instances` refuses to create a hook pipe like that.
        let user = |rights: &str| {
            crate::setup::user_sid()
                .map(|sid| format!("(A;;{rights};;;{sid})"))
                .unwrap_or_default()
        };
        match (self, elevated) {
            (Self::Hook, true) => format!(
                "D:P(A;;GA;;;SY)(A;;GA;;;BA){}S:(ML;;NWNRNX;;;ME)",
                user("0x12008b")
            ),
            (Self::Hook | Self::Control, false) => {
                format!(
                    "D:P(A;;GA;;;SY)(A;;GA;;;BA){}S:(ML;;NWNRNX;;;ME)",
                    user("GRGW")
                )
            }
            (Self::Control, true) => "D:P(A;;GA;;;SY)(A;;GA;;;BA)S:(ML;;NW;;;HI)".to_owned(),
        }
    }
}

/// What a client says of a server it will not talk to.
pub const NOT_THE_DAEMON: &str =
    "the process answering on Daifuku's pipe is neither an elevated daemon nor one of yours";

/// One server instance of a pipe. The daemon creates a few per pipe, one
/// thread each, and every thread loops on [`Instance::accept`].
///
/// An instance is created once and reused for every client: a client is
/// disconnected, not the instance destroyed. So from the moment the name is
/// claimed until the daemon exits, the name is held, and there is never a
/// gap in which another process could take it. With several instances,
/// several hooks firing in the same instant each find one free.
///
/// Every read and write on an instance has a deadline, so a client that
/// connects and then says nothing, or never reads its reply, holds the
/// instance for a moment and not for ever.
pub struct Instance {
    handle: OwnedHandle,
    /// Signalled when an operation on the handle completes.
    event: OwnedHandle,
}

/// One connected client. Dropping it disconnects the client and frees the
/// instance for the next one.
pub struct Connection<'a> {
    instance: &'a Instance,
    accepted: Instant,
    /// The client's process id, as Windows reports it.
    pub client: u32,
}

/// Claims the pipe name and creates `count` instances of it. Fails if any
/// other process already holds the name.
///
/// `count` is also the most instances the pipe may ever have, so once they
/// are all created no other process can add one.
///
/// # Errors
///
/// When the name is taken or the security descriptor is refused, and when
/// this process cannot read its user's SID to let them in: always for the
/// hook pipe, for the control pipe when this process is not elevated.
pub fn instances(pipe: Pipe, count: usize) -> io::Result<Vec<Instance>> {
    let elevated = process::current_is_elevated();
    may_serve(pipe, elevated, crate::setup::user_sid().is_some())?;
    instances_at(&pipe.name(), &pipe.sddl(elevated), count)
}

/// Refuses a pipe this process cannot serve, and says why: one whose access
/// list would need the user's SID, when `has_sid` says it cannot be read.
/// Every hook, or every command from a daemon that is not elevated, would be
/// turned away without a word.
fn may_serve(pipe: Pipe, elevated: bool, has_sid: bool) -> io::Result<()> {
    match pipe {
        Pipe::Hook if !has_sid => Err(io::Error::other(
            "cannot read this user's SID to let their hooks in",
        )),
        Pipe::Control if !elevated && !has_sid => Err(io::Error::other(
            "cannot read this user's SID to let their commands in",
        )),
        _ => Ok(()),
    }
}

fn instances_at(name: &str, sddl: &str, count: usize) -> io::Result<Vec<Instance>> {
    let count = count.clamp(1, 254);
    let max = u32::try_from(count).unwrap_or(1);
    let mut all = Vec::with_capacity(count);
    for i in 0..count {
        all.push(Instance {
            handle: create(name, sddl, i == 0, max)?,
            event: event()?,
        });
    }
    Ok(all)
}

impl Instance {
    /// Waits for the next client on this instance.
    ///
    /// # Errors
    ///
    /// When the connection fails.
    pub fn accept(&mut self) -> io::Result<Connection<'_>> {
        let raw_handle = raw(&self.handle);
        // A client may connect before this call. ERROR_PIPE_CONNECTED says so,
        // and ERROR_NO_DATA says it has also hung up already, which a hook
        // does the moment it has written; what it wrote can still be read.
        // SAFETY: a valid pipe handle; overlapped() waits for the connect.
        let connected = overlapped(raw_handle, raw(&self.event), None, |ov| unsafe {
            ConnectNamedPipe(raw_handle, Some(ov))
        });
        if let Err(e) = connected
            && !matches!(os_error(&e), Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA))
        {
            // SAFETY: as above; resets an instance a client left half-open.
            let _ = unsafe { DisconnectNamedPipe(raw_handle) };
            return Err(e);
        }
        let mut client = 0u32;
        // SAFETY: client is a valid out pointer.
        let _ = unsafe { GetNamedPipeClientProcessId(raw_handle, &raw mut client) };
        Ok(Connection {
            instance: self,
            accepted: Instant::now(),
            client,
        })
    }
}

/// Waits until the other end has read everything written to `h`, or until
/// `deadline`, whichever comes first. The wait itself has no limit, so it
/// runs on a thread of its own that is left behind when time is up.
fn wait_until_read(h: HANDLE, deadline: Instant) {
    let raw_handle = h.0 as usize;
    let (done, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: the handle stays open until the caller returns; once it
        // is closed this returns with an error, which is ignored.
        let _ = unsafe {
            windows::Win32::Storage::FileSystem::FlushFileBuffers(HANDLE(
                raw_handle as *mut core::ffi::c_void,
            ))
        };
        let _ = done.send(());
    });
    let _ = read.recv_timeout(deadline.saturating_duration_since(Instant::now()));
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn os_error(e: &io::Error) -> Option<WIN32_ERROR> {
    e.raw_os_error()
        .and_then(|c| u32::try_from(c).ok())
        .map(WIN32_ERROR)
}

/// An unnamed, manual-reset event for [`overlapped`].
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes, no name.
    let h = unsafe { CreateEventW(None, true, false, None) }.map_err(win32)?;
    // SAFETY: h is a fresh, owned, valid handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Turns a failed Win32 call back into the error code it carries, so callers
/// can match on it.
fn win32(e: windows::core::Error) -> io::Error {
    WIN32_ERROR::from_error(&e).map_or_else(
        || io::Error::other(e),
        |code| io::Error::from_raw_os_error(i32::try_from(code.0).unwrap_or(i32::MAX)),
    )
}

/// Starts one operation on a handle opened with `FILE_FLAG_OVERLAPPED` and
/// waits for it until `deadline`, or for as long as it takes without one. An
/// operation still pending at the deadline is cancelled and fails with
/// [`io::ErrorKind::TimedOut`]. Returns the bytes transferred.
///
/// The operation must not outlive this call, and it does not: a cancelled
/// one is waited for too before the `OVERLAPPED` goes out of scope.
fn overlapped(
    handle: HANDLE,
    event: HANDLE,
    deadline: Option<Instant>,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<u32> {
    let mut ov = OVERLAPPED {
        hEvent: event,
        ..OVERLAPPED::default()
    };
    if let Err(e) = start(&raw mut ov) {
        let e = win32(e);
        if os_error(&e) != Some(ERROR_IO_PENDING) {
            return Err(e);
        }
        let ms = deadline.map_or(INFINITE, |d| {
            let left = d.saturating_duration_since(Instant::now()).as_millis();
            u32::try_from(left).unwrap_or(INFINITE - 1)
        });
        // SAFETY: event is a valid event handle.
        if unsafe { WaitForSingleObject(event, ms) } == WAIT_TIMEOUT {
            // SAFETY: ov is the pending operation's own OVERLAPPED.
            let _ = unsafe { CancelIoEx(handle, Some(&raw const ov)) };
        }
    }
    let mut done = 0u32;
    // SAFETY: ov and done are valid; waits until the operation has finished,
    // whether it completed or was cancelled.
    match unsafe { GetOverlappedResult(handle, &raw const ov, &raw mut done, true) }.map_err(win32)
    {
        Ok(()) => Ok(done),
        Err(e) if os_error(&e) == Some(ERROR_OPERATION_ABORTED) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the other end of the pipe did not answer in time",
        )),
        Err(e) => Err(e),
    }
}

/// Reads one line, at most `max` bytes, from an overlapped handle.
/// A peer that hangs up ends the line where it is, as does a server that
/// disconnects the client.
fn read_line(
    handle: HANDLE,
    event: HANDLE,
    deadline: Option<Instant>,
    max: usize,
) -> io::Result<String> {
    let mut line = Vec::new();
    let mut chunk = [0u8; 4096];
    // Only the new chunk is searched: a long reply is not scanned again for each one.
    let mut ended = false;
    while !ended && line.len() < max {
        // SAFETY: chunk outlives the operation, which overlapped() waits for.
        let read = overlapped(handle, event, deadline, |ov| unsafe {
            ReadFile(handle, Some(&mut chunk), None, Some(ov))
        });
        match read {
            Ok(0) => break,
            Ok(n) => {
                let got = &chunk[..usize::try_from(n).unwrap_or(0)];
                ended = got.contains(&b'\n');
                line.extend_from_slice(got);
            }
            Err(e)
                if matches!(
                    os_error(&e),
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                ) =>
            {
                break;
            }
            Err(e) => return Err(e),
        }
    }
    if let Some(end) = line.iter().position(|&b| b == b'\n') {
        line.truncate(end + 1);
    }
    line.truncate(max);
    String::from_utf8(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Writes all of `bytes` to an overlapped handle.
fn write_all(
    handle: HANDLE,
    event: HANDLE,
    mut bytes: &[u8],
    deadline: Option<Instant>,
) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: bytes outlives the operation, which overlapped() waits for.
        let written = overlapped(handle, event, deadline, |ov| unsafe {
            WriteFile(handle, Some(bytes), None, Some(ov))
        })?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = bytes
            .get(usize::try_from(written).unwrap_or(usize::MAX)..)
            .unwrap_or_default();
    }
    Ok(())
}

fn create(name: &str, sddl: &str, first: bool, max: u32) -> io::Result<OwnedHandle> {
    let sddl = to_wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sddl is NUL terminated; sd receives a LocalAlloc'd descriptor
    // that is freed below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &raw mut sd,
            None,
        )
        .map_err(io::Error::other)?;
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let name = to_wide(name);
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: name is NUL terminated and sa points at a live descriptor.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            max,
            64 * 1024,
            64 * 1024,
            0,
            Some(&raw const sa),
        )
    };
    // SAFETY: sd came from the conversion above.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: h is a fresh, owned, valid handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

impl Connection<'_> {
    /// Reads one line, at most 256 KiB, which must have arrived `within` the
    /// accept.
    ///
    /// # Errors
    ///
    /// When the read fails or times out. A client that hangs up first gives
    /// what it sent until then.
    pub fn read_line(&mut self, within: Duration) -> io::Result<String> {
        read_line(
            raw(&self.instance.handle),
            raw(&self.instance.event),
            Some(self.accepted + within),
            MAX_LINE,
        )
    }

    /// Writes one line and waits, at most `within`, for the client to read
    /// it and hang up, since disconnecting earlier would throw the line away.
    ///
    /// # Errors
    ///
    /// When the client is gone, or neither takes the line nor hangs up in
    /// time.
    pub fn write_line(&mut self, line: &str, within: Duration) -> io::Result<()> {
        let deadline = Some(Instant::now() + within);
        let (handle, event) = (raw(&self.instance.handle), raw(&self.instance.event));
        write_all(handle, event, line.as_bytes(), deadline)?;
        // The client reads its reply, then closes the pipe, which ends this
        // read. Anything else it sends meanwhile is ignored.
        let mut chunk = [0u8; 512];
        loop {
            // SAFETY: chunk outlives the operation, which overlapped() waits for.
            let read = overlapped(handle, event, deadline, |ov| unsafe {
                ReadFile(handle, Some(&mut chunk), None, Some(ov))
            });
            match read {
                Ok(_) => {}
                Err(e) if os_error(&e) == Some(ERROR_BROKEN_PIPE) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        // SAFETY: the instance's handle, which outlives the connection. A
        // reply was waited for in write_line, so nothing is left to flush.
        unsafe {
            let _ = DisconnectNamedPipe(raw(&self.instance.handle));
        }
    }
}

/// Sends one line and, for the control pipe, reads one back.
///
/// `wait` is how long to wait for a busy pipe, and then for the line to be
/// taken. The hook passes a short one: an agent must never be slowed down by
/// a daemon that is not answering, nor by a process posing as one.
///
/// # Errors
///
/// When no daemon is listening, the server is neither elevated nor this
/// user's, or the exchange fails.
pub fn send(pipe: Pipe, line: &str, wait: Duration) -> io::Result<Option<String>> {
    send_to(&pipe.name(), pipe, line, wait)
}

/// [`send`] on the control pipe, for a caller with only `answer` left for
/// the reply. The daemon bounds its commands, but not one that hangs.
///
/// # Errors
///
/// As [`send`], and with [`io::ErrorKind::TimedOut`] past `answer`.
pub fn request(line: &str, wait: Duration, answer: Duration) -> io::Result<String> {
    let handle = open(trusted_server, &Pipe::Control.name(), Pipe::Control, wait)?;
    exchange(raw(&handle), raw(&event()?), line, wait, Some(answer))
}

fn send_to(name: &str, pipe: Pipe, line: &str, wait: Duration) -> io::Result<Option<String>> {
    send_if(trusted_server, name, pipe, line, wait)
}

/// [`send`], to a server whose process id `trusted` accepts.
fn send_if(
    trusted: impl Fn(u32) -> bool,
    name: &str,
    pipe: Pipe,
    line: &str,
    wait: Duration,
) -> io::Result<Option<String>> {
    let deadline = Instant::now() + wait;
    let handle = open(trusted, name, pipe, wait)?;
    let h = raw(&handle);
    let event = event()?;
    if pipe == Pipe::Hook {
        // A server that never reads, such as one that took the name while no
        // daemon ran, would otherwise hold the write for ever.
        write_all(h, raw(&event), line.as_bytes(), Some(Instant::now() + wait))?;
        // Until the daemon has read the line, within the same short wait,
        // so it finds this process and the agent it ran under still there
        // and can tell who sent it.
        wait_until_read(h, deadline);
        return Ok(None);
    }
    exchange(h, raw(&event), line, wait, None).map(Some)
}

/// Connects to `name` within `wait`, to a server that `trusted` accepts.
fn open(
    trusted: impl Fn(u32) -> bool,
    name: &str,
    pipe: Pipe,
    wait: Duration,
) -> io::Result<OwnedHandle> {
    // The hook asks for exactly what its access list grants the user.
    let access = match pipe {
        Pipe::Hook => FILE_WRITE_DATA.0,
        Pipe::Control => GENERIC_READ.0 | GENERIC_WRITE.0,
    };
    let handle = connect(name, access, Instant::now() + wait)?;
    // A hook's line names folders, tools and questions, so it is held back
    // from a stranger as a command is.
    if !trusted(server_of(raw(&handle))) {
        return Err(stranger());
    }
    Ok(handle)
}

/// Sends one hook line and reads the daemon's one-line answer: `wait` for a
/// free instance and for the line to be taken, then `answer` more for the
/// answer. Only for a hook that is not elevated, and only from a server the
/// control client would talk to: one of this user's, which could write the
/// backlog anyway, or an elevated one. Another account's process that took
/// the name while no daemon ran gets no word to the agent.
///
/// # Errors
///
/// When no daemon is listening, the server is neither elevated nor this
/// user's, or no whole answer came in time.
pub fn ask(line: &str, wait: Duration, answer: Duration) -> io::Result<String> {
    ask_at(&Pipe::Hook.name(), line, wait, answer)
}

fn ask_at(name: &str, line: &str, wait: Duration, answer: Duration) -> io::Result<String> {
    // Read as well as write, still within what the access list grants.
    let handle = connect(
        name,
        FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0,
        Instant::now() + wait,
    )?;
    let h = raw(&handle);
    if !trusted_server(server_of(h)) {
        return Err(stranger());
    }
    let event = event()?;
    write_all(h, raw(&event), line.as_bytes(), Some(Instant::now() + wait))?;
    let reply = read_line(h, raw(&event), Some(Instant::now() + answer), MAX_LINE)?;
    if !reply.ends_with('\n') {
        return Err(stopped());
    }
    Ok(reply)
}

/// The process serving the other end of `h`, or 0 when it cannot be told.
fn server_of(h: HANDLE) -> u32 {
    let mut server = 0u32;
    // SAFETY: server is a valid out pointer.
    let _ = unsafe { GetNamedPipeServerProcessId(h, &raw mut server) };
    server
}

/// Opens the client end of `name` with `access`, waiting for a free
/// instance until `deadline`.
fn connect(name: &str, access: u32, deadline: Instant) -> io::Result<OwnedHandle> {
    let name = to_wide(name);
    let open = || {
        // SAFETY: name is NUL terminated.
        unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                // Whoever answers may learn who the client is, never act as it.
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
    };
    let h = match open() {
        Ok(h) => h,
        Err(_) => loop {
            let left = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            // At least one: zero would mean the pipe's default wait instead.
            let ms = u32::try_from(left).unwrap_or(u32::MAX).max(1);
            // SAFETY: name is NUL terminated.
            if !unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), ms) }.as_bool() {
                // SAFETY: no arguments.
                if unsafe { GetLastError() } == ERROR_SEM_TIMEOUT {
                    return Err(busy());
                }
                return Err(not_running());
            }
            // A free instance wakes every client waiting for one, and only
            // the first to open it gets it. The others find the pipe busy
            // again and wait for the next one, until the deadline.
            match open().map_err(win32) {
                Ok(h) => break h,
                Err(e) => match os_error(&e) {
                    Some(ERROR_PIPE_BUSY) if Instant::now() < deadline => {}
                    Some(ERROR_PIPE_BUSY) => return Err(busy()),
                    Some(ERROR_FILE_NOT_FOUND) => return Err(not_running()),
                    _ => return Err(e),
                },
            }
        },
    };
    // SAFETY: h is a fresh, owned, valid handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Writes `line` to the daemon within `wait`, so a server that never reads
/// cannot hold the write, and reads its reply, which the daemon bounds, and
/// `answer` when it is given. A
/// daemon that closes its end before it reads the line stopped before it
/// answered, as one that closes it mid-reply.
fn exchange(
    handle: HANDLE,
    event: HANDLE,
    line: &str,
    wait: Duration,
    answer: Option<Duration>,
) -> io::Result<String> {
    write_all(handle, event, line.as_bytes(), Some(Instant::now() + wait)).map_err(|e| {
        match os_error(&e) {
            Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED) => stopped(),
            _ => e,
        }
    })?;
    read_reply(handle, event, answer.map(|a| Instant::now() + a))
}

/// Another account's process answers on the pipe.
fn stranger() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, NOT_THE_DAEMON)
}

/// Whether a client may talk to process `server`: an elevated one,
/// which only an administrator could have started, or one of this same
/// account, which can do nothing with a request, and learn nothing from a hook,
/// that the account could not itself. Another user's process is turned away.
fn trusted_server(server: u32) -> bool {
    process::is_elevated(server) == Some(true) || process::runs_as_this_user(server) == Some(true)
}

/// Reads the daemon's reply, which is one whole line. A line cut short means
/// the daemon exited while it answered: a broken pipe ends a read as the end
/// of the line does, and what came before it is not a reply.
fn read_reply(handle: HANDLE, event: HANDLE, deadline: Option<Instant>) -> io::Result<String> {
    let reply = read_line(handle, event, deadline, MAX_REPLY)?;
    if !reply.ends_with('\n') {
        return Err(stopped());
    }
    Ok(reply)
}

/// The daemon closed its end of the pipe before it answered.
fn stopped() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "Daifuku stopped before it answered",
    )
}

/// The pipe is there but every instance stayed taken: the daemon runs and is
/// busy, for one with opening a fleet.
fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "Daifuku is busy with another command; try again in a moment",
    )
}

/// There is no pipe to wait for.
fn not_running() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "Daifuku is not running; `daifuku doctor` says why",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

    /// A pipe name no daemon uses, different for every call.
    fn private_name() -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!(r"\\.\pipe\daifuku-test-{}-{n}", std::process::id())
    }

    fn os_error(e: &io::Error) -> Option<u32> {
        e.raw_os_error().and_then(|c| u32::try_from(c).ok())
    }

    #[test]
    fn names_are_per_session_and_distinct() {
        let (h, c) = (Pipe::Hook.name(), Pipe::Control.name());
        assert!(h.starts_with(r"\\.\pipe\daifuku-") && h.ends_with("-hook"));
        assert!(c.ends_with("-control"));
        assert_ne!(h, c);
    }

    #[test]
    fn the_elevated_daemons_control_pipe_admits_no_ordinary_user() {
        let sddl = &Pipe::Control.sddl(true);
        assert_eq!(sddl, "D:P(A;;GA;;;SY)(A;;GA;;;BA)S:(ML;;NW;;;HI)");
    }

    #[test]
    fn the_control_pipe_of_a_daemon_with_the_users_rights_admits_that_user_alone() {
        let sddl = &Pipe::Control.sddl(false);
        let sid = crate::setup::user_sid().unwrap();
        assert_eq!(
            sddl,
            &format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})S:(ML;;NWNRNX;;;ME)")
        );
        // Not every interactive or signed-in user, nor everyone.
        assert!(!sddl.contains(";IU)") && !sddl.contains(";AU)") && !sddl.contains(";WD)"));
    }

    #[test]
    fn the_hook_pipe_lets_the_user_write_through_a_medium_label() {
        let sddl = &Pipe::Hook.sddl(true);
        // FILE_GENERIC_READ and FILE_WRITE_DATA, not FILE_CREATE_PIPE_INSTANCE.
        let sid = crate::setup::user_sid().unwrap();
        assert!(sddl.contains(&format!("(A;;0x12008b;;;{sid})")));
        // Not every interactive user: only this one.
        assert!(!sddl.contains(";IU)"));
        assert!(sddl.contains("ML;;NWNRNX;;;ME"));
        // No execute, no delete, no ownership for the user.
        assert!(!sddl.contains(";GA;;;IU)"));
        assert!(&Pipe::Hook.sddl(false).contains("ML;;NWNRNX;;;ME"));
    }

    #[test]
    fn a_full_pipe_turns_away_another_server() {
        let name = private_name();
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let _held = instances_at(&name, sddl, 2).unwrap();
        let Err(e) = create(&name, sddl, false, 2) else {
            panic!("a third server instance was created");
        };
        assert_eq!(os_error(&e), Some(ERROR_PIPE_BUSY.0));
    }

    #[test]
    fn an_ordinary_process_cannot_add_a_server_to_the_hook_pipe() {
        let (open, narrow) = (private_name(), private_name());
        let (open_sddl, narrow_sddl) = (Pipe::Hook.sddl(false), Pipe::Hook.sddl(true));
        let _open = create(&open, &open_sddl, true, 4).unwrap();
        let _narrow = create(&narrow, &narrow_sddl, true, 4).unwrap();
        // Elevated, this process is an administrator, whom both lists admit.
        let (probe, attempt) = crate::test_support::as_ordinary_user(|| {
            (
                create(&open, &open_sddl, false, 4),
                create(&narrow, &narrow_sddl, false, 4),
            )
        });
        // With generic write the user may add an instance: the attempt was
        // made with the user's rights, and nothing else refused it.
        assert!(probe.is_ok(), "{probe:?}");
        let Err(e) = attempt else {
            panic!("an ordinary process added a server instance");
        };
        assert_eq!(os_error(&e), Some(ERROR_ACCESS_DENIED.0));
    }

    /// One that opened the control pipe only to read would hold it, and with
    /// it every command, until the daemon hangs up.
    #[test]
    fn a_process_below_medium_integrity_opens_neither_pipe() {
        use windows::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
        for pipe in [Pipe::Hook, Pipe::Control] {
            for access in [FILE_WRITE_DATA.0, GENERIC_READ.0, FILE_READ_ATTRIBUTES.0] {
                let name = private_name();
                let _held = create(&name, &pipe.sddl(false), true, 1).unwrap();
                let open = || connect(&name, access, Instant::now() + Duration::from_millis(50));
                let low = crate::test_support::as_low_integrity(open);
                assert!(low.is_err(), "{pipe:?} with {access:#x}");
                let ordinary = crate::test_support::as_ordinary_user(open);
                assert!(ordinary.is_ok(), "{pipe:?} with {access:#x}: {ordinary:?}");
            }
        }
    }

    #[test]
    fn a_daemon_with_the_users_rights_serves_the_control_pipe_with_the_medium_label() {
        assert!(may_serve(Pipe::Control, true, true).is_ok());
        assert!(may_serve(Pipe::Control, false, true).is_ok());
        assert!(may_serve(Pipe::Control, true, false).is_ok());
        assert!(may_serve(Pipe::Control, false, false).is_err());
        assert!(may_serve(Pipe::Hook, true, false).is_err());
        // An ordinary process cannot give a pipe the high label, and does
        // not need to for the medium one.
        let (high, medium) = (private_name(), private_name());
        let (high_made, medium_made) = crate::test_support::as_ordinary_user(|| {
            (
                create(&high, &Pipe::Control.sddl(true), true, 1),
                create(&medium, &Pipe::Control.sddl(false), true, 1),
            )
        });
        assert!(
            high_made.is_err(),
            "an ordinary process gave a pipe the high label"
        );
        assert!(medium_made.is_ok(), "{medium_made:?}");
    }

    #[test]
    fn a_control_server_of_this_user_is_answered() {
        // This process serves, so the server runs as this same account,
        // elevated or not.
        assert!(trusted_server(process::current()));
        let name = private_name();
        let mut instance = instances_at(&name, &Pipe::Control.sddl(false), 1)
            .unwrap()
            .remove(0);
        let server = std::thread::spawn(move || {
            let mut connection = instance.accept().unwrap();
            let line = connection.read_line(Duration::from_secs(2)).unwrap();
            connection
                .write_line("{\"result\":\"ok\"}\n", Duration::from_secs(2))
                .unwrap();
            line
        });
        let reply = send_to(
            &name,
            Pipe::Control,
            "{\"command\":\"status\"}\n",
            Duration::from_secs(2),
        );
        assert_eq!(reply.unwrap().as_deref(), Some("{\"result\":\"ok\"}\n"));
        assert_eq!(server.join().unwrap(), "{\"command\":\"status\"}\n");
    }

    #[test]
    fn a_daemon_that_hung_up_after_the_request_stopped_before_it_answered() {
        let name = private_name();
        let mut instance = instances_at(&name, &Pipe::Control.sddl(false), 1)
            .unwrap()
            .remove(0);
        let server = std::thread::spawn(move || {
            let mut connection = instance.accept().unwrap();
            // The daemon reads the request, then disconnects without a reply.
            connection.read_line(Duration::from_secs(2)).unwrap()
        });
        let reply = send_to(
            &name,
            Pipe::Control,
            "{\"command\":\"status\"}\n",
            Duration::from_secs(2),
        );
        assert_eq!(server.join().unwrap(), "{\"command\":\"status\"}\n");
        let e = reply.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        assert_eq!(e.to_string(), "Daifuku stopped before it answered");
    }

    /// A daemon that hangs over a command would hold `daifuku wait` past its
    /// `--timeout`.
    #[test]
    fn a_reply_with_a_deadline_is_not_waited_for_past_it() {
        let name = private_name();
        let mut instance = instances_at(&name, &Pipe::Control.sddl(false), 1)
            .unwrap()
            .remove(0);
        let (done, hold) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let mut connection = instance.accept().unwrap();
            let line = connection.read_line(Duration::from_secs(2));
            let _ = hold.recv_timeout(Duration::from_secs(10));
            line.unwrap()
        });
        let wait = Duration::from_secs(2);
        let client = open(trusted_server, &name, Pipe::Control, wait).unwrap();
        let start = Instant::now();
        let reply = exchange(
            raw(&client),
            raw(&event().unwrap()),
            "{}\n",
            wait,
            Some(Duration::from_millis(300)),
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::TimedOut);
        done.send(()).unwrap();
        assert_eq!(server.join().unwrap(), "{}\n");
    }

    #[test]
    fn a_control_server_of_another_account_is_not_answered() {
        // The System process runs as SYSTEM, not elevated as this user is.
        // From an elevated run it counts as elevated, which only an
        // administrator could have started.
        if !process::current_is_elevated() {
            assert!(!trusted_server(4));
        }
        assert!(!trusted_server(u32::MAX));
    }

    /// Another user signed in to the same PC can take the name while no
    /// daemon runs. Neither pipe's client gives such a server a word.
    #[test]
    fn a_stranger_who_took_the_name_is_told_nothing() {
        for (pipe, wait) in [
            (Pipe::Hook, Duration::from_millis(500)),
            (Pipe::Control, Duration::from_secs(2)),
        ] {
            let name = private_name();
            let mut instance = instances_at(&name, &pipe.sddl(false), 1).unwrap().remove(0);
            let server = std::thread::spawn(move || {
                instance
                    .accept()
                    .unwrap()
                    .read_line(Duration::from_secs(1))
                    .unwrap_or_default()
            });
            let asked = std::cell::Cell::new(0);
            let stranger = |server| {
                asked.set(server);
                false
            };
            let sent = send_if(stranger, &name, pipe, "{\"cwd\":\"x\"}\n", wait);
            let e = sent.unwrap_err();
            assert_eq!(asked.get(), process::current(), "the server is known");
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{pipe:?}: {e}");
            assert_eq!(e.to_string(), NOT_THE_DAEMON);
            assert_eq!(server.join().unwrap(), "", "{pipe:?}");
        }
    }

    /// A hook that asks for a task holds its instance until the answer comes.
    /// While some are held, a free instance still takes a hook that only
    /// reports, inside the 100 ms such a hook waits; with none free it is
    /// turned away, which is why the daemon makes more instances than the
    /// largest fleet has terminals.
    #[test]
    fn held_instances_leave_a_free_one_for_a_reporting_hook() {
        let name = private_name();
        let sddl = Pipe::Hook.sddl(process::current_is_elevated());
        let count = 5;
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = std::sync::Arc::new(std::sync::Mutex::new(released));
        let mut servers = Vec::new();
        for mut instance in instances_at(&name, &sddl, count).unwrap() {
            let released = std::sync::Arc::clone(&released);
            servers.push(std::thread::spawn(move || {
                let mut connection = instance.accept().unwrap();
                // A reporting hook writes its line; an asking one just waits here.
                let line = connection
                    .read_line(Duration::from_millis(300))
                    .unwrap_or_default();
                let _ = released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
                line
            }));
        }
        // Four hooks that asked and wait for their answer.
        let held: Vec<_> = (0..count - 1)
            .map(|_| {
                connect(
                    &name,
                    FILE_WRITE_DATA.0,
                    Instant::now() + Duration::from_secs(2),
                )
                .unwrap()
            })
            .collect();
        // A hook that only reports still finds the fifth instance in time.
        send_to(
            &name,
            Pipe::Hook,
            "{\"hook\":1}\n",
            Duration::from_millis(100),
        )
        .unwrap();
        // With every instance taken, the next one is turned away.
        assert!(
            send_to(
                &name,
                Pipe::Hook,
                "{\"hook\":2}\n",
                Duration::from_millis(100)
            )
            .is_err()
        );
        drop(held);
        for _ in 0..count {
            let _ = release.send(());
        }
        let lines: Vec<String> = servers.into_iter().map(|s| s.join().unwrap()).collect();
        assert!(lines.iter().any(|l| l == "{\"hook\":1}\n"), "{lines:?}");
    }

    #[test]
    fn a_hook_line_gets_through_the_narrow_access_list() {
        let name = private_name();
        let mut instance = instances_at(&name, &Pipe::Hook.sddl(true), 1)
            .unwrap()
            .remove(0);
        let server = std::thread::spawn(move || {
            instance
                .accept()
                .unwrap()
                .read_line(Duration::from_millis(500))
                .unwrap()
        });
        send_to(&name, Pipe::Hook, "{\"hook\":1}\n", Duration::from_secs(2)).unwrap();
        assert_eq!(server.join().unwrap(), "{\"hook\":1}\n");
    }

    #[test]
    fn an_ask_reads_its_answer_through_the_narrow_access_list() {
        let name = private_name();
        let mut instance = instances_at(&name, &Pipe::Hook.sddl(true), 1)
            .unwrap()
            .remove(0);
        let server = std::thread::spawn(move || {
            let mut connection = instance.accept().unwrap();
            let line = connection.read_line(Duration::from_millis(500)).unwrap();
            connection
                .write_line("{\"task\":\"t\"}\n", Duration::from_millis(500))
                .unwrap();
            line
        });
        let wait = Duration::from_secs(2);
        let answer = ask_at(&name, "{\"ask\":1}\n", wait, wait).unwrap();
        assert_eq!(server.join().unwrap(), "{\"ask\":1}\n");
        assert_eq!(answer, "{\"task\":\"t\"}\n");
    }

    #[test]
    fn a_line_from_a_client_that_hung_up_before_the_accept_is_read() {
        let name = private_name();
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let mut instance = instances_at(&name, sddl, 1).unwrap().remove(0);
        send_to(&name, Pipe::Hook, "{\"early\":1}\n", Duration::from_secs(2)).unwrap();
        let mut connection = instance.accept().unwrap();
        assert_eq!(
            connection.read_line(Duration::from_millis(500)).unwrap(),
            "{\"early\":1}\n"
        );
    }

    /// Opens `name` as a client that never writes anything.
    fn idle_client(name: &str) -> OwnedHandle {
        let name = to_wide(name);
        // SAFETY: name is NUL terminated.
        let h = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_WRITE_DATA.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        }
        .unwrap();
        // SAFETY: h is a fresh, owned, valid handle.
        unsafe { OwnedHandle::from_raw_handle(h.0) }
    }

    /// Opens `name` as the control client does, to send a request and read
    /// the reply.
    fn control_client(name: &str) -> OwnedHandle {
        let name = to_wide(name);
        // SAFETY: name is NUL terminated.
        let h = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .unwrap();
        // SAFETY: h is a fresh, owned, valid handle.
        unsafe { OwnedHandle::from_raw_handle(h.0) }
    }

    #[test]
    fn a_reply_cut_short_by_a_daemon_that_stopped_is_an_error() {
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        for (sent, whole) in [
            ("{\"result\":\"ok\"}\n", true),
            ("{\"result\":", false),
            ("", false),
        ] {
            let name = private_name();
            let server = create(&name, sddl, true, 1).unwrap();
            let client = control_client(&name);
            let written = event().unwrap();
            write_all(raw(&server), raw(&written), sent.as_bytes(), None).unwrap();
            // The daemon exits: its end is closed, and the client reads what
            // was written and then a broken pipe.
            drop(server);
            let reply = read_reply(raw(&client), raw(&event().unwrap()), None);
            if whole {
                assert_eq!(reply.unwrap(), sent);
            } else {
                let e = reply.unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{sent:?}: {e}");
            }
        }
    }

    #[test]
    fn a_reply_longer_than_a_request_is_read_whole() {
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let name = private_name();
        let server = create(&name, sddl, true, 1).unwrap();
        let client = control_client(&name);
        let sent = format!("{{\"tasks\":\"{}\"}}\n", "x".repeat(MAX_LINE));
        let reply = std::thread::scope(|s| {
            // The pipe holds 64 KiB: the write waits for the read.
            s.spawn(|| {
                let written = event().unwrap();
                write_all(raw(&server), raw(&written), sent.as_bytes(), None).unwrap();
            });
            read_reply(raw(&client), raw(&event().unwrap()), None)
        });
        assert_eq!(reply.unwrap(), sent);
    }

    #[test]
    fn a_daemon_that_hung_up_before_the_request_stopped_before_it_answered() {
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let name = private_name();
        let server = create(&name, sddl, true, 1).unwrap();
        let client = control_client(&name);
        // The daemon exits before it reads the request.
        drop(server);
        let wait = Duration::from_secs(1);
        let e = exchange(raw(&client), raw(&event().unwrap()), "{}\n", wait, None).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        assert_eq!(e.to_string(), "Daifuku stopped before it answered");
    }

    #[test]
    fn an_idle_client_does_not_hold_the_pipe() {
        let name = private_name();
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let mut instance = instances_at(&name, sddl, 1).unwrap().remove(0);
        let (lines, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            loop {
                if let Ok(mut connection) = instance.accept()
                    && let Ok(line) = connection.read_line(Duration::from_millis(500))
                    && lines.send(line).is_err()
                {
                    return;
                }
            }
        });
        let _idle = idle_client(&name);
        let sent = send_to(&name, Pipe::Hook, "{\"late\":1}\n", Duration::from_secs(3));
        assert!(sent.is_ok(), "the hook found no free instance: {sent:?}");
        let line = received.recv_timeout(Duration::from_secs(3));
        assert_eq!(line.as_deref(), Ok("{\"late\":1}\n"));
    }

    #[test]
    fn hooks_that_wait_for_the_same_instance_all_get_through() {
        let name = private_name();
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let mut instance = instances_at(&name, sddl, 1).unwrap().remove(0);
        // Holds the only instance until the server gives up on it, so every
        // hook below waits for it and all of them are woken at once.
        let _idle = idle_client(&name);
        let (lines, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            loop {
                if let Ok(mut connection) = instance.accept()
                    && let Ok(line) = connection.read_line(Duration::from_millis(500))
                    && lines.send(line).is_err()
                {
                    return;
                }
            }
        });
        let hooks: Vec<_> = (0..4)
            .map(|i| {
                let name = name.clone();
                std::thread::spawn(move || {
                    send_to(
                        &name,
                        Pipe::Hook,
                        &format!("{{\"hook\":{i}}}\n"),
                        Duration::from_secs(5),
                    )
                })
            })
            .collect();
        for hook in hooks {
            let sent = hook.join().unwrap();
            assert!(sent.is_ok(), "a hook lost the race for the pipe: {sent:?}");
        }
        let mut got: Vec<String> = (0..4)
            .map(|_| received.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        got.sort();
        let want: Vec<String> = (0..4).map(|i| format!("{{\"hook\":{i}}}\n")).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_hook_does_not_hang_on_a_server_that_never_reads() {
        let name = private_name();
        let wide = to_wide(&name);
        // A squatter with no buffer, which never accepts and never reads.
        // SAFETY: wide is NUL terminated.
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                0,
                0,
                0,
                None,
            )
        };
        assert_ne!(h, INVALID_HANDLE_VALUE);
        // SAFETY: h is a fresh, owned, valid handle.
        let _squatter = unsafe { OwnedHandle::from_raw_handle(h.0) };
        let (done, finished) = std::sync::mpsc::channel();
        let line = format!("{}\n", "x".repeat(1024 * 1024));
        std::thread::spawn(move || {
            let _ = send_to(&name, Pipe::Hook, &line, Duration::from_millis(200));
            let _ = done.send(());
        });
        assert!(finished.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn a_client_that_never_reads_its_reply_is_let_go() {
        let name = private_name();
        let sddl = &Pipe::Hook.sddl(process::current_is_elevated());
        let mut instance = instances_at(&name, sddl, 1).unwrap().remove(0);
        let _idle = idle_client(&name);
        let start = Instant::now();
        let mut connection = instance.accept().unwrap();
        let written = connection.write_line("{}\n", Duration::from_millis(300));
        drop(connection);
        assert_eq!(written.map_err(|e| e.kind()), Err(io::ErrorKind::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn both_descriptors_parse() {
        for (pipe, elevated) in [
            (Pipe::Hook, true),
            (Pipe::Hook, false),
            (Pipe::Control, true),
            (Pipe::Control, false),
        ] {
            let sddl = to_wide(&pipe.sddl(elevated));
            let mut sd = PSECURITY_DESCRIPTOR::default();
            // SAFETY: as in create().
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(sddl.as_ptr()),
                    SDDL_REVISION_1,
                    &raw mut sd,
                    None,
                )
                .unwrap();
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
    }

    #[test]
    fn sending_with_no_daemon_fails_fast() {
        // A session number no daemon uses: build the name by hand.
        let start = std::time::Instant::now();
        let r = send(Pipe::Hook, "{}\n", Duration::from_millis(50));
        // Either nothing listens (the normal case in a test run) or a real
        // daemon on this machine took the line; both are fine, slow is not.
        let _ = r;
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
