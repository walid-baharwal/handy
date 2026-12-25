//! Machine-local lab records. The caller holds the Handy profile owner lock.
use super::lab_resources::{LabManifest, ResourceRecord};
use super::lab_snapshots::{valid_reference, RestoreIntent, VersionReference};
use super::process_settings::LabProcessBinding;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_LAB: &str = "default";
const MAX_LABS: usize = 128;
const MAX_DOCUMENT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabError {
    InvalidId,
    InvalidName,
    UnknownLab,
    InvalidRequest,
    RequestConflict,
    SessionChanged,
    Capacity,
    ManifestConflict,
    Corrupt,
    ReadFailed,
    WriteFailed,
    WriteUnconfirmed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabRecord {
    pub lab_id: String,
    pub name: String,
    pub namespace: String,
    pub created_at: u64,
}

pub(crate) struct RecordedLabResources {
    pub lab: LabRecord,
    pub manifest: LabManifest,
    pub service_ids: std::collections::BTreeSet<String>,
    pub configured_ports: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabCreateRequest {
    pub name: String,
    pub expected_session_id: String,
    pub request_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateReceipt {
    intent: LabCreateRequest,
    lab_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    schema_version: u32,
    labs: BTreeMap<String, LabRecord>,
    manifests: BTreeMap<String, LabManifest>,
    requests: BTreeMap<String, CreateReceipt>,
    #[serde(default)]
    selections: BTreeMap<String, BTreeMap<String, VersionReference>>,
    #[serde(default)]
    process_bindings: BTreeMap<String, BTreeMap<String, LabProcessBinding>>,
    // No PID or command. Only the service and unique generation can be trusted after a crash.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    process_intents: BTreeMap<String, BTreeMap<String, String>>,
}

impl Document {
    fn fresh() -> Self {
        let default = LabRecord {
            lab_id: DEFAULT_LAB.into(),
            name: "Default".into(),
            namespace: namespace(DEFAULT_LAB),
            created_at: 0,
        };
        Self {
            schema_version: 1,
            labs: BTreeMap::from([(DEFAULT_LAB.into(), default)]),
            manifests: BTreeMap::from([(DEFAULT_LAB.into(), LabManifest::new(DEFAULT_LAB))]),
            requests: BTreeMap::new(),
            selections: BTreeMap::new(),
            process_bindings: BTreeMap::new(),
            process_intents: BTreeMap::new(),
        }
    }

    fn validate(&self) -> Result<(), LabError> {
        if self.schema_version != 1
            || self.labs.len() > MAX_LABS
            || self.labs.len() != self.manifests.len()
            || !self.labs.contains_key(DEFAULT_LAB)
            || self.requests.len() + 1 != self.labs.len()
            || self.process_intents.iter().any(|(lab, rows)| {
                !self.labs.contains_key(lab)
                    || rows
                        .values()
                        .any(|generation| Uuid::parse_str(generation).is_err())
            })
            || self.process_bindings.iter().any(|(id, bindings)| {
                !self.labs.contains_key(id)
                    || bindings.len() > 512
                    || bindings.values().any(|binding| !binding.valid())
            })
            || self.selections.iter().any(|(id, selected)| {
                !self.labs.contains_key(id)
                    || selected.len() > 512
                    || selected.values().any(|version| !valid_reference(version))
            })
        {
            return Err(LabError::Corrupt);
        }
        for (id, record) in &self.labs {
            if id != &record.lab_id
                || !valid_lab_id(id)
                || !valid_name(&record.name)
                || record.namespace != namespace(id)
                || !self
                    .manifests
                    .get(id)
                    .is_some_and(|manifest| manifest.valid_for(id))
            {
                return Err(LabError::Corrupt);
            }
        }
        let mut created = std::collections::BTreeSet::new();
        for (key, receipt) in &self.requests {
            if key != &receipt.intent.request_id
                || Uuid::parse_str(key).is_err()
                || Uuid::parse_str(&receipt.intent.expected_session_id).is_err()
                || receipt.lab_id == DEFAULT_LAB
                || !created.insert(&receipt.lab_id)
                || !self
                    .labs
                    .get(&receipt.lab_id)
                    .is_some_and(|record| record.name == receipt.intent.name)
            {
                return Err(LabError::Corrupt);
            }
        }
        Ok(())
    }
}

struct State {
    document: Document,
    unconfirmed: bool,
}

pub struct LabRecords {
    path: PathBuf,
    state: Mutex<State>,
}

impl LabRecords {
    pub fn open(profile: &Path) -> Result<Self, LabError> {
        let profile = profile.canonicalize().map_err(|_| LabError::ReadFailed)?;
        if !profile.is_dir() {
            return Err(LabError::ReadFailed);
        }
        let path = profile.join("labs-v1.json");
        let document = load(&path)?.unwrap_or_else(Document::fresh);
        document.validate()?;
        Ok(Self {
            path,
            state: Mutex::new(State {
                document,
                unconfirmed: false,
            }),
        })
    }

    pub fn list(&self) -> Result<Vec<LabRecord>, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        Ok(state.document.labs.values().cloned().collect())
    }

    pub fn inspect(&self, id: &str) -> Result<LabRecord, LabError> {
        if !valid_lab_id(id) {
            return Err(LabError::InvalidId);
        }
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        state
            .document
            .labs
            .get(id)
            .cloned()
            .ok_or(LabError::UnknownLab)
    }

    /// Allocates metadata only. Resources appear later through the manifest.
    pub fn create(
        &self,
        mut request: LabCreateRequest,
        session: &str,
    ) -> Result<LabRecord, LabError> {
        request.name = request.name.trim().to_owned();
        if !valid_name(&request.name) {
            return Err(LabError::InvalidName);
        }
        request.request_id = Uuid::parse_str(&request.request_id)
            .map_err(|_| LabError::InvalidRequest)?
            .to_string();
        request.expected_session_id = Uuid::parse_str(&request.expected_session_id)
            .map_err(|_| LabError::InvalidRequest)?
            .to_string();
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        if let Some(previous) = state.document.requests.get(&request.request_id) {
            if previous.intent != request {
                return Err(LabError::RequestConflict);
            }
            return state
                .document
                .labs
                .get(&previous.lab_id)
                .cloned()
                .ok_or(LabError::Corrupt);
        }
        if request.expected_session_id != session {
            return Err(LabError::SessionChanged);
        }
        if state.document.labs.len() >= MAX_LABS {
            return Err(LabError::Capacity);
        }
        let mut next = state.document.clone();
        let lab_id = Uuid::new_v4().simple().to_string();
        if next.labs.contains_key(&lab_id) {
            return Err(LabError::RequestConflict);
        }
        let record = LabRecord {
            namespace: namespace(&lab_id),
            name: request.name.clone(),
            created_at: epoch_millis(),
            lab_id: lab_id.clone(),
        };
        next.labs.insert(lab_id.clone(), record.clone());
        next.manifests
            .insert(lab_id.clone(), LabManifest::new(&lab_id));
        next.requests.insert(
            request.request_id.clone(),
            CreateReceipt {
                intent: request,
                lab_id,
            },
        );
        self.commit(&mut state, next)?;
        Ok(record)
    }

    pub(crate) fn recorded_resources(&self, id: &str) -> Result<RecordedLabResources, LabError> {
        if !valid_lab_id(id) {
            return Err(LabError::InvalidId);
        }
        let state = self.state.lock().unwrap();
        if state.unconfirmed {
            return Err(LabError::WriteUnconfirmed);
        }
        let document = &state.document;
        let lab = document.labs.get(id).cloned().ok_or(LabError::UnknownLab)?;
        let manifest = document
            .manifests
            .get(id)
            .cloned()
            .ok_or(LabError::Corrupt)?;
        let bindings = document.process_bindings.get(id);
        let service_ids = bindings
            .into_iter()
            .flat_map(|bindings| bindings.keys())
            .chain(
                document
                    .selections
                    .get(id)
                    .into_iter()
                    .flat_map(|selections| selections.keys()),
            )
            .cloned()
            .collect();
        let configured_ports = bindings
            .into_iter()
            .flat_map(|bindings| bindings.values())
            .map(|binding| binding.ports.len())
            .sum();
        Ok(RecordedLabResources {
            lab,
            manifest,
            service_ids,
            configured_ports,
        })
    }

    pub fn manifest(&self, id: &str) -> Result<LabManifest, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        state
            .document
            .manifests
            .get(id)
            .cloned()
            .ok_or(LabError::UnknownLab)
    }

    /// Compare-and-swap around effects. Destructive callers additionally hold
    /// the exact lab lifecycle admission guard.
    pub fn mutate_manifest<T>(
        &self,
        id: &str,
        revision: u64,
        edit: impl FnOnce(&mut BTreeMap<String, ResourceRecord>) -> Result<T, LabError>,
    ) -> Result<T, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        let mut next = state.document.clone();
        let manifest = next.manifests.get_mut(id).ok_or(LabError::UnknownLab)?;
        if manifest.revision != revision {
            return Err(LabError::ManifestConflict);
        }
        let result = edit(&mut manifest.resources)?;
        manifest.revision = manifest.revision.checked_add(1).ok_or(LabError::Capacity)?;
        next.validate()?;
        self.commit(&mut state, next)?;
        Ok(result)
    }

    pub(crate) fn process_intents(&self, lab: &str) -> Result<BTreeMap<String, String>, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        Ok(state
            .document
            .process_intents
            .get(lab)
            .cloned()
            .unwrap_or_default())
    }

    pub(crate) fn begin_process(
        &self,
        key: &crate::instance::InstanceKey,
        generation: Uuid,
    ) -> Result<(), LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        #[cfg(test)]
        if !state.document.labs.contains_key(key.lab_id()) {
            return Ok(());
        }
        let mut next = state.document.clone();
        if next
            .process_intents
            .entry(key.lab_id().into())
            .or_default()
            .insert(key.command_id().into(), generation.to_string())
            .is_some()
        {
            return Err(LabError::ManifestConflict);
        }
        next.validate()?;
        self.commit(&mut state, next)
    }

    pub(crate) fn end_process(
        &self,
        key: &crate::instance::InstanceKey,
        generation: &str,
    ) -> Result<(), LabError> {
        self.end_process_reviewed(key, generation, None)
    }

    pub(crate) fn end_process_reviewed(
        &self,
        key: &crate::instance::InstanceKey,
        generation: &str,
        revision: Option<u64>,
    ) -> Result<(), LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        let mut next = state.document.clone();
        if let Some(expected) = revision {
            if next
                .manifests
                .get(key.lab_id())
                .map(|manifest| manifest.revision)
                != Some(expected)
                || next
                    .process_intents
                    .get(key.lab_id())
                    .and_then(|rows| rows.get(key.command_id()))
                    .map(String::as_str)
                    != Some(generation)
            {
                return Err(LabError::ManifestConflict);
            }
        }
        let Some(rows) = next.process_intents.get_mut(key.lab_id()) else {
            return Ok(());
        };
        if rows.get(key.command_id()).is_none() {
            return Ok(());
        }
        if rows.remove(key.command_id()).as_deref() != Some(generation) {
            return Err(LabError::ManifestConflict);
        }
        if rows.is_empty() {
            next.process_intents.remove(key.lab_id());
        }
        self.commit(&mut state, next)
    }

    pub fn process_bindings(
        &self,
        lab_id: &str,
    ) -> Result<BTreeMap<String, LabProcessBinding>, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        if !state.document.labs.contains_key(lab_id) {
            return Err(LabError::UnknownLab);
        }
        Ok(state
            .document
            .process_bindings
            .get(lab_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn configure_process(
        &self,
        lab_id: &str,
        service_id: &str,
        expected_revision: u64,
        binding: LabProcessBinding,
    ) -> Result<(), LabError> {
        if !binding.valid() || service_id.is_empty() || service_id.len() > 128 {
            return Err(LabError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        let mut next = state.document.clone();
        let manifest = next.manifests.get_mut(lab_id).ok_or(LabError::UnknownLab)?;
        if manifest.revision != expected_revision {
            return Err(LabError::ManifestConflict);
        }
        let policy = next.process_bindings.entry(lab_id.to_owned()).or_default();
        if policy.len() >= 512 && !policy.contains_key(service_id) {
            return Err(LabError::Capacity);
        }
        policy.insert(service_id.into(), binding);
        manifest.revision = manifest.revision.checked_add(1).ok_or(LabError::Capacity)?;
        next.validate()?;
        self.commit(&mut state, next)
    }

    pub fn desired_selections(
        &self,
        lab_id: &str,
    ) -> Result<BTreeMap<String, VersionReference>, LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        if !state.document.labs.contains_key(lab_id) {
            return Err(LabError::UnknownLab);
        }
        Ok(state
            .document
            .selections
            .get(lab_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn apply_desired_restore(&self, intent: &RestoreIntent) -> Result<(), LabError> {
        let mut state = self.state.lock().unwrap();
        self.reconcile(&mut state)?;
        let mut next = state.document.clone();
        let manifest = next
            .manifests
            .get_mut(&intent.lab_id)
            .ok_or(LabError::UnknownLab)?;
        if manifest.revision != intent.expected_manifest_revision {
            return Err(LabError::ManifestConflict);
        }
        if intent.changes.is_empty() {
            return Ok(());
        }
        let selections = next.selections.entry(intent.lab_id.clone()).or_default();
        for change in &intent.changes {
            // The manifest CAS covers persisted selections. The application
            // independently revalidates the effective selection, including
            // any temporary override, against the approved preview.
            selections.insert(change.service_id.clone(), change.selected.clone());
        }
        manifest.revision = manifest.revision.checked_add(1).ok_or(LabError::Capacity)?;
        next.validate()?;
        self.commit(&mut state, next)
    }

    fn commit(&self, state: &mut State, next: Document) -> Result<(), LabError> {
        match fs::symlink_metadata(self.path.with_extension("tmp")) {
            Ok(metadata) if !metadata.is_file() => return Err(LabError::WriteFailed),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(LabError::WriteFailed),
        }
        let encoded = serde_json::to_vec_pretty(&next).map_err(|_| LabError::WriteFailed)?;
        if encoded.len() as u64 > MAX_DOCUMENT {
            return Err(LabError::Capacity);
        }
        match crate::store::replace_private_json(&self.path, &next) {
            Ok(()) => {
                state.document = next;
                Ok(())
            }
            Err(error) if error.replaced => {
                state.document = next;
                state.unconfirmed = true;
                Err(LabError::WriteUnconfirmed)
            }
            Err(_) => Err(LabError::WriteFailed),
        }
    }

    fn reconcile(&self, state: &mut State) -> Result<(), LabError> {
        if state.unconfirmed {
            crate::store::sync_parent(&self.path).map_err(|_| LabError::WriteUnconfirmed)?;
            state.document = load(&self.path)?.ok_or(LabError::Corrupt)?;
            state.document.validate()?;
            state.unconfirmed = false;
        }
        Ok(())
    }
}

fn load(path: &Path) -> Result<Option<Document>, LabError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(LabError::ReadFailed),
    };
    if !metadata.is_file() || metadata.len() > MAX_DOCUMENT {
        return Err(LabError::Corrupt);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| LabError::ReadFailed)?
        .take(MAX_DOCUMENT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LabError::ReadFailed)?;
    if bytes.len() as u64 > MAX_DOCUMENT {
        return Err(LabError::Corrupt);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| LabError::Corrupt)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 120 && !name.chars().any(char::is_control)
}

pub fn valid_lab_id(id: &str) -> bool {
    id == DEFAULT_LAB
        || (id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

pub(crate) fn namespace(id: &str) -> String {
    format!("handy-{id}")
}

pub(crate) fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_exact_create_retries_survive_reopen() {
        let profile = std::env::temp_dir().join(format!("handy-lab-record-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();
        let session = Uuid::new_v4().to_string();
        let request = LabCreateRequest {
            name: "Research".into(),
            expected_session_id: session.clone(),
            request_id: Uuid::new_v4().to_string(),
        };
        let records = LabRecords::open(&profile).unwrap();
        assert_eq!(records.list().unwrap()[0].lab_id, DEFAULT_LAB);
        let first = records.create(request.clone(), &session).unwrap();
        assert!(records
            .manifest(&first.lab_id)
            .unwrap()
            .resources
            .is_empty());
        let second = records
            .create(
                LabCreateRequest {
                    request_id: Uuid::new_v4().to_string(),
                    ..request.clone()
                },
                &session,
            )
            .unwrap();
        assert_ne!(first.lab_id, second.lab_id);
        assert_ne!(first.namespace, second.namespace);
        drop(records);
        let reopened = LabRecords::open(&profile).unwrap();
        assert_eq!(
            reopened
                .create(request.clone(), &Uuid::new_v4().to_string())
                .unwrap(),
            first
        );
        assert_eq!(
            reopened.create(
                LabCreateRequest {
                    name: "Changed".into(),
                    ..request
                },
                &session
            ),
            Err(LabError::RequestConflict)
        );
        fs::remove_dir_all(profile).unwrap();
    }
}
