//! What installing needs from Windows: the user's SID, a folder only
//! administrators can change, Task Scheduler, and a delete at the next
//! restart for what uninstalling could not remove.

use std::path::Path;
use std::process::Command;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_WRITE,
    HANDLE, HLOCAL, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetSecurityInfo,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
    WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::core::{PCSTR, PCWSTR, PWSTR};

use crate::wide::{from_wide, to_wide};

/// The signed-in user's SID as a string, `S-1-5-21-...`.
#[must_use]
pub fn user_sid() -> Option<String> {
    // SAFETY: the token is closed and the SID string freed before returning;
    // the buffer is sized by the first call.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &raw mut len);
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &raw mut len,
        );
        let _ = CloseHandle(token);
        ok.ok()?;
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &raw mut s).ok()?;
        let out = from_wide(s.as_wide());
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        Some(out)
    }
}

/// The folder's access list: SYSTEM and Administrators may do anything, every
/// other user may read. Protected, so nothing is inherited from
/// `%ProgramData%`, which lets every user create files.
const FOLDER_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// Makes sure that `dir` is a folder only administrators can change: keeps one
/// that is, with everything in it, and creates one where there is none.
///
/// `%ProgramData%` lets every user create folders, so an ordinary process may
/// have made `dir` before the install, filled it with a config of its own, or
/// made it a link to somewhere else. Taking such a folder over would keep what
/// it holds, and changing the security of a link changes whatever it points
/// to. So only a real folder that an administrator owns and no one else may
/// write is kept: one this installer made before. Anything else at `dir` is
/// refused and left as it is; install renames it out of the way first. A new
/// folder has its access list from the start, so it is never open to anyone.
///
/// # Errors
///
/// When something else is at `dir`, the folder cannot be created (also when
/// something appeared there in between), or a security call is refused.
pub fn harden_dir(dir: &Path) -> std::io::Result<()> {
    match trusted(dir) {
        Ok(true) => return Ok(()),
        Ok(false) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "what is there is not locked to administrators",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Fails when anything exists at the path, so a folder someone made in the
    // meantime is never taken over.
    create_dir_with(dir, FOLDER_SDDL)
}

/// Creates the folder `dir` with the owner and access list `sddl` in place
/// from the start. Fails when anything exists at `dir`.
fn create_dir_with(dir: &Path, sddl: &str) -> std::io::Result<()> {
    let path = to_wide(&dir.to_string_lossy());
    with_descriptor(sddl, |attributes| {
        // SAFETY: the path is NUL terminated and attributes points at a live
        // descriptor.
        unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(attributes)) }
            .map_err(std::io::Error::from)
    })
}

/// Runs `f` with security attributes that carry the descriptor `sddl`.
fn with_descriptor<T>(
    sddl: &str,
    f: impl FnOnce(*const SECURITY_ATTRIBUTES) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let sddl = to_wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the string is NUL terminated; sd lives until it is freed after
    // `f` returns.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &raw mut sd,
            None,
        )
        .map_err(std::io::Error::other)?;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let r = f(&raw const attributes);
    // SAFETY: allocated by the conversion above, used by nothing after `f`.
    let _ = unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    r
}

/// The owner and access list of a file only one user's daemon writes, such
/// as the saved state, which tells what that user's agents work on.
/// Protected, so nothing comes from the data folder, which lets every user
/// read: SYSTEM and Administrators may do anything, the user `sid` may read,
/// and no one else may open it. An elevated daemon gives the file to
/// Administrators, so the user's ordinary processes can neither change it nor
/// its access list; one without rights runs as the user, who then owns and
/// may write it. Without a SID the owner stands in for the user.
#[must_use]
pub fn private_file_sddl(sid: Option<&str>, elevated: bool) -> String {
    const ADMINS: &str = "(A;;FA;;;SY)(A;;FA;;;BA)";
    match (sid, elevated) {
        (Some(sid), true) => format!("O:BAD:P{ADMINS}(A;;FR;;;{sid})"),
        (Some(sid), false) => format!("O:{sid}D:P{ADMINS}(A;;FA;;;{sid})"),
        (None, true) => format!("O:BAD:P{ADMINS}"),
        (None, false) => format!("D:P{ADMINS}(A;;FA;;;OW)"),
    }
}

/// Creates the file `path` for writing, with the owner and access list
/// `sddl` in place from the start, as [`private_file_sddl`] builds them.
///
/// # Errors
///
/// When anything exists at `path`, whose access list would stay as it is, or
/// the file cannot be created.
pub fn create_private_file(path: &Path, sddl: &str) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;

    let wide = to_wide(&path.to_string_lossy());
    let handle = with_descriptor(sddl, |attributes| {
        // SAFETY: the path is NUL terminated and attributes points at a live
        // descriptor.
        unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                Some(attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        // The code Windows set, so a file that exists reads as AlreadyExists.
        .map_err(|_| std::io::Error::last_os_error())
    })?;
    // SAFETY: a handle just opened and owned by nothing else.
    Ok(unsafe { std::fs::File::from_raw_handle(handle.0) })
}

/// Whether [`harden_dir`] would keep `dir` as it is: a real folder only
/// administrators can change. Reads, changes nothing.
///
/// # Errors
///
/// When `dir` cannot be opened, `NotFound` when there is nothing there.
pub fn is_locked(dir: &Path) -> std::io::Result<bool> {
    trusted(dir)
}

