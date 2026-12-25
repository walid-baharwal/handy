//! Owner-selected access policy. Session credentials live in a separate file.
use serde::{Deserialize, Serialize};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 256;

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AccessPreferences {
    pub enabled: bool,
    pub definition_edits: bool,
    pub full_agent_control: bool,
}

pub(super) struct PreferencesFile(PathBuf);

impl PreferencesFile {
    pub fn new(directory: &Path) -> Self {
        Self(directory.join("access.v1.json"))
    }

    pub fn load(&self) -> Result<AccessPreferences, String> {
        match fs::symlink_metadata(&self.0) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(AccessPreferences::default())
            }
            _ => self.load_private().ok_or_else(|| {
                "Saved automation settings could not be verified. Local automation was left off."
                    .into()
            }),
        }
    }

    fn load_private(&self) -> Option<AccessPreferences> {
        let bytes = read_private_file(&self.0, MAX_BYTES)?;
        let preferences: AccessPreferences = serde_json::from_slice(&bytes).ok()?;
        if !preferences.enabled && (preferences.definition_edits || preferences.full_agent_control)
        {
            return None;
        }
        Some(preferences)
    }

    pub fn save(&self, preferences: &AccessPreferences) -> Result<(), String> {
        if !self.0.parent().is_some_and(trusted_directory) {
            return Err("Automation settings directory is not private".into());
        }
        crate::store::replace_private_json_unique(&self.0, preferences)
            .map_err(|_| "Could not save automation access preferences".into())
    }

    pub fn clear(&self) -> Result<(), String> {
        match fs::remove_file(&self.0) {
            Ok(()) => crate::store::sync_parent(&self.0),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                crate::store::sync_parent(&self.0)
            }
            Err(error) => Err(error),
        }
        .map_err(|_| "Could not durably remove automation access preferences".into())
    }
}

pub(super) fn read_private_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.len() > max_bytes
        || !owner_only(&file, &metadata)
        || !trusted_directory(path.parent()?)
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    Some(bytes)
}

#[cfg(windows)]
pub(super) fn trusted_directory(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
        .is_ok_and(|file| {
            file.metadata()
                .is_ok_and(|m| m.is_dir() && owner_only(&file, &m))
        })
}

#[cfg(unix)]
pub(super) fn trusted_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir() && private_mode(&metadata))
}

#[cfg(unix)]
fn owner_only(_: &fs::File, metadata: &Metadata) -> bool {
    private_mode(metadata)
}

#[cfg(unix)]
fn private_mode(metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
}

#[cfg(windows)]
fn owner_only(file: &fs::File, metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    const REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & REPARSE_POINT == 0 && private_acl(file.as_raw_handle())
}

// Query the same handle used for reads. Windows PowerShell's path provider
// can reject canonical (verbatim) paths, and starting it per check also races
// the launcher's short deadline under concurrent startup.
#[cfg(windows)]
fn private_acl(handle: windows_sys::Win32::Foundation::HANDLE) -> bool {
    use std::ptr::{addr_of_mut, null_mut};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS},
        Security::{
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            EqualSid, GetAce, GetTokenInformation, IsValidAcl, IsWellKnownSid, TokenUser,
            WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER,
            DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
        },
        System::{
            SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    // SAFETY: the live process token is queried into an aligned buffer large
    // enough for TOKEN_USER and a maximum-sized SID. Owner, ACL, and ACE pointers
    // belong to the OS-validated descriptor until the single LocalFree below.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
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
            return false;
        }
        let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut descriptor = null_mut();
        if GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let private = (|| {
            if owner.is_null()
                || acl.is_null()
                || IsValidAcl(acl) == 0
                || (EqualSid(owner, sid) == 0
                    && IsWellKnownSid(owner, WinLocalSystemSid) == 0
                    && IsWellKnownSid(owner, WinBuiltinAdministratorsSid) == 0)
            {
                return false;
            }
            let mut granted = false;
            for i in 0..(*acl).AceCount {
                let mut ace = null_mut();
                if GetAce(acl, i.into(), &mut ace) == 0 || ace.is_null() {
                    return false;
                }
                match u32::from((*ace.cast::<ACE_HEADER>()).AceType) {
                    ACCESS_DENIED_ACE_TYPE => continue,
                    ACCESS_ALLOWED_ACE_TYPE => {
                        let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                        if EqualSid(addr_of_mut!((*allowed).SidStart).cast(), sid) == 0 {
                            return false;
                        }
                        granted = true;
                    }
                    // Do not accept other forms of grants we cannot verify.
                    _ => return false,
                }
            }
            granted
        })();
        LocalFree(descriptor);
        private
    }
}

#[cfg(all(windows, test))]
mod windows_regression {
    use super::*;
    use std::process::Command;

    #[test]
    fn private_acl_accepts_inherited_owner_only_files_and_rejects_extra_readers() {
        let profile = std::env::temp_dir().join(format!("Handy test Å [{}]", uuid::Uuid::new_v4()));
        let directory = profile.join("ipc");
        fs::create_dir_all(&directory).unwrap();
        super::super::private_directory(&directory).unwrap();
        let directory = directory.canonicalize().unwrap();
        assert!(trusted_directory(&directory));
        let file = PreferencesFile::new(&directory);
        let policy = AccessPreferences {
            enabled: true,
            ..Default::default()
        };
        file.save(&policy).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert!(file.load().unwrap() == policy));
            }
        });
        // The only data in this disposable file is a synthetic boolean policy.
        assert!(Command::new("icacls.exe")
            .arg(&file.0)
            .args(["/grant", "*S-1-1-0:R"])
            .status()
            .unwrap()
            .success());
        assert!(file.load().is_err());
        fs::remove_dir_all(profile).unwrap();
    }
}
