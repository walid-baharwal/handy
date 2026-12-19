//! Versioned lab snapshots hold references and evidence, never runtime authority.
use super::lab_records::valid_lab_id;
use super::lab_resources::{ResourceKind, ResourceLifetime};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_SERVICES: usize = 512;
const PREVIEW_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum VersionReference {
    Unresolved {
        binding_id: String,
    },
    Worktree {
        binding_id: String,
        revision: String,
        dirty: bool,
    },
    PublishedImage {
        repository: String,
        digest: String,
        platform: String,
    },
    LocalImage {
        image_id: String,
        platform: String,
        recipe_digest: Option<String>,
        build_revision: Option<String>,
    },
    RemoteEndpoint {
        endpoint_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyReference {
    pub service_id: String,
    pub condition: DependencyCondition,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DependencyCondition {
    Started,
    Ready,
    Completed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceDeclaration {
    pub kind: ResourceKind,
    pub lifetime: ResourceLifetime,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceSnapshot {
    pub desired: VersionReference,
    pub observed: Option<VersionReference>,
    pub dependencies: BTreeSet<DependencyReference>,
    pub credential_refs: BTreeSet<String>,
    pub resource_slots: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabSnapshot {
    pub version: u32,
    pub source_lab_id: String,
    pub definition_revision: u64,
    pub manifest_revision: u64,
    pub services: BTreeMap<String, ServiceSnapshot>,
    pub resources: BTreeMap<String, ResourceDeclaration>,
}

impl LabSnapshot {
    pub fn validate(&self) -> Result<(), SnapshotError> {
        if self.version != 1
            || !valid_lab_id(&self.source_lab_id)
            || self.definition_revision == 0
            || self.manifest_revision == 0
            || self.services.len() > MAX_SERVICES
            || self.resources.len() > MAX_SERVICES
            || self.resources.keys().any(|slot| !safe_id(slot))
        {
            return Err(SnapshotError::InvalidSnapshot);
        }
        for (id, service) in &self.services {
            if !safe_id(id)
                || !valid_reference(&service.desired)
                || service
                    .observed
                    .as_ref()
                    .is_some_and(|observed| !valid_reference(observed))
                || service.credential_refs.len() > 32
                || service.resource_slots.len() > 32
                || service.dependencies.len() > MAX_SERVICES
                || service
                    .credential_refs
                    .iter()
                    .any(|reference| !safe_id(reference))
                || service
                    .resource_slots
                    .iter()
                    .any(|slot| !self.resources.contains_key(slot))
                || service.dependencies.iter().any(|dependency| {
                    &dependency.service_id == id
                        || !self.services.contains_key(&dependency.service_id)
                })
            {
                return Err(SnapshotError::InvalidSnapshot);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotError {
    InvalidSnapshot,
    InvalidSelection,
    PreviewChanged,
    Blocked,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetService {
    pub desired: VersionReference,
    pub generation_id: Option<String>,
    pub owner_ids: BTreeSet<String>,
}

pub struct TargetLab<'a> {
    pub lab_id: &'a str,
    pub config_revision: u64,
    pub manifest_revision: u64,
    pub services: &'a BTreeMap<String, TargetService>,
    /// Exact local inspections from already available inputs.
    pub available_versions: &'a BTreeSet<VersionReference>,
    pub available_credentials: &'a BTreeSet<String>,
    pub compatible_resources: &'a BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "reference", rename_all = "camelCase")]
pub enum RestoreBlocker {
    ServiceUnavailable(String),
    VersionUnavailable(VersionReference),
    DirtyWorktree(String),
    CredentialUnavailable(String),
    ResourceConflict(String),
    SharedOwners(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreChange {
    pub service_id: String,
    pub current: Option<VersionReference>,
    pub selected: VersionReference,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReview {
    pub preview_id: String,
    pub lab_id: String,
    pub config_revision: u64,
    pub manifest_revision: u64,
    pub changes: Vec<RestoreChange>,
    pub blockers: Vec<RestoreBlocker>,
    pub preserved_resource_slots: Vec<String>,
}

pub struct RestorePreview {
    review: RestoreReview,
    selected: BTreeSet<String>,
    snapshot: LabSnapshot,
    prior: BTreeMap<String, Option<TargetService>>,
    deadline: Instant,
}

impl RestorePreview {
    pub fn expired(&self) -> bool {
        self.deadline <= Instant::now()
    }

    pub fn review(&self) -> &RestoreReview {
        &self.review
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreIntent {
    pub lab_id: String,
    pub expected_config_revision: u64,
    pub expected_manifest_revision: u64,
    pub changes: Vec<RestoreChange>,
}

/// Preview only desired input references. The previously observed runtime
/// version is explanatory evidence and never grants rights or startup.
pub fn preview_restore(
    snapshot: LabSnapshot,
    selected: BTreeSet<String>,
    target: TargetLab<'_>,
) -> Result<RestorePreview, SnapshotError> {
    snapshot.validate()?;
    let (changes, blockers, prior) = evaluate(&snapshot, &selected, &target)?;
    let review = RestoreReview {
        preview_id: Uuid::new_v4().to_string(),
        lab_id: target.lab_id.into(),
        config_revision: target.config_revision,
        manifest_revision: target.manifest_revision,
        changes,
        blockers,
        preserved_resource_slots: target.compatible_resources.iter().cloned().collect(),
    };
    Ok(RestorePreview {
        review,
        selected,
        snapshot,
        prior,
        deadline: Instant::now() + PREVIEW_TTL,
    })
}

type Evaluation = (
    Vec<RestoreChange>,
    Vec<RestoreBlocker>,
    BTreeMap<String, Option<TargetService>>,
);

fn evaluate(
    snapshot: &LabSnapshot,
    selected: &BTreeSet<String>,
    target: &TargetLab<'_>,
) -> Result<Evaluation, SnapshotError> {
    if !valid_lab_id(target.lab_id)
        || target.config_revision == 0
        || target.manifest_revision == 0
        || selected.is_empty()
        || selected
            .iter()
            .any(|id| !snapshot.services.contains_key(id))
    {
        return Err(SnapshotError::InvalidSelection);
    }
    let mut changes = Vec::new();
    let mut blockers = Vec::new();
    let mut prior = BTreeMap::new();
    for id in selected {
        let desired = &snapshot.services[id];
        let current = target.services.get(id);
        prior.insert(id.clone(), current.cloned());
        if current.is_none() {
            blockers.push(RestoreBlocker::ServiceUnavailable(id.clone()));
            continue;
        }
        if current.is_some_and(|service| service.desired == desired.desired) {
            continue;
        }
        if current.is_some_and(|service| service.owner_ids.len() > 1) {
            blockers.push(RestoreBlocker::SharedOwners(id.clone()));
        }
        if let VersionReference::Worktree {
            binding_id,
            dirty: true,
            ..
        } = &desired.desired
        {
            blockers.push(RestoreBlocker::DirtyWorktree(binding_id.clone()));
        }
        if matches!(&desired.desired, VersionReference::Unresolved { .. })
            || !target.available_versions.contains(&desired.desired)
        {
            blockers.push(RestoreBlocker::VersionUnavailable(desired.desired.clone()));
        }
        for reference in desired
            .credential_refs
            .difference(target.available_credentials)
        {
            blockers.push(RestoreBlocker::CredentialUnavailable(reference.clone()));
        }
        for slot in desired
            .resource_slots
            .difference(target.compatible_resources)
        {
            blockers.push(RestoreBlocker::ResourceConflict(slot.clone()));
        }
        changes.push(RestoreChange {
            service_id: id.clone(),
            current: current.map(|service| service.desired.clone()),
            selected: desired.desired.clone(),
        });
    }
    Ok((changes, blockers, prior))
}

/// Call under lifecycle admission. This returns an exact metadata intent only:
/// it has no backend, start, pull, build, or checkout capability.
pub fn apply_restore(
    preview: RestorePreview,
    supplied_id: &str,
    target: TargetLab<'_>,
) -> Result<RestoreIntent, SnapshotError> {
    if preview.deadline <= Instant::now()
        || preview.review.preview_id != supplied_id
        || preview.review.lab_id != target.lab_id
        || preview.review.config_revision != target.config_revision
        || preview.review.manifest_revision != target.manifest_revision
    {
        return Err(SnapshotError::PreviewChanged);
    }
    let (changes, blockers, prior) = evaluate(&preview.snapshot, &preview.selected, &target)?;
    if changes != preview.review.changes || prior != preview.prior {
        return Err(SnapshotError::PreviewChanged);
    }
    if !blockers.is_empty() || !preview.review.blockers.is_empty() {
        return Err(SnapshotError::Blocked);
    }
    Ok(RestoreIntent {
        lab_id: target.lab_id.into(),
        expected_config_revision: target.config_revision,
        expected_manifest_revision: target.manifest_revision,
        changes,
    })
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(crate) fn valid_reference(reference: &VersionReference) -> bool {
    use crate::execution_bindings::image_source::{valid_platform, valid_repository, valid_sha256};
    match reference {
        VersionReference::Worktree {
            binding_id,
            revision,
            ..
        } => {
            safe_id(binding_id)
                && matches!(revision.len(), 40 | 64)
                && revision
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }
        VersionReference::PublishedImage {
            repository,
            digest,
            platform,
        } => {
            repository.len() <= 255
                && valid_repository(repository)
                && valid_sha256(digest)
                && platform.len() <= 64
                && valid_platform(platform)
        }
        VersionReference::LocalImage {
            image_id,
            platform,
            recipe_digest,
            build_revision,
        } => {
            valid_sha256(image_id)
                && platform.len() <= 64
                && valid_platform(platform)
                && match (recipe_digest, build_revision) {
                    (Some(recipe), Some(revision)) => {
                        valid_sha256(recipe)
                            && matches!(revision.len(), 40 | 64)
                            && revision
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    }
                    (None, None) => true,
                    _ => false,
                }
        }
        VersionReference::RemoteEndpoint { endpoint_id } => safe_id(endpoint_id),
        VersionReference::Unresolved { binding_id } => safe_id(binding_id),
    }
}