/// The config's access list as install leaves it. SYSTEM and Administrators
/// may do anything and every other user may read, as in the folder. When the
/// daemon runs with the user's own rights, `writer`, that user's SID, may
/// also read and write this one file: not delete or rename it, not change
/// its access list or owner, and not create anything next to it. An
/// elevated daemon's config gets no writer, since whoever could write it
/// could run anything as administrator.
#[must_use]
pub fn config_sddl(writer: Option<&str>) -> String {
    /// `FILE_GENERIC_READ` and `FILE_GENERIC_WRITE`, without `DELETE`,
    /// `WRITE_DAC` or `WRITE_OWNER`.
    const READ_WRITE: &str = "0x12019f";
    let admins = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;BU)";
    match writer {
        Some(sid) => format!("{admins}(A;;{READ_WRITE};;;{sid})"),
        None => admins.to_owned(),
    }
}

/// The access list of a config an uninstall keeps after `owner`, that
/// user's SID, could write it. Only SYSTEM and Administrators may change it,
/// as an elevated daemon's, but `owner` stays its owner, so the next install
/// still counts what is in it as that user's and trusts no elevation it asks
/// for. The owner rights entry cuts the owner's own rights to reading, so the
/// owner cannot give the write back to themselves.
#[must_use]
pub fn kept_config_sddl(owner: &str) -> String {
    format!("O:{owner}D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;BU)(A;;0x1200a9;;;OW)")
}

/// Whether `s` reads as a SID string and nothing else, so it cannot add an
/// entry of its own to an access list it is put into.
fn is_sid(s: &str) -> bool {
    s.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Gives the config at `file` the owner and access list [`config_sddl`]
/// builds for `writer`. The file is opened without following a link, and a
/// link or a folder there is refused, though in the locked folder only an
/// administrator could have put one.
///
/// # Errors
///
/// When `writer` is not a SID, `file` cannot be opened or is not a plain
/// file, or Windows refuses the change, as it does for a process that is not
/// elevated.
pub fn secure_config(file: &Path, writer: Option<&str>) -> std::io::Result<()> {
    if writer.is_some_and(|s| !is_sid(s)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the writer is not a SID",
        ));
    }
    set_security(file, &config_sddl(writer))
}

/// Gives the config at `file`, which an uninstall keeps, the owner and
/// access list [`kept_config_sddl`] builds for `owner`, opened as
/// [`secure_config`] opens it.
///
/// # Errors
///
/// When `owner` is not a SID, `file` cannot be opened or is not a plain
/// file, or Windows refuses the change.
pub fn keep_config(file: &Path, owner: &str) -> std::io::Result<()> {
    if !is_sid(owner) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the owner is not a SID",
        ));
    }
    set_security(file, &kept_config_sddl(owner))
}

/// Gives the plain file at `file` the owner and access list in `sddl`,
/// without following a link.
///
/// # Errors
///
/// When `file` cannot be opened or is not a plain file, or Windows refuses
/// the change.
fn set_security(file: &Path, sddl: &str) -> std::io::Result<()> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    let handle = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0 | FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(file)?;
    let attributes = handle.metadata()?.file_attributes();
    if attributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(std::io::Error::other(format!(
            "{} is not a plain file",
            file.display()
        )));
    }
    let sddl = to_wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the string is NUL terminated; owner and dacl point into sd,
    // which is freed after the call that reads them.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &raw mut sd,
            None,
        )
        .map_err(std::io::Error::other)?;
        let mut owner = PSID::default();
        let mut defaulted = windows::core::BOOL(0);
        let mut present = windows::core::BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let r = GetSecurityDescriptorOwner(sd, &raw mut owner, &raw mut defaulted)
            .and_then(|()| {
                GetSecurityDescriptorDacl(sd, &raw mut present, &raw mut dacl, &raw mut defaulted)
            })
            .map_err(std::io::Error::other)
            .and_then(|()| {
                let e = SetSecurityInfo(
                    HANDLE(handle.as_raw_handle()),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION
                        | DACL_SECURITY_INFORMATION
                        | PROTECTED_DACL_SECURITY_INFORMATION,
                    Some(owner),
                    None,
                    Some(dacl),
                    None,
                );
                if e.is_ok() {
                    Ok(())
                } else {
                    Err(std::io::Error::from_raw_os_error(
                        i32::try_from(e.0).unwrap_or(-1),
                    ))
                }
            });
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

/// Whether the config at `file` is a plain file, not a link, that only
/// administrators can change, as install leaves an elevated daemon's. Reads,
/// changes nothing.
///
/// # Errors
///
/// When `file` cannot be opened, `NotFound` when there is nothing there.
pub fn config_is_locked(file: &Path) -> std::io::Result<bool> {
    secured(file, false)
}

/// The owner and access list of the file or folder at `path`, in the SDDL
/// form [`canonical_sddl`] gives. Reads, changes nothing.
///
/// # Errors
///
/// When `path` cannot be opened or its security cannot be read.
pub fn file_sddl(path: &Path) -> std::io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    sddl_of(&file)
}

/// The accounts besides Administrators, SYSTEM and this user that may change
/// the open `file`, as [`daifuku_core::access::others_who_may_write`] says.
/// When it cannot be told, someone may.
fn others_who_may_write(file: &std::fs::File) -> Vec<String> {
    // The user as Windows writes them in a list: the built-in Administrator
    // goes by a short name there.
    let own = user_sid()
        .and_then(|sid| canonical_sddl(&format!("O:{sid}D:P")).ok())
        .and_then(|s| Some(s.strip_prefix("O:")?.split("D:").next()?.to_owned()));
    match (sddl_of(file), own) {
        (Ok(sddl), Some(own)) => daifuku_core::access::others_who_may_write(&sddl, &own),
        _ => vec!["?".to_owned()],
    }
}

