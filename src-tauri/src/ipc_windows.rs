//! Windows IPC directory creation and handle-bound permission checks.
use std::fs::{File, Metadata, OpenOptions};
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::Path;
use std::ptr::{addr_of_mut, null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE},
    Security::{
        AddAccessAllowedAceEx,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        EqualSid, GetAce, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
        IsValidAcl, IsWellKnownSid, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
        SetSecurityDescriptorOwner, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL_REVISION, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        READ_CONTROL,
    },
    System::{
        SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

fn failure(stage: &str) -> String {
    format!(
        "IPC security {stage} failed (OS error {})",
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or_default()
    )
}

fn with_user<T>(action: impl FnOnce(PSID) -> Result<T, String>) -> Result<T, String> {
    // SAFETY: the aligned buffer holds TOKEN_USER and a maximum-size SID.
    // The callback consumes the SID while the buffer remains live.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(failure("open token"));
        }
        let mut buffer = [0usize; 64];
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 {
            return Err("IPC security token query failed".into());
        }
        action((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn directory(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| format!("IPC directory open failed ({:?})", e.raw_os_error()))?;
    let m = file
        .metadata()
        .map_err(|_| "IPC directory metadata unavailable")?;
    if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("Refusing a redirected IPC directory".into());
    }
    Ok(file)
}

pub(in crate::ipc) fn trusted_directory(path: &Path) -> bool {
    directory(path)
        .and_then(|file| {
            with_user(|sid| verify(file.as_raw_handle(), sid).map_err(|e| e.message()))
        })
        .is_ok()
}

pub(super) fn owner_only(file: &File, metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && with_user(|sid| verify(file.as_raw_handle(), sid).map_err(|e| e.message())).is_ok()
}

pub(in crate::ipc) fn prepare_directory(path: &Path) -> Result<(), String> {
    // Canonicalizing only the existing profile gives CreateDirectoryW a
    // verbatim Windows path without following a possible IPC junction.
    let profile = path
        .parent()
        .ok_or("Missing IPC profile")?
        .canonicalize()
        .map_err(|e| format!("IPC profile unavailable ({:?})", e.raw_os_error()))?;
    let target = profile.join(path.file_name().ok_or("Missing IPC directory name")?);
    let path = target.as_path();
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if name[..name.len() - 1].contains(&0) {
        return Err("Invalid IPC directory".into());
    }
    with_user(|sid| {
        let mut acl_storage = [0usize; 64];
        let acl = acl_storage.as_mut_ptr().cast();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let sd = addr_of_mut!(descriptor).cast();
        // SAFETY: the ACL and absolute descriptor reference aligned local storage
        // and the token SID. All three outlive the synchronous Windows calls.
        unsafe {
            if InitializeAcl(
                acl,
                std::mem::size_of_val(&acl_storage) as u32,
                ACL_REVISION,
            ) == 0
                || AddAccessAllowedAceEx(
                    acl,
                    ACL_REVISION,
                    OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                    FILE_ALL_ACCESS,
                    sid,
                ) == 0
                || InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) == 0
                || SetSecurityDescriptorOwner(sd, sid, 0) == 0
                || SetSecurityDescriptorDacl(sd, 1, acl, 0) == 0
                || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
            {
                return Err(failure("construct descriptor"));
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            if CreateDirectoryW(name.as_ptr(), &attributes) == 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                    return Err(format!(
                        "IPC directory creation failed ({:?})",
                        error.raw_os_error()
                    ));
                }
                // Reuse a private directory verbatim. Only a legacy directory
                // containing no data except a stale, disposable credential may
                // be replaced. Never propagate repaired ACLs onto an old policy.
                let existing = directory(path)?;
                match verify(existing.as_raw_handle(), sid) {
                    Ok(()) => return Ok(()),
                    Err(Problem::Grant) => {}
                    Err(problem) => return Err(problem.message()),
                }
                super::super::remove_credential(&path.join("connection.json"))?;
                drop(existing);
                // Non-recursive removal refuses any saved policy, unexpected
                // entries, or files added concurrently. Never accept a race
                // winner if protected creation fails.
                std::fs::remove_dir(path)
                    .map_err(|_| "Refusing to reuse a non-private IPC directory")?;
                if CreateDirectoryW(name.as_ptr(), &attributes) == 0 {
                    return Err(failure("create replacement directory"));
                }
            }
        }
        verify(directory(path)?.as_raw_handle(), sid).map_err(|e| e.message())
    })
}

#[derive(Debug, PartialEq)]
enum Problem {
    Query(u32),
    Owner,
    InvalidAcl,
    Grant,
    UnknownAce(u32),
}
impl Problem {
    fn message(&self) -> String {
        format!("IPC directory security check failed ({self:?})")
    }
}

fn verify(handle: HANDLE, sid: PSID) -> Result<(), Problem> {
    // SAFETY: Owner, ACL and ACE pointers belong to the OS-validated descriptor
    // until LocalFree. The caller retains both the open object and user token data.
    unsafe {
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut descriptor = null_mut();
        let error = GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if error != ERROR_SUCCESS {
            return Err(Problem::Query(error));
        }
        let result = (|| {
            if owner.is_null()
                || (EqualSid(owner, sid) == 0
                    && IsWellKnownSid(owner, WinLocalSystemSid) == 0
                    && IsWellKnownSid(owner, WinBuiltinAdministratorsSid) == 0)
            {
                return Err(Problem::Owner);
            }
            if acl.is_null() || IsValidAcl(acl) == 0 {
                return Err(Problem::InvalidAcl);
            }
            let mut granted = false;
            for i in 0..(*acl).AceCount {
                let mut ace = null_mut();
                if GetAce(acl, i.into(), &mut ace) == 0 || ace.is_null() {
                    return Err(Problem::InvalidAcl);
                }
                match u32::from((*ace.cast::<ACE_HEADER>()).AceType) {
                    ACCESS_DENIED_ACE_TYPE => continue,
                    ACCESS_ALLOWED_ACE_TYPE => {
                        let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                        if EqualSid(addr_of_mut!((*allowed).SidStart).cast(), sid) == 0 {
                            return Err(Problem::Grant);
                        }
                        granted = true;
                    }
                    other => return Err(Problem::UnknownAce(other)),
                }
            }
            if granted {
                Ok(())
            } else {
                Err(Problem::Grant)
            }
        })();
        LocalFree(descriptor);
        result
    }
}
