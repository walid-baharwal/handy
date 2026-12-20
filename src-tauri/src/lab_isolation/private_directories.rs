//! Provision and clean up only Handy's exact private resource directories.
use super::lab_records::{namespace, LabError, LabRecords};
use super::lab_resources::{
    begin_creation, finish_creation, resolve_private_resource_directory, CleanupBackend,
    ExactResource, Observation, ResourceKind, ResourceLifetime,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MARKER: &str = ".handy-resource-owner-v1.json";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Marker {
    resource_id: String,
    backend_id: String,
    lab_id: String,
    identity: String,
}

pub fn create_private_directory(
    records: &LabRecords,
    profile: &Path,
    lab_id: &str,
    manifest_revision: u64,
    kind: ResourceKind,
    lifetime: ResourceLifetime,
    generation: &str,
    logical_slot: Option<&str>,
) -> Result<(ExactResource, PathBuf), LabError> {
    if !directory_kind(kind) {
        return Err(LabError::InvalidRequest);
    }
    let pending = begin_creation(
        records,
        lab_id,
        manifest_revision,
        kind,
        lifetime,
        generation,
        logical_slot,
    )?;
    let created = (|| {
        let root = profile.canonicalize().map_err(|_| LabError::ReadFailed)?;
        let root = ensure_directory(&root, "lab-data", false)?;
        let root = ensure_directory(&root, &namespace(lab_id), false)?;
        let path = ensure_directory(&root, &pending.intended_name, true)?;
        let metadata = fs::symlink_metadata(&path).map_err(|_| LabError::ReadFailed)?;
        let backend_id = Uuid::new_v4().simple().to_string();
        let marker = Marker {
            resource_id: pending.id.clone(),
            backend_id: backend_id.clone(),
            lab_id: lab_id.into(),
            identity: directory_identity(&metadata)?,
        };
        write_marker(&path, &marker)?;
        let actual = resolve_private_resource_directory(profile, lab_id, &pending.id)?;
        if actual != path {
            return Err(LabError::ManifestConflict);
        }
        let identity = ExactResource {
            backend_id,
            docker: None,
            network: None,
            volume: None,
            namespace: namespace(lab_id),
            lab_id: lab_id.into(),
            name: pending.intended_name.clone(),
            kind,
        };
        if !matches!(
            (PrivateDirectoryBackend { profile }).inspect(&identity),
            Observation::Exact(_)
        ) {
            return Err(LabError::ManifestConflict);
        }
        Ok((identity, path))
    })();
    let revision = manifest_revision.checked_add(1).ok_or(LabError::Capacity)?;
    if let Err(error) = &created {
        // The directory may exist after a failed marker/checkpoint. Preserve
        // it until a future explicit and independently verified recovery.
        finish_creation(records, lab_id, revision, &pending.id, None)?;
        return Err(*error);
    }
    let (identity, path) = created?;
    finish_creation(
        records,
        lab_id,
        revision,
        &pending.id,
        Some(identity.clone()),
    )?;
    Ok((identity, path))
}

pub struct PrivateDirectoryBackend<'a> {
    profile: &'a Path,
}

impl<'a> PrivateDirectoryBackend<'a> {
    pub fn new(profile: &'a Path) -> Self {
        Self { profile }
    }

    fn inspect_directory(&self, reviewed: &ExactResource) -> Result<PathBuf, Inspection> {
        if !directory_kind(reviewed.kind) || reviewed.namespace != namespace(&reviewed.lab_id) {
            return Err(Inspection::Changed);
        }
        // Resource names have a random, immutable ID suffix.
        let (_, id) = reviewed.name.rsplit_once('-').ok_or(Inspection::Changed)?;
        let root = self
            .profile
            .canonicalize()
            .map_err(|_| Inspection::Unknown)?;
        let root = checked_child(&root, "lab-data")?;
        let root = checked_child(&root, &reviewed.namespace)?;
        let path = checked_child(&root, &reviewed.name)?;
        let exact_path = resolve_private_resource_directory(self.profile, &reviewed.lab_id, id)
            .map_err(|_| Inspection::Changed)?;
        if path != exact_path {
            return Err(Inspection::Changed);
        }
        let marker_path = path.join(MARKER);
        let metadata = fs::symlink_metadata(&marker_path).map_err(|_| Inspection::Changed)?;
        if !metadata.is_file() || metadata.len() > 4096 {
            return Err(Inspection::Changed);
        }
        let mut content = Vec::new();
        fs::File::open(marker_path)
            .map_err(|_| Inspection::Unknown)?
            .take(4097)
            .read_to_end(&mut content)
            .map_err(|_| Inspection::Unknown)?;
        if content.len() > 4096 {
            return Err(Inspection::Changed);
        }
        let marker: Marker = serde_json::from_slice(&content).map_err(|_| Inspection::Changed)?;
        let metadata = fs::symlink_metadata(&path).map_err(|_| Inspection::Unknown)?;
        if marker.backend_id != reviewed.backend_id
            || marker.resource_id != id
            || marker.lab_id != reviewed.lab_id
            || directory_identity(&metadata).map_err(|_| Inspection::Unknown)? != marker.identity
        {
            return Err(Inspection::Changed);
        }
        Ok(path)
    }
}