/// Whether anyone but Administrators, SYSTEM and this user may change the
/// config at `file`.
///
/// # Errors
///
/// When `file` cannot be opened, `NotFound` when there is nothing there.
pub fn others_may_write(file: &Path) -> std::io::Result<bool> {
    Ok(!others_who_may_write(&std::fs::File::open(file)?).is_empty())
}

/// Reads the installed config at `file`, which says what runs as this user:
/// not one that another account may change. The access list and the text are
/// of the one file opened, so none can be put in its place in between.
///
/// # Errors
///
/// When `file` cannot be read, `NotFound` when there is nothing there, and
/// when another account may change it.
pub fn read_config(file: &Path) -> std::io::Result<Vec<u8>> {
    read_own(std::fs::File::open(file)?)
}

/// [`read_config`] for a file in a folder others may write: a link there is
/// refused, as it could lead to any file only this user may read.
///
/// # Errors
///
/// As [`read_config`], and when `file` is a link.
pub fn read_config_itself(file: &Path) -> std::io::Result<Vec<u8>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let open = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(file)?;
    if open.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "it is a link",
        ));
    }
    read_own(open)
}

/// What `open` holds, unless another account may change it.
fn read_own(mut open: std::fs::File) -> std::io::Result<Vec<u8>> {
    if !others_who_may_write(&open).is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "another account on this PC may change it, so it is not used: run `daifuku install` to make it yours",
        ));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut open, &mut bytes)?;
    Ok(bytes)
}

/// The owner and access list of the open `file`, as [`file_sddl`] gives them.
fn sddl_of(file: &std::fs::File) -> std::io::Result<String> {
    use std::os::windows::io::AsRawHandle;

    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the handle is open for the call; sd is freed after its last use.
    unsafe {
        let r = GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&raw mut sd),
        );
        if r.is_err() {
            return Err(std::io::Error::from_raw_os_error(
                i32::try_from(r.0).unwrap_or(-1),
            ));
        }
        let out = owner_and_access(sd);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        out
    }
}

/// `sddl` as [`file_sddl`] reads it back from a file that carries it. Windows
/// writes some accounts by a short name, such as `LA` for the built-in
/// Administrator, whatever form they were given in.
///
/// # Errors
///
/// When `sddl` is not a valid descriptor.
pub fn canonical_sddl(sddl: &str) -> std::io::Result<String> {
    with_descriptor(sddl, |attributes| {
        // SAFETY: attributes points at a live descriptor for the call.
        unsafe { owner_and_access(PSECURITY_DESCRIPTOR((*attributes).lpSecurityDescriptor)) }
    })
}

/// The owner and access list of the descriptor `sd` as SDDL.
///
/// # Safety
///
/// `sd` points at a valid security descriptor.
unsafe fn owner_and_access(sd: PSECURITY_DESCRIPTOR) -> std::io::Result<String> {
    let mut s = PWSTR::null();
    // SAFETY: sd is valid as the caller promises; the string is freed after
    // its last use.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut s,
            None,
        )
        .map_err(std::io::Error::other)?;
        let out = from_wide(s.as_wide());
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        Ok(out)
    }
}

/// Whether `dir` is a real folder, not a link, owned by Administrators or
/// SYSTEM, with an access list that lets no one else write, delete or change
/// it. The folder is opened without following a link, so its answer is about
/// the folder at `dir` itself.
///
/// # Errors
///
/// When `dir` cannot be opened, `NotFound` when there is nothing there.
fn trusted(dir: &Path) -> std::io::Result<bool> {
    secured(dir, true)
}

/// Whether `path` is a folder when `folder`, else a file, and in either case
/// not a link, owned by Administrators or SYSTEM, with an access list that
/// lets no one else write, delete or change it.
///
/// # Errors
///
/// When `path` cannot be opened, `NotFound` when there is nothing there.
fn secured(path: &Path, folder: bool) -> std::io::Result<bool> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    let file = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let attributes = file.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != folder
    {
        return Ok(false);
    }
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the handle is open for the call; owner and dacl point into sd,
    // which is freed after the last use of either.
    unsafe {
        let r = GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&raw mut owner),
            None,
            Some(&raw mut dacl),
            None,
            Some(&raw mut sd),
        );
        if r.is_err() {
            return Err(std::io::Error::from_raw_os_error(
                i32::try_from(r.0).unwrap_or(-1),
            ));
        }
        let ok = is_admin(owner) && !dacl.is_null() && only_admins_write(dacl);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        Ok(ok)
    }
}

/// Whether the SID is Administrators or SYSTEM.
///
/// # Safety
///
/// `sid` must point to a valid SID.
unsafe fn is_admin(sid: PSID) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
            || IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
    }
}

/// Write data, append, write extended attributes, delete a child, write
/// attributes, delete, change the access list, take ownership, and the
/// generic write and all.
const WRITE: u32 =
    0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;

