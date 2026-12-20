#[cfg(test)]
use crate::model::Config;
use std::fs;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

/// Sidecar receipts contain IDs and outcomes only, never execution environments or shell text.
#[cfg(test)]
pub fn write_private_json(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    replace_private_json(path, value).map_err(|error| error.message)
}

/// Save a document to a user-selected path without claiming neighboring files.
#[cfg(feature = "desktop")]
pub(crate) fn write_selected_json(
    path: &Path,
    value: &impl serde::Serialize,
) -> Result<(), String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("Choose an absolute path to a file".into());
    }
    replace_private_json_unique(path, value).map_err(|error| error.message)
}

/// Stage an independent owner-private file before replacing the destination.
pub(crate) fn replace_private_json_unique(
    path: &Path,
    value: &impl serde::Serialize,
) -> Result<(), PrivateWriteError> {
    let temporary = path.with_file_name(format!(".handy-write-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let file = open_private(&temporary, options)?;
    let result = write_then_replace(file, &temporary, path, |file| {
        serde_json::to_writer(file, value)
    });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) struct PrivateWriteError {
    pub(crate) message: String,
    pub(crate) replaced: bool,
}

impl PrivateWriteError {
    fn before_replace(error: impl std::fmt::Display) -> Self {
        Self {
            message: error.to_string(),
            replaced: false,
        }
    }
}

pub(crate) fn replace_private_json(
    path: &Path,
    value: &impl serde::Serialize,
) -> Result<(), PrivateWriteError> {
    let temporary = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let file = open_private(&temporary, options)?;
    write_then_replace(file, &temporary, path, |file| {
        serde_json::to_writer_pretty(file, value)
    })
}

fn open_private(path: &Path, options: fs::OpenOptions) -> Result<fs::File, PrivateWriteError> {
    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.mode(0o600);
        options
    };
    options
        .open(path)
        .map_err(PrivateWriteError::before_replace)
}

fn write_then_replace(
    mut file: fs::File,
    temporary: &Path,
    path: &Path,
    serialize: impl FnOnce(&mut fs::File) -> serde_json::Result<()>,
) -> Result<(), PrivateWriteError> {
    use std::io::Write;

    serialize(&mut file).map_err(PrivateWriteError::before_replace)?;
    file.flush().map_err(PrivateWriteError::before_replace)?;
    file.sync_all().map_err(PrivateWriteError::before_replace)?;
    drop(file);
    #[cfg(windows)]
    {
        // ReplaceFile/MoveFileEx semantics are supplied by the platform helper below.
        use std::os::windows::ffi::OsStrExt;
        let source: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0x1 | 0x8) } == 0 {
            return Err(PrivateWriteError::before_replace(
                std::io::Error::last_os_error(),
            ));
        }
    }
    #[cfg(not(windows))]
    fs::rename(temporary, path).map_err(PrivateWriteError::before_replace)?;
    sync_parent(path).map_err(|error| PrivateWriteError {
        message: error.to_string(),
        replaced: true,
    })
}

pub(crate) fn sync_parent(_path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    fs::File::open(_path.parent().unwrap())?.sync_all()?;
    Ok(())
}

#[cfg(test)]
pub struct LoadOutcome {
    pub config: Config,
    pub warning: Option<String>,
}

#[cfg(test)]
pub struct ConfigStore {
    path: PathBuf,
}

#[cfg(test)]
impl ConfigStore {
    pub fn new(app_data_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&app_data_dir).map_err(|error| error.to_string())?;
        Ok(Self {
            path: app_data_dir.join("config.v1.json"),
        })
    }

    pub fn load(&self) -> LoadOutcome {
        if let Some(config) = self.load_file(&self.path) {
            return LoadOutcome {
                config,
                warning: None,
            };
        }

        let backup = self.backup_path();
        if let Some(config) = self.load_file(&backup) {
            return LoadOutcome {
                config,
                warning: Some(
                    "Configuration was recovered from backup; the unreadable primary file will be preserved on the next save"
                        .into(),
                ),
            };
        }

        let warning = (self.path.exists() || backup.exists()).then(|| {
            "Handy could not read its configuration or backup; the files were preserved and an empty configuration was loaded"
                .into()
        });
        LoadOutcome {
            config: Config::empty(),
            warning,
        }
    }

    pub fn save(&self, config: &Config) -> Result<(), String> {
        config.validate()?;
        let bytes = serde_json::to_vec_pretty(config).map_err(|error| error.to_string())?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        if self.path.exists() {
            let destination = if self.load_file(&self.path).is_some() {
                self.backup_path()
            } else {
                self.corrupt_path()
            };
            fs::copy(&self.path, destination).map_err(|error| error.to_string())?;
        }
        if let Err(first_error) = fs::rename(&temporary, &self.path) {
            if self.path.exists() {
                fs::remove_file(&self.path).map_err(|error| error.to_string())?;
                fs::rename(&temporary, &self.path).map_err(|error| error.to_string())?;
            } else {
                return Err(first_error.to_string());
            }
        }
        Ok(())
    }

    fn backup_path(&self) -> PathBuf {
        self.path.with_extension("json.bak")
    }

    fn corrupt_path(&self) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        self.path
            .with_extension(format!("json.corrupt-{timestamp}"))
    }

    fn load_file(&self, path: &Path) -> Option<Config> {
        let config: Config = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        config.validate().ok()?;
        Some(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (ConfigStore, PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "handy-store-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        (ConfigStore::new(directory.clone()).unwrap(), directory)
    }

    #[test]
    fn fresh_store_has_no_recovery_warning() {
        let (store, directory) = store("fresh");
        assert!(store.load().warning.is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn valid_backup_is_recovered_without_overwriting_it() {
        let (store, directory) = store("backup");
        fs::write(&store.path, "invalid").unwrap();
        let valid = serde_json::to_vec(&Config::empty()).unwrap();
        fs::write(store.backup_path(), &valid).unwrap();

        let loaded = store.load();
        assert!(loaded.warning.is_some());
        store.save(&loaded.config).unwrap();

        assert!(store.load_file(&store.path).is_some());
        assert_eq!(fs::read(store.backup_path()).unwrap(), valid);
        assert!(fs::read_dir(&directory).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt-")
        }));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unreadable_primary_and_backup_load_empty_with_warning() {
        let (store, directory) = store("invalid");
        fs::write(&store.path, "invalid").unwrap();
        fs::write(store.backup_path(), "also invalid").unwrap();

        let loaded = store.load();
        assert!(loaded.warning.is_some());
        assert_eq!(loaded.config.schema_version, 1);
        fs::remove_dir_all(directory).unwrap();
    }
}
