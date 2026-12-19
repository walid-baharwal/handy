use crate::definitions::{DefinitionDocument, CONFIG_VERSION};
use crate::model::Config;
use crate::store::{replace_private_json, sync_parent, PrivateWriteError};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) struct DefinitionStore {
    primary: PathBuf,
    backup: PathBuf,
    #[cfg(test)]
    fail_directory_sync: std::sync::atomic::AtomicBool,
}

pub(crate) struct LoadedDefinitions {
    pub(crate) document: DefinitionDocument,
    pub(crate) warning: Option<String>,
}

enum FileState<T> {
    Absent,
    Invalid,
    Valid(T),
}

impl DefinitionStore {
    /// The caller holds the same owner lock used by runtime and receipt operations.
    pub(crate) fn open(directory: &Path) -> Result<(Self, LoadedDefinitions), String> {
        let store = Self {
            primary: directory.join("config.v2.json"),
            backup: directory.join("config.v2.json.bak"),
            #[cfg(test)]
            fail_directory_sync: false.into(),
        };
        let document =
            match read_document(&store.primary, CONFIG_VERSION, DefinitionDocument::validate)? {
                FileState::Valid(document) => LoadedDefinitions {
                    document,
                    warning: None,
                },
                primary => match read_document(
                    &store.backup,
                    CONFIG_VERSION,
                    DefinitionDocument::validate,
                )? {
                    FileState::Valid(document) => LoadedDefinitions {
                        document,
                        warning: Some(
                            "Definitions were recovered from the last-known-good v2 backup".into(),
                        ),
                    },
                    FileState::Absent if matches!(primary, FileState::Absent) => {
                        store.migrate(directory)?
                    }
                    _ => return Err("The v2 definitions and their backup are unreadable".into()),
                },
            };
        Ok((store, document))
    }

    fn migrate(&self, directory: &Path) -> Result<LoadedDefinitions, String> {
        let (legacy, warning) = match read_document(&directory.join("config.v1.json"), 1, Config::validate)? {
            FileState::Valid(config) => (
                config,
                Some("Definitions migrated from v1; the original configuration was preserved".into()),
            ),
            primary => match read_document(&directory.join("config.v1.json.bak"), 1, Config::validate)? {
                FileState::Valid(config) => (config, Some("Definitions were recovered from the v1 backup and migrated".into())),
                FileState::Absent if matches!(primary, FileState::Absent) => (Config::empty(), None),
                _ => return Err("The v1 configuration and its backup are unreadable; migration left them intact".into()),
            },
        };
        let document = DefinitionDocument::from_v1(legacy);
        document.validate()?;
        replace_private_json(&self.backup, &document).map_err(|error| error.message)?;
        self.publish(&document).map_err(|error| error.message)?;
        self.confirm(&document)?;
        Ok(LoadedDefinitions { document, warning })
    }

    pub(crate) fn save(&self, next: &DefinitionDocument) -> Result<(), PrivateWriteError> {
        next.validate().map_err(before_replace)?;
        if let FileState::Valid(previous) =
            read_document(&self.primary, CONFIG_VERSION, DefinitionDocument::validate)
                .map_err(before_replace)?
        {
            replace_private_json(&self.backup, &previous)
                .map_err(|error| before_replace(error.message))?;
        }
        self.publish(next)?;
        #[cfg(test)]
        if self
            .fail_directory_sync
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PrivateWriteError {
                message: "Injected directory sync failure".into(),
                replaced: true,
            });
        }
        Ok(())
    }

    fn publish(&self, document: &DefinitionDocument) -> Result<(), PrivateWriteError> {
        // Stage separately, validate the bytes written by the serializer, then publish
        // through the platform's private atomic replacement helper.
        let stage = self.primary.with_file_name("config.v2.stage.json");
        replace_private_json(&stage, document).map_err(|error| before_replace(error.message))?;
        let result = match read_document(&stage, CONFIG_VERSION, DefinitionDocument::validate)
            .map_err(before_replace)?
        {
            FileState::Valid(validated)
                if same_document(&validated, document).map_err(before_replace)? =>
            {
                replace_private_json(&self.primary, &validated)
            }
            _ => Err(before_replace(
                "The staged definition document did not verify",
            )),
        };
        let _ = fs::remove_file(stage);
        result
    }

    #[cfg(test)]
    pub(crate) fn fail_directory_sync(&self, enabled: bool) {
        self.fail_directory_sync
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn confirm(&self, expected: &DefinitionDocument) -> Result<(), String> {
        #[cfg(test)]
        if self
            .fail_directory_sync
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err("Injected directory sync failure".into());
        }
        if let FileState::Valid(observed) =
            read_document(&self.primary, CONFIG_VERSION, DefinitionDocument::validate)?
        {
            if same_document(&observed, expected)? {
                return sync_parent(&self.primary)
                    .map_err(|_| "Could not confirm definition commit durability".into());
            }
        }
        Err("The saved definition revision does not match the pending commit".into())
    }
}

fn same_document(left: &DefinitionDocument, right: &DefinitionDocument) -> Result<bool, String> {
    serde_json::to_value(left)
        .and_then(|left| serde_json::to_value(right).map(|right| left == right))
        .map_err(|_| "Could not compare staged definition data".into())
}