/// Whether every entry of the access list that grants a right to change the
/// folder or what is in it grants it to Administrators or SYSTEM. An entry of
/// a kind this does not read counts as granting everything.
///
/// # Safety
///
/// `dacl` must point to a valid ACL.
unsafe fn only_admins_write(dacl: *mut ACL) -> bool {
    const ALLOWED: u8 = 0;
    const DENIED: u8 = 1;
    // SAFETY: as the caller promises; GetAce only hands out entries inside
    // the list, each starting with its header.
    unsafe {
        for i in 0..u32::from((*dacl).AceCount) {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, i, &raw mut ace).is_err() {
                return false;
            }
            let header = &*ace.cast::<ACE_HEADER>();
            match header.AceType {
                DENIED => {}
                ALLOWED => {
                    let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                    let sid = PSID((&raw const allowed.SidStart).cast_mut().cast());
                    if allowed.Mask & WRITE != 0 && !is_admin(sid) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    true
}

/// Has Windows delete `path`, a file or an empty folder, at the next restart,
/// before anything can run from it. Only administrators may.
///
/// # Errors
///
/// When Windows refuses.
pub fn delete_at_restart(path: &Path) -> std::io::Result<()> {
    let path = to_wide(&path.to_string_lossy());
    // SAFETY: the path is NUL terminated; no new name means delete.
    unsafe {
        MoveFileExW(
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
    .map_err(std::io::Error::from)
}

/// How the name of an installed binary starts once it was renamed aside
/// because it still ran, so a later install or uninstall can find and
/// delete it.
pub const OLD_PREFIX: &str = "daifuku-old-";

/// Deletes every file in `dir` whose name starts with [`OLD_PREFIX`], and
/// returns how many went and how many stayed: one a program still runs
/// from stays, and goes on a later try. Removing a link removes the link,
/// not what it points to.
#[must_use]
pub fn remove_old_binaries(dir: &Path) -> (usize, usize) {
    let (mut removed, mut left) = (0, 0);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let old = entry.file_name().to_string_lossy().starts_with(OLD_PREFIX);
        if !old || entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        } else {
            left += 1;
        }
    }
    (removed, left)
}

/// The name of the lock install and uninstall hold while they change the
/// installed binaries. One for the machine: the daemon of every session runs
/// from the same folder.
const INSTALLING: &str = r"Global\Daifuku.Install";

/// The install lock, held until it is dropped.
pub struct Installing(HANDLE);

impl Drop for Installing {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Takes the install lock, so that no command or hook starts the daemon
/// from the folder while it is changed: with no logon task, the next hook
/// after the daemon stopped would start it again from the old binaries.
/// `None` when Windows cannot make it, as for a process that is not
/// elevated; nothing then waits for it either.
#[must_use]
pub fn installing() -> Option<Installing> {
    let name = to_wide(INSTALLING);
    // SAFETY: the name is NUL terminated; the handle is owned by the value
    // returned.
    unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
        .ok()
        .map(Installing)
}

/// Whether an install or uninstall holds the lock now, in any session. One
/// that this process may not open is held all the same.
#[must_use]
pub fn install_running() -> bool {
    let name = to_wide(INSTALLING);
    // SAFETY: the name is NUL terminated; the handle is closed at once.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
        Ok(h) => {
            // SAFETY: just opened, not used again.
            let _ = unsafe { CloseHandle(h) };
            true
        }
        Err(e) => WIN32_ERROR::from_error(&e) == Some(ERROR_ACCESS_DENIED),
    }
}

/// Registers the task from its XML, replacing any older version.
///
/// `schtasks` reads the XML from a file, and that file is written into `dir`,
/// which must be a folder only administrators can change: in the temp folder
/// an ordinary process could swap it for a task that runs its own program.
///
/// # Errors
///
/// When `schtasks` fails; its own message is in the error.
pub fn create_task(name: &str, xml: &str, dir: &Path) -> std::io::Result<()> {
    let file = dir.join("task.xml");
    // schtasks reads the XML as UTF-16 with a byte order mark.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&file, bytes)?;
    let r = schtasks(&[
        "/Create",
        "/TN",
        name,
        "/XML",
        &file.to_string_lossy(),
        "/F",
    ]);
    let _ = std::fs::remove_file(&file);
    r
}

/// Starts the task now.
///
/// # Errors
///
/// When `schtasks` fails.
pub fn run_task(name: &str) -> std::io::Result<()> {
    schtasks(&["/Run", "/TN", name])
}

/// Deletes the task. A task that does not exist is not an error.
///
/// # Errors
///
/// When `schtasks` fails for another reason.
pub fn delete_task(name: &str) -> std::io::Result<()> {
    if !task_exists(name)? {
        return Ok(());
    }
    schtasks(&["/Delete", "/TN", name, "/F"])
}

/// Whether the task is registered.
///
/// # Errors
///
/// When Task Scheduler could not be asked, as when its service is stopped
/// or this process may not read the task.
pub fn task_exists(name: &str) -> std::io::Result<bool> {
    query_found(schtasks_output(&["/Query", "/TN", name]), &not_there())
}

/// What schtasks prints, after its own prefix, for a task that does not
/// exist: the system's message for ERROR_FILE_NOT_FOUND, or for
/// ERROR_PATH_NOT_FOUND when its folder does not exist either, in the
/// language of Windows.
fn not_there() -> Vec<String> {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
        .map(|e| e.to_hresult().message())
        .into()
}

/// What a `schtasks /Query` result says about the task: a failure that ends
/// in one of the `not_there` messages means there is none, so any other
/// failure is one.
fn query_found(result: std::io::Result<Vec<u8>>, not_there: &[String]) -> std::io::Result<bool> {
    match result {
        Ok(_) => Ok(true),
        Err(e)
            if not_there
                .iter()
                .any(|m| !m.is_empty() && e.to_string().ends_with(m.as_str())) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// The task's definition as Task Scheduler gives it back, `None` when there
/// is no such task.
///
/// # Errors
///
/// When Task Scheduler could not be asked, as for [`task_exists`].
pub fn task_xml(name: &str) -> std::io::Result<Option<String>> {
    query_xml(
        schtasks_output(&["/Query", "/TN", name, "/XML"]),
        &not_there(),
    )
}

/// What a `schtasks /Query /XML` result says: the definition, `None` when
/// [`query_found`] reads the failure as no task, else the failure.
fn query_xml(
    result: std::io::Result<Vec<u8>>,
    not_there: &[String],
) -> std::io::Result<Option<String>> {
    match result {
        Ok(out) => Ok(Some(xml_text(&out))),
        Err(e) => query_found(Err(e), not_there).map(|_| None),
    }
}

/// What `schtasks /Query /XML` wrote, as text: UTF-16 when it says so with a
/// byte order mark or looks like it, else the OEM code page.
fn xml_text(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || (bytes.len() >= 2 && bytes[1] == 0);
    if utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| u16::from_le_bytes(p))
            .collect();
        let text = String::from_utf16_lossy(&units);
        return text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    }
    oem_text(bytes)
}

fn schtasks(args: &[&str]) -> std::io::Result<()> {
    schtasks_output(args).map(drop)
}

/// Runs `schtasks` and returns what it wrote to standard output.
fn schtasks_output(args: &[&str]) -> std::io::Result<Vec<u8>> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    use std::os::windows::process::CommandExt;
    let exe = system32().join("schtasks.exe");
    let out = Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let msg = oem_text(&out.stderr).trim().to_owned();
        Err(std::io::Error::other(if msg.is_empty() {
            format!("schtasks {} failed", args[0])
        } else {
            msg
        }))
    }
}

/// What a console program such as `schtasks` wrote into a pipe, as text. It
/// writes in the OEM code page, not UTF-8, so read as UTF-8 the messages of
/// a French or a German Windows would lose every accent and umlaut. Where
/// Windows is set to use UTF-8 everywhere, that code page is UTF-8.
fn oem_text(bytes: &[u8]) -> String {
    // Declared as the `windows` crate declares it, which keeps it behind a
    // feature this crate needs for nothing else.
    windows::core::link!("kernel32.dll" "system" fn MultiByteToWideChar(codepage: u32, flags: u32, multi: PCSTR, multi_len: i32, wide: PWSTR, wide_len: i32) -> i32);
    /// `CP_OEMCP`.
    const CP_OEMCP: u32 = 1;
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(len) = i32::try_from(bytes.len()) {
        // SAFETY: both calls read `len` bytes from `bytes`; the first writes
        // nothing and returns the units the second may write into `wide`.
        unsafe {
            let multi = PCSTR(bytes.as_ptr());
            let units = MultiByteToWideChar(CP_OEMCP, 0, multi, len, PWSTR::null(), 0);
            let mut wide = vec![0u16; usize::try_from(units).unwrap_or(0)];
            if !wide.is_empty() {
                let wide_ptr = PWSTR(wide.as_mut_ptr());
                let written = MultiByteToWideChar(CP_OEMCP, 0, multi, len, wide_ptr, units);
                wide.truncate(usize::try_from(written).unwrap_or(0));
            }
            if !wide.is_empty() {
                return String::from_utf16_lossy(&wide);
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// `System32`, from the known folder rather than `%SystemRoot%`.
fn system32() -> std::path::PathBuf {
    crate::paths::system_dir().unwrap_or_else(|| r"C:\Windows\System32".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_user_has_a_sid() {
        let sid = user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
    }

    #[test]
    fn the_install_lock_is_seen_while_it_is_held() {
        // Only an elevated process may make it, as on CI and as install is.
        let Some(lock) = installing() else {
            assert!(!crate::process::current_is_elevated());
            return;
        };
        assert!(install_running());
        drop(lock);
        assert!(!install_running());
    }

    #[test]
    fn only_a_task_scheduler_cannot_find_is_a_task_that_is_not_there() {
        let not_there = not_there();
        let not_found = ERROR_FILE_NOT_FOUND.to_hresult().message();
        assert!(!not_found.is_empty());
        // As schtasks_output gives a failed schtasks: its own prefix, in the
        // language of Windows, then the system's message.
        let failed = |text: &str| Err(std::io::Error::other(text.to_owned()));
        assert!(query_found(Ok(b"TaskName ...".to_vec()), &not_there).unwrap());
        assert!(!query_found(failed(&format!("ERROR: {not_found}")), &not_there).unwrap());
        assert!(!query_found(failed(&format!("FEHLER: {not_found}")), &not_there).unwrap());
        // Nor is a task whose folder is not there, as `\Daifuku` is not until
        // an install registers a task in it.
        let no_folder = ERROR_PATH_NOT_FOUND.to_hresult().message();
        assert!(!query_found(failed(&format!("ERROR: {no_folder}")), &not_there).unwrap());
        // A stopped service or a refused read says nothing about the task.
        let denied = ERROR_ACCESS_DENIED.to_hresult().message();
        assert!(query_found(failed(&format!("ERROR: {denied}")), &not_there).is_err());
        assert!(query_found(failed("schtasks /Query failed"), &not_there).is_err());
        // Nor does a schtasks that could not be started, whose error is the
        // same code with "(os error 2)" or "(os error 3)" after it.
        for code in [2, 3] {
            let no_program = std::io::Error::from_raw_os_error(code);
            assert!(query_found(Err(no_program), &not_there).is_err());
        }
        // Without the system's message nothing reads as not found.
        assert!(query_found(failed("ERROR: "), &[String::new()]).is_err());
    }

    #[test]
    fn a_task_definition_that_could_not_be_asked_for_is_no_missing_task() {
        let not_there = not_there();
        let failed = |text: String| Err(std::io::Error::other(text));
        assert_eq!(
            query_xml(Ok(b"<Task/>".to_vec()), &not_there).unwrap(),
            Some("<Task/>".to_owned())
        );
        for e in [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND] {
            let missing = format!("ERROR: {}", e.to_hresult().message());
            assert_eq!(query_xml(failed(missing), &not_there).unwrap(), None);
        }
        let denied = format!("ERROR: {}", ERROR_ACCESS_DENIED.to_hresult().message());
        let e = query_xml(failed(denied.clone()), &not_there).unwrap_err();
        assert_eq!(e.to_string(), denied);
    }

    /// What `schtasks /Query /XML` wrote for the task an earlier install
    /// registered, `\Daifuku\Daemon`, byte for byte as it comes out of the
    /// pipe: in the OEM code page whatever the declaration says, with the
    /// CR CR LF line ends it writes. Only the SID and the account are swapped
    /// for test ones.
    const LEGACY_TASK: &[u8] = include_bytes!("../tests/fixtures/legacy-task.xml");

    #[test]
    fn an_earlier_installs_task_reads_back_with_both_its_users() {
        let xml = xml_text(LEGACY_TASK);
        assert!(xml.contains(r"<URI>\Daifuku\Daemon</URI>"), "{xml}");
        // Task Scheduler gives the principal back as the SID and the logon
        // trigger as the account, so both forms have to count as the user.
        assert_eq!(
            daifuku_core::task::task_users(&xml),
            ["S-1-5-21-1-2-3-1001", r"PC\ada"]
        );
        // The same task as UTF-16, the other way schtasks may write it.
        let wide: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(xml_text(&wide), xml);
    }

    #[test]
    fn what_schtasks_writes_is_read_in_the_oem_code_page() {
        windows::core::link!("kernel32.dll" "system" fn GetOEMCP() -> u32);
        assert_eq!(oem_text(b""), "");
        assert_eq!(oem_text(b"ERROR: no task.\r\n"), "ERROR: no task.\r\n");
        // SAFETY: no arguments.
        let page = unsafe { GetOEMCP() };
        // The US and Western European code pages, which Windows in English,
        // French or German uses, agree on these two.
        if matches!(page, 437 | 850) {
            assert_eq!(oem_text(b"Gr\x81\xE1e"), "Grüße");
        }
    }

    #[test]
    fn task_xml_reads_in_either_encoding() {
        let xml = "<UserId>S-1-5-21-1</UserId>";
        let mut bom = vec![0xFF, 0xFE];
        let mut bare = Vec::new();
        for u in xml.encode_utf16() {
            bom.extend_from_slice(&u.to_le_bytes());
            bare.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(xml_text(&bom), xml);
        assert_eq!(xml_text(&bare), xml);
        assert_eq!(xml_text(xml.as_bytes()), xml);
        assert_eq!(xml_text(b""), "");
    }

    #[test]
    fn a_folder_this_user_made_is_not_trusted_and_nothing_is_not_there() {
        let dir = std::env::temp_dir().join(format!("daifuku-trust-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert!(!trusted(&dir).unwrap());
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(
            trusted(&dir).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_link_is_judged_as_a_link_not_as_its_target() {
        // A junction, which any user may make, to a folder with a config in
        // it.
        let base = std::env::temp_dir().join(format!("daifuku-link-{}", std::process::id()));
        let target = base.join("target");
        let link = base.join("link");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("daifuku.json"), "{}").unwrap();
        let made = Command::new(system32().join("cmd.exe"))
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(!trusted(&link).unwrap());
        // Refused and left alone, and renamed as install does: the junction
        // moves, its target stays.
        let refused = harden_dir(&link).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        let aside = base.join("aside");
        std::fs::rename(&link, &aside).unwrap();
        assert!(link.symlink_metadata().is_err());
        std::fs::remove_dir(&aside).unwrap();
        assert!(target.join("daifuku.json").is_file());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Each entry of `sddl`'s access list that lets someone other than
    /// Administrators or SYSTEM change the file: their SID and the rights.
    fn writers(sddl: &str) -> Vec<(String, u32)> {
        let w = to_wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut out = Vec::new();
        // SAFETY: as in secure_config; every entry is read inside the list.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &raw mut sd,
                None,
            )
            .unwrap();
            let mut present = windows::core::BOOL(0);
            let mut defaulted = windows::core::BOOL(0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(sd, &raw mut present, &raw mut dacl, &raw mut defaulted)
                .unwrap();
            assert!(present.as_bool() && !dacl.is_null());
            for i in 0..u32::from((*dacl).AceCount) {
                let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
                GetAce(dacl, i, &raw mut ace).unwrap();
                assert_eq!(
                    (*ace.cast::<ACE_HEADER>()).AceType,
                    0,
                    "allowed entries only"
                );
                let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                let sid = PSID((&raw const allowed.SidStart).cast_mut().cast());
                if allowed.Mask & WRITE != 0 && !is_admin(sid) {
                    let mut s = PWSTR::null();
                    ConvertSidToStringSidW(sid, &raw mut s).unwrap();
                    out.push((from_wide(s.as_wide()), allowed.Mask));
                    let _ = LocalFree(Some(HLOCAL(s.0.cast())));
                }
            }
            assert_eq!(only_admins_write(dacl), out.is_empty());
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        out
    }

    #[test]
    fn an_ordinary_daemons_config_is_writable_by_its_user_alone() {
        let sid = "S-1-5-21-1-2-3-1001";
        let sddl = config_sddl(Some(sid));
        assert!(sddl.starts_with("O:BAD:P"), "{sddl}");
        let w = writers(&sddl);
        assert_eq!(w.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), [sid]);
        let mask = w[0].1;
        // Write data and append, so an editor can save in place.
        assert_eq!(mask & 0x6, 0x6, "{mask:#x}");
        // Not delete, change the access list or take ownership.
        assert_eq!(mask & (0x1_0000 | 0x4_0000 | 0x8_0000), 0, "{mask:#x}");
        assert_eq!(mask & (0x1000_0000 | 0x4000_0000), 0, "{mask:#x}");
    }

    #[test]
    fn an_elevated_daemons_config_is_writable_by_administrators_only() {
        assert_eq!(writers(&config_sddl(None)), []);
        assert_eq!(config_sddl(None), FOLDER_SDDL.replace("OICI", ""));
    }

    #[test]
    fn only_a_sid_is_taken_as_the_writer() {
        assert!(is_sid("S-1-5-21-1-2-3-1001"));
        assert!(!is_sid("S-1-5-21-1)(A;;FA;;;WD"));
        assert!(!is_sid("S-1-"));
        assert!(!is_sid("S-1-5--1"));
        assert!(!is_sid("BU"));
        let file = std::env::temp_dir().join(format!("daifuku-sid-{}.json", std::process::id()));
        std::fs::write(&file, "{}").unwrap();
        let e = secure_config(&file, Some("WD")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_config_is_read_only_while_nobody_else_may_change_it() {
        let file = std::env::temp_dir().join(format!("daifuku-others-{}.json", std::process::id()));
        let sid = user_sid().unwrap();
        for (more, read) in [("", true), ("(A;;FR;;;WD)", true), ("(A;;FW;;;WD)", false)] {
            let _ = std::fs::remove_file(&file);
            let sddl = format!("{}{more}", private_file_sddl(Some(&sid), false));
            let mut made = create_private_file(&file, &sddl).unwrap();
            std::io::Write::write_all(&mut made, b"{}").unwrap();
            drop(made);
            assert_eq!(others_may_write(&file).unwrap(), !read, "{more}");
            match read_config(&file) {
                Ok(bytes) => assert!(read && bytes == b"{}", "{more}"),
                Err(e) => {
                    assert!(!read, "{more}: {e}");
                    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
                }
            }
        }
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            read_config(&file).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_config_this_user_made_is_not_locked_and_a_folder_is_no_config() {
        let base = std::env::temp_dir().join(format!("daifuku-config-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let file = base.join("daifuku.json");
        std::fs::write(&file, "{}").unwrap();
        // Unelevated this user owns it; elevated it inherits the temp
        // folder's access list, which lets this user write.
        assert!(!config_is_locked(&file).unwrap());
        assert!(!config_is_locked(&base).unwrap());
        assert!(secure_config(&base, None).is_err());
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(
            config_is_locked(&file).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_config_secured_for_its_user_is_open_and_without_a_writer_locked() {
        // Setting the owner to Administrators needs an elevated process, as
        // install is and as CI runs the tests.
        if !crate::process::current_is_elevated() {
            return;
        }
        let file = std::env::temp_dir().join(format!("daifuku-secure-{}.json", std::process::id()));
        std::fs::write(&file, "{}").unwrap();
        let sid = user_sid().unwrap();
        secure_config(&file, Some(&sid)).unwrap();
        assert!(!config_is_locked(&file).unwrap());
        secure_config(&file, None).unwrap();
        assert!(config_is_locked(&file).unwrap());
        std::fs::remove_file(&file).unwrap();
    }

    /// The owner `sddl` names, as a SID string.
    fn owner_of(sddl: &str) -> String {
        let w = to_wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: as in secure_config; the owner points into sd.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &raw mut sd,
                None,
            )
            .unwrap();
            let mut owner = PSID::default();
            let mut defaulted = windows::core::BOOL(0);
            GetSecurityDescriptorOwner(sd, &raw mut owner, &raw mut defaulted).unwrap();
            let mut s = PWSTR::null();
            ConvertSidToStringSidW(owner, &raw mut s).unwrap();
            let out = from_wide(s.as_wide());
            let _ = LocalFree(Some(HLOCAL(s.0.cast())));
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            out
        }
    }

    #[test]
    fn a_kept_config_is_writable_by_administrators_only_and_stays_its_users() {
        let sid = "S-1-5-21-1-2-3-1001";
        let sddl = kept_config_sddl(sid);
        assert!(sddl.contains("D:P"), "{sddl}");
        assert_eq!(writers(&sddl), []);
        assert_eq!(owner_of(&sddl), sid);
        // The owner may read it and do nothing else.
        assert!(sddl.ends_with("(A;;0x1200a9;;;OW)"), "{sddl}");
        let e = keep_config(Path::new("daifuku.json"), "S-1-5-21-1)(A;;FA;;;WD").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_kept_config_is_not_locked_and_its_owner_cannot_change_it() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = std::env::temp_dir().join(format!("daifuku-kept-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let file = base.join("daifuku.json");
        std::fs::write(&file, "{}").unwrap();
        keep_config(&file, &user_sid().unwrap()).unwrap();
        // Owned by this user, so an install still counts it as theirs.
        assert!(!config_is_locked(&file).unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
        if crate::process::current_is_elevated() {
            secure_config(&file, None).unwrap();
            assert!(config_is_locked(&file).unwrap());
        } else {
            let denied = |access: u32| {
                std::fs::OpenOptions::new()
                    .access_mode(access)
                    .open(&file)
                    .unwrap_err()
                    .kind()
            };
            assert_eq!(denied(0x2), std::io::ErrorKind::PermissionDenied);
            assert_eq!(denied(WRITE_DAC.0), std::io::ErrorKind::PermissionDenied);
            assert_eq!(denied(WRITE_OWNER.0), std::io::ErrorKind::PermissionDenied);
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_private_file_descriptor_lets_in_only_its_user_and_the_administrators() {
        let sid = "S-1-5-21-1-2-3-1001";
        assert_eq!(
            private_file_sddl(Some(sid), true),
            "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;S-1-5-21-1-2-3-1001)"
        );
        assert_eq!(
            private_file_sddl(Some(sid), false),
            "O:S-1-5-21-1-2-3-1001D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;S-1-5-21-1-2-3-1001)"
        );
        for (sid, elevated) in [
            (Some(sid), true),
            (Some(sid), false),
            (None, true),
            (None, false),
        ] {
            let sddl = private_file_sddl(sid, elevated);
            assert!(sddl.contains("D:P("), "protected: {sddl}");
            for other in [";BU)", ";WD)", ";AU)", ";IU)", ";BG)"] {
                assert!(!sddl.contains(other), "{other} in {sddl}");
            }
            assert_eq!(sddl.starts_with("O:BA"), elevated, "{sddl}");
            with_descriptor(&sddl, |_| Ok(())).unwrap();
        }
    }

    #[test]
    fn an_access_list_reads_back_with_the_short_names_windows_writes() {
        // CI runs as the built-in Administrator, which Windows writes as LA
        // even when it was given by its full SID.
        let short = "O:LAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;LA)";
        assert_eq!(canonical_sddl(short).unwrap(), short);
        let once = canonical_sddl(&private_file_sddl(user_sid().as_deref(), false)).unwrap();
        assert_eq!(canonical_sddl(&once).unwrap(), once);
        assert!(canonical_sddl("O:nobody").is_err());
    }

    #[test]
    fn a_private_file_takes_nothing_from_a_folder_every_user_may_read() {
        let dir = std::env::temp_dir().join(format!("daifuku-readable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sid = user_sid().unwrap();
        // The data folder's access list, owned by this user, as a test may
        // not give a folder to Administrators.
        create_dir_with(
            &dir,
            &format!("O:{sid}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})(A;OICI;0x1200a9;;;BU)"),
        )
        .unwrap();
        let plain = dir.join("plain.json");
        std::fs::write(&plain, "{}").unwrap();
        assert!(file_sddl(&plain).unwrap().contains(";;;BU)"));

        let private = dir.join("private.json");
        let sddl = private_file_sddl(Some(&sid), false);
        let mut f = create_private_file(&private, &sddl).unwrap();
        std::io::Write::write_all(&mut f, b"{}").unwrap();
        drop(f);
        let written = canonical_sddl(&sddl).unwrap();
        assert_eq!(file_sddl(&private).unwrap(), written);
        assert_eq!(std::fs::read_to_string(&private).unwrap(), "{}");
        // Moved over another file, as a save is, it keeps its own list.
        std::fs::rename(&private, &plain).unwrap();
        assert_eq!(file_sddl(&plain).unwrap(), written);
        assert_eq!(
            create_private_file(&plain, &sddl).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        // Only an elevated process may give a file to Administrators, as the
        // installed daemon does; CI runs its tests elevated.
        if crate::process::current_is_elevated() {
            let given = dir.join("elevated.json");
            let sddl = private_file_sddl(Some(&sid), true);
            drop(create_private_file(&given, &sddl).unwrap());
            assert_eq!(file_sddl(&given).unwrap(), canonical_sddl(&sddl).unwrap());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_folder_descriptor_parses_and_admits_no_ordinary_writer() {
        assert!(FOLDER_SDDL.contains("D:P"), "protected");
        assert!(FOLDER_SDDL.starts_with("O:BA"), "owned by Administrators");
        assert!(!FOLDER_SDDL.contains("FA;;;BU") && !FOLDER_SDDL.contains(";;;WD)"));
        let w = to_wide(FOLDER_SDDL);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: as in harden_dir.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &raw mut sd,
                None,
            )
            .unwrap();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
    }

    /// A file a program still holds stays and goes on a later try; files of
    /// other names are never touched.
    #[test]
    fn old_binaries_go_once_nothing_holds_them() {
        use std::os::windows::fs::OpenOptionsExt;
        /// `FILE_SHARE_READ`.
        const FILE_SHARE_READ: u32 = 1;
        let dir = std::env::temp_dir().join(format!("daifuku-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let held = dir.join(format!("{OLD_PREFIX}7-daifuku.exe"));
        let free = dir.join(format!("{OLD_PREFIX}7-daifukud.exe"));
        let other = dir.join("daifuku.exe");
        for f in [&held, &free, &other] {
            std::fs::write(f, "MZ").unwrap();
        }
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&held)
            .unwrap();

        let first = remove_old_binaries(&dir);
        let after_first = (held.is_file(), free.exists());
        drop(hold);
        let second = remove_old_binaries(&dir);
        let after_second = held.exists();
        let other_stayed = other.is_file();
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(first, (1, 1));
        assert_eq!(after_first, (true, false));
        assert_eq!(second, (1, 0));
        assert!(!after_second && other_stayed);
        assert_eq!(
            remove_old_binaries(&dir),
            (0, 0),
            "no folder, nothing to do"
        );
    }
}
