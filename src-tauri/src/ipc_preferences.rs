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
#[path = "ipc_windows.rs"]
mod windows;
#[cfg(windows)]
use windows::owner_only;
#[cfg(windows)]
pub(super) use windows::{prepare_directory, trusted_directory};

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

#[cfg(all(windows, test))]
mod windows_regression {
    use super::*;
    use std::process::Command;

    #[test]
    fn public_ipc_directory_with_policy_is_never_repaired_into_a_trusted_grant() {
        let profile = std::env::temp_dir().join(format!("Handy ACL {}", uuid::Uuid::new_v4()));
        let dir = profile.join("ipc");
        fs::create_dir_all(&dir).unwrap();
        let file = PreferencesFile::new(&dir);
        let policy = br#"{"enabled":true,"definitionEdits":true,"fullAgentControl":true}"#;
        fs::write(&file.0, policy).unwrap();
        assert!(Command::new("icacls.exe")
            .arg(&dir)
            .args(["/grant", "*S-1-1-0:R", "/q"])
            .status()
            .unwrap()
            .success());
        assert!(super::super::private_directory(&dir).is_err());
        assert!(file.load().is_err());
        assert_eq!(fs::read(&file.0).unwrap(), policy);
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn new_private_directory_retains_saved_access_and_rejects_reopened_public_files() {
        let profile = std::env::temp_dir().join(format!("Handy ACL {}", uuid::Uuid::new_v4()));
        let dir = profile.join("ipc");
        fs::create_dir(&profile).unwrap();
        super::super::private_directory(&dir).unwrap();
        let file = PreferencesFile::new(&dir);
        let policy = AccessPreferences {
            enabled: true,
            full_agent_control: true,
            ..Default::default()
        };
        file.save(&policy).unwrap();
        super::super::private_directory(&dir).unwrap();
        assert!(file.load().unwrap() == policy);
        assert!(Command::new("icacls.exe")
            .arg(&file.0)
            .args(["/grant", "*S-1-1-0:R", "/q"])
            .status()
            .unwrap()
            .success());
        super::super::private_directory(&dir).unwrap();
        assert!(file.load().is_err());
        fs::remove_dir_all(profile).unwrap();
    }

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