fn read_document<T: DeserializeOwned>(
    path: &Path,
    version: u32,
    validate: fn(&T) -> Result<(), String>,
) -> Result<FileState<T>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(FileState::Absent),
        Err(_) => return Err("Could not read the definition configuration".into()),
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Ok(FileState::Invalid),
    };
    if let Some(encoded) = value.get("schemaVersion").and_then(Value::as_u64) {
        if encoded > u64::from(version) {
            return Err(
                "This configuration needs a newer Handy version; no definitions were modified"
                    .into(),
            );
        }
        if encoded != u64::from(version) {
            return Ok(FileState::Invalid);
        }
    } else if version != 1 {
        return Ok(FileState::Invalid);
    }
    match serde_json::from_value(value) {
        Ok(document) if validate(&document).is_ok() => Ok(FileState::Valid(document)),
        _ => Ok(FileState::Invalid),
    }
}

fn before_replace(message: impl Into<String>) -> PrivateWriteError {
    PrivateWriteError {
        message: message.into(),
        replaced: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, HandyCommand, Project, TargetKind, TargetRef};
    use std::collections::HashMap;
    use uuid::Uuid;

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn legacy(root: &Path) -> Config {
        Config {
            schema_version: 1,
            projects: HashMap::from([(
                "project".into(),
                Project {
                    id: "project".into(),
                    name: "Legacy project".into(),
                    base_dir: root.to_string_lossy().into_owned(),
                    command_ids: vec!["service".into()],
                },
            )]),
            commands: HashMap::from([(
                "service".into(),
                HandyCommand {
                    id: "service".into(),
                    project_id: "project".into(),
                    name: "Service".into(),
                    command: "legacy start".into(),
                    stop_command: Some("legacy cleanup".into()),
                    status_command: Some("legacy probe".into()),
                    cwd: ".".into(),
                },
            )]),
            groups: HashMap::from([
                (
                    "inner".into(),
                    Group {
                        id: "inner".into(),
                        name: "Inner".into(),
                        targets: vec![TargetRef {
                            kind: TargetKind::Command,
                            id: "service".into(),
                        }],
                    },
                ),
                (
                    "outer".into(),
                    Group {
                        id: "outer".into(),
                        name: "Outer".into(),
                        targets: vec![TargetRef {
                            kind: TargetKind::Group,
                            id: "inner".into(),
                        }],
                    },
                ),
            ]),
        }
    }

    #[test]
    fn migrates_recovered_nested_config_and_preserves_originals_and_private_scripts() {
        let profile = Profile::new();
        let project = profile.0.join("workspace-é");
        fs::create_dir(&project).unwrap();
        let legacy = legacy(&project);
        let original = serde_json::to_vec_pretty(&legacy).unwrap();
        let primary = profile.0.join("config.v1.json");
        let backup = profile.0.join("config.v1.json.bak");
        fs::write(&primary, "corrupt legacy primary").unwrap();
        fs::write(&backup, &original).unwrap();
        fs::write(profile.0.join("config.v2.stage.json"), "unfinished stage").unwrap();
        let (_, loaded) = DefinitionStore::open(&profile.0).unwrap();
        assert!(loaded.warning.unwrap().contains("v1 backup"));
        assert_eq!(
            serde_json::to_value(loaded.document.compatibility_view()).unwrap(),
            serde_json::to_value(legacy).unwrap()
        );
        let portable = serde_json::to_string(&loaded.document.definitions).unwrap();
        assert!(!portable.contains("legacy cleanup"));
        assert!(!portable.contains("workspace-é"));
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(
            fs::read_to_string(&primary).unwrap(),
            "corrupt legacy primary"
        );
        let (_, reloaded) = DefinitionStore::open(&profile.0).unwrap();
        assert!(reloaded.warning.is_none());
        assert!(reloaded.document.local.execution["service"].approved());
    }

    #[test]
    fn abandoned_publication_uses_v2_backup_and_future_version_refuses_writes() {
        let profile = Profile::new();
        let (store, loaded) = DefinitionStore::open(&profile.0).unwrap();
        let mut next = loaded.document.clone();
        next.revision += 1;
        store.save(&next).map_err(|error| error.message).unwrap();
        fs::remove_file(&store.primary).unwrap();
        let (_, recovered) = DefinitionStore::open(&profile.0).unwrap();
        assert_eq!(recovered.document.revision, loaded.document.revision);
        assert!(recovered.warning.unwrap().contains("v2 backup"));
        let unsupported = br#"{"schemaVersion":9}"#;
        fs::write(&store.primary, unsupported).unwrap();
        assert!(DefinitionStore::open(&profile.0)
            .err()
            .unwrap()
            .contains("newer Handy"));
        assert_eq!(fs::read(&store.primary).unwrap(), unsupported);
    }

    #[test]
    fn corrupt_v2_does_not_fall_back_to_a_valid_stale_v1_document() {
        let profile = Profile::new();
        fs::write(
            profile.0.join("config.v1.json"),
            serde_json::to_vec(&legacy(&profile.0)).unwrap(),
        )
        .unwrap();
        let (store, _) = DefinitionStore::open(&profile.0).unwrap();
        fs::write(&store.primary, "corrupt primary").unwrap();
        fs::write(&store.backup, "corrupt backup").unwrap();
        assert!(DefinitionStore::open(&profile.0).is_err());
        assert_eq!(
            fs::read_to_string(&store.primary).unwrap(),
            "corrupt primary"
        );
    }
}