#[derive(Clone, Copy)]
enum Inspection {
    Missing,
    Changed,
    Unknown,
}

impl CleanupBackend for PrivateDirectoryBackend<'_> {
    fn inspect(&mut self, reviewed: &ExactResource) -> Observation {
        if !directory_kind(reviewed.kind) {
            return Observation::Unavailable;
        }
        match self.inspect_directory(reviewed) {
            Ok(_) => Observation::Exact(reviewed.clone()),
            Err(Inspection::Missing) => Observation::Missing,
            Err(Inspection::Changed) => Observation::Changed,
            Err(Inspection::Unknown) => Observation::Unavailable,
        }
    }

    fn remove_exact(&mut self, reviewed: &ExactResource) -> Result<(), ()> {
        let path = match self.inspect_directory(reviewed) {
            Ok(path) => path,
            Err(Inspection::Missing) => return Ok(()),
            Err(_) => return Err(()),
        };
        // The stdlib removal does not follow symlinks inside the directory.
        fs::remove_dir_all(path).map_err(|_| ())
    }
}

fn directory_kind(kind: ResourceKind) -> bool {
    matches!(
        kind,
        ResourceKind::FixtureDirectory | ResourceKind::TemporaryDirectory
    )
}

fn checked_child(root: &Path, name: &str) -> Result<PathBuf, Inspection> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(Inspection::Changed);
    }
    let path = root.join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Inspection::Missing)
        }
        Err(_) => return Err(Inspection::Unknown),
    };
    if !metadata.is_dir() || path.canonicalize().ok().as_ref() != Some(&path) {
        return Err(Inspection::Changed);
    }
    Ok(path)
}

fn ensure_directory(root: &Path, name: &str, newly_owned: bool) -> Result<PathBuf, LabError> {
    if !newly_owned {
        match checked_child(root, name) {
            Ok(path) => return Ok(path),
            Err(Inspection::Missing) => {}
            Err(_) => return Err(LabError::ManifestConflict),
        }
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let created = root.join(name);
    match builder.create(&created) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && !newly_owned => {}
        Err(_) => return Err(LabError::ManifestConflict),
    }
    checked_child(root, name).map_err(|_| LabError::ManifestConflict)
}

fn write_marker(path: &Path, marker: &Marker) -> Result<(), LabError> {
    let path = path.join(MARKER);
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|_| LabError::WriteFailed)?;
    let body = serde_json::to_vec(marker).map_err(|_| LabError::WriteFailed)?;
    file.write_all(&body)
        .and_then(|()| file.sync_all())
        .map_err(|_| LabError::WriteFailed)?;
    crate::store::sync_parent(&path).map_err(|_| LabError::WriteUnconfirmed)
}

#[cfg(unix)]
fn directory_identity(metadata: &fs::Metadata) -> Result<String, LabError> {
    use std::os::unix::fs::MetadataExt;
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn directory_identity(metadata: &fs::Metadata) -> Result<String, LabError> {
    use std::os::windows::fs::MetadataExt;
    Ok(metadata.creation_time().to_string())
}

#[cfg(not(any(unix, windows)))]
fn directory_identity(_metadata: &fs::Metadata) -> Result<String, LabError> {
    Err(LabError::InvalidRequest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lab_isolation::lab_records::LabCreateRequest;
    use crate::lab_isolation::lab_resources::{apply_cleanup, preview_cleanup, CleanupOutcome};

    #[test]
    fn scoped_cleanup_leaves_neighbor_and_preserves_durable_data_by_default() {
        let profile = std::env::temp_dir().join(format!("handy-lab-dirs-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();
        let records = LabRecords::open(&profile).unwrap();
        let session = Uuid::new_v4().to_string();
        let make = || {
            records
                .create(
                    LabCreateRequest {
                        name: "Experiment".into(),
                        expected_session_id: session.clone(),
                        request_id: Uuid::new_v4().to_string(),
                    },
                    &session,
                )
                .unwrap()
        };
        let first = make();
        let neighbor = make();
        let create = |lab: &str, lifetime, slot: &str| {
            let revision = records.manifest(lab).unwrap().revision;
            create_private_directory(
                &records,
                &profile,
                lab,
                revision,
                ResourceKind::FixtureDirectory,
                lifetime,
                "fixture-generation",
                Some(slot),
            )
            .unwrap()
            .1
        };
        let disposable = create(&first.lab_id, ResourceLifetime::Disposable, "cache");
        let durable = create(&first.lab_id, ResourceLifetime::Durable, "store");
        let neighboring = create(&neighbor.lab_id, ResourceLifetime::Disposable, "cache");
        fs::write(neighboring.join("marker"), b"neighbor").unwrap();
        let manifest = records.manifest(&first.lab_id).unwrap();
        let preview = preview_cleanup(&manifest, false, false).unwrap();
        let id = preview.review().preview_id.clone();
        let result = apply_cleanup(
            &records,
            preview,
            &id,
            false,
            false,
            &mut PrivateDirectoryBackend::new(&profile),
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].1, CleanupOutcome::Removed);
        assert!(!disposable.exists());
        assert!(durable.is_dir());
        assert_eq!(fs::read(neighboring.join("marker")).unwrap(), b"neighbor");
        fs::remove_dir_all(profile).unwrap();
    }
}
