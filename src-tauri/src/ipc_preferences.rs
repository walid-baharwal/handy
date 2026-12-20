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
        || !owner_only(path, &metadata)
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

pub(super) fn trusted_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && owner_only(path, &metadata))
}

#[cfg(unix)]
fn owner_only(_: &Path, metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
}

#[cfg(windows)]
fn owner_only(path: &Path, metadata: &Metadata) -> bool {
    use std::os::windows::{fs::MetadataExt, process::CommandExt};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return false;
    }
    let Some(system_root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let powershell = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let Ok(mut child) = Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
            $ErrorActionPreference = 'Stop'
            $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
            $acl = Get-Acl -LiteralPath $env:HANDY_IPC_ACL_PATH
            $owner = $acl.GetOwner([System.Security.Principal.SecurityIdentifier]).Value
            if ($owner -ne $sid.Value -and $owner -notin @('S-1-5-18', 'S-1-5-32-544')) { exit 1 }
            $allowed = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]) |
                Where-Object { $_.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow }
            if (-not $allowed) { exit 1 }
            foreach ($rule in $allowed) {
                if ($rule.IdentityReference.Value -ne $sid.Value) { exit 1 }
            }
            exit 0
        "#])
        .env("HANDY_IPC_ACL_PATH", path)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn() else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}
