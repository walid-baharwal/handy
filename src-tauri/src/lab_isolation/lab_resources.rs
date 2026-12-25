//! Exact resource claims and fail-closed cleanup planning.
use super::lab_records::{namespace, valid_lab_id, LabError, LabRecords};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_RESOURCES: usize = 1024;
const CLEANUP_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceKind {
    FixtureDirectory,
    TemporaryDirectory,
    DockerVolume,
    DockerContainer,
    DockerNetwork,
    ComposeService,
    ComposeProject,
    TestPrefix,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceLifetime {
    Disposable,
    Durable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExactResource {
    pub backend_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<crate::execution_bindings::docker_lifecycle::DurableDockerIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<crate::execution_bindings::docker_network::NetworkIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<crate::execution_bindings::docker_settings::VolumeIdentity>,
    pub namespace: String,
    pub lab_id: String,
    pub name: String,
    pub kind: ResourceKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RetentionReason {
    UnconfirmedCreation,
    UnconfirmedDeletion,
    BackendUnavailable,
    IdentityChanged,
    NetworkOccupied,
    MountsUnverified,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResourceState {
    CreationPending,
    Owned {
        identity: ExactResource,
    },
    Retained {
        identity: Option<ExactResource>,
        reason: RetentionReason,
    },
    Removed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceRecord {
    pub id: String,
    pub kind: ResourceKind,
    pub lifetime: ResourceLifetime,
    pub intended_name: String,
    pub created_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_slot: Option<String>,
    pub state: ResourceState,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabManifest {
    pub lab_id: String,
    pub revision: u64,
    pub resources: BTreeMap<String, ResourceRecord>,
}

impl LabManifest {
    pub(crate) fn new(id: &str) -> Self {
        Self {
            lab_id: id.into(),
            revision: 1,
            resources: BTreeMap::new(),
        }
    }

    pub(crate) fn valid_for(&self, lab_id: &str) -> bool {
        self.lab_id == lab_id
            && self.revision > 0
            && self.resources.len() <= MAX_RESOURCES
            && self.resources.iter().all(|(id, resource)| {
                id == &resource.id
                    && valid_part(id)
                    && valid_part(&resource.created_by)
                    && resource.logical_slot.as_deref().is_none_or(valid_part)
                    && resource.intended_name == resource_name(lab_id, id)
                    && match &resource.state {
                        ResourceState::Owned { identity }
                        | ResourceState::Retained {
                            identity: Some(identity),
                            ..
                        } => exact_matches(lab_id, resource, identity),
                        _ => true,
                    }
            })
    }
}

/// Stable across generations. Keep the service scope private even before
/// Docker returns a container ID and labels can be verified.
pub(crate) fn container_slot(key: &crate::instance::InstanceKey) -> String {
    use sha2::{Digest, Sha256};
    format!("container-{:x}", Sha256::digest(key.encoded()))
}

pub fn begin_creation(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    kind: ResourceKind,
    lifetime: ResourceLifetime,
    scope_generation: &str,
    logical_slot: Option<&str>,
) -> Result<ResourceRecord, LabError> {
    if !valid_part(scope_generation) || logical_slot.is_some_and(|slot| !valid_part(slot)) {
        return Err(LabError::InvalidRequest);
    }
    let id = Uuid::new_v4().simple().to_string();
    let record = ResourceRecord {
        intended_name: resource_name(lab_id, &id),
        id,
        kind,
        lifetime,
        created_by: scope_generation.into(),
        logical_slot: logical_slot.map(str::to_owned),
        state: ResourceState::CreationPending,
    };
    records.mutate_manifest(lab_id, revision, |resources| {
        if logical_slot.is_some()
            && matches!(
                kind,
                ResourceKind::DockerContainer | ResourceKind::ComposeService
            )
        {
            resources.retain(|_, old| {
                !(old.logical_slot.as_deref() == logical_slot
                    && matches!(
                        old.kind,
                        ResourceKind::DockerContainer | ResourceKind::ComposeService
                    )
                    && old.state == ResourceState::Removed)
            });
        }
        if resources.len() >= MAX_RESOURCES || resources.contains_key(&record.id) {
            return Err(LabError::Capacity);
        }
        if logical_slot.is_some()
            && resources.values().any(|resource| {
                resource.logical_slot.as_deref() == logical_slot
                    && resource.state != ResourceState::Removed
            })
        {
            return Err(LabError::ManifestConflict);
        }
        resources.insert(record.id.clone(), record.clone());
        Ok(record)
    })
}

/// Without an immutable creation result, keep a tracked unconfirmed resource.
pub fn finish_creation(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    resource_id: &str,
    observed: Option<ExactResource>,
) -> Result<(), LabError> {
    records.mutate_manifest(lab_id, revision, |resources| {
        let resource = resources
            .get_mut(resource_id)
            .ok_or(LabError::ManifestConflict)?;
        // A Docker ID is checkpointed before any asynchronous inspection.
        // Promote only the very same claim once all checks succeed.
        match &resource.state {
            ResourceState::CreationPending => {}
            ResourceState::Retained {
                identity: Some(prior),
                reason: RetentionReason::UnconfirmedCreation,
            } if observed.as_ref() == Some(prior) && prior.docker.is_some() => {}
            _ => return Err(LabError::ManifestConflict),
        }
        resource.state = match observed {
            Some(identity) if exact_matches(lab_id, resource, &identity) => {
                ResourceState::Owned { identity }
            }
            _ => ResourceState::Retained {
                identity: None,
                reason: RetentionReason::UnconfirmedCreation,
            },
        };
        Ok(())
    })
}

/// Close a creation intent only when the caller confirms no native create ran.
pub fn cancel_unstarted_creation(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    resource_id: &str,
) -> Result<(), LabError> {
    records.mutate_manifest(lab_id, revision, |resources| {
        let resource = resources
            .get_mut(resource_id)
            .ok_or(LabError::ManifestConflict)?;
        if resource.state != ResourceState::CreationPending {
            return Err(LabError::ManifestConflict);
        }
        resource.state = ResourceState::Removed;
        Ok(())
    })
}

pub fn retain_unconfirmed_creation(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    resource_id: &str,
    observed: Option<ExactResource>,
) -> Result<(), LabError> {
    retain_creation(
        records,
        lab_id,
        revision,
        resource_id,
        observed,
        RetentionReason::UnconfirmedCreation,
    )
}

pub fn retain_mounts_unverified(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    resource_id: &str,
) -> Result<(), LabError> {
    records.mutate_manifest(lab_id, revision, |resources| {
        let row = resources
            .get_mut(resource_id)
            .ok_or(LabError::ManifestConflict)?;
        let identity = match &row.state {
            ResourceState::Owned { identity }
            | ResourceState::Retained {
                identity: Some(identity),
                ..
            } if identity.docker.is_some() => identity.clone(),
            _ => return Err(LabError::ManifestConflict),
        };
        row.state = ResourceState::Retained {
            identity: Some(identity),
            reason: RetentionReason::MountsUnverified,
        };
        Ok(())
    })
}

fn retain_creation(
    records: &LabRecords,
    lab_id: &str,
    revision: u64,
    resource_id: &str,
    observed: Option<ExactResource>,
    reason: RetentionReason,
) -> Result<(), LabError> {
    records.mutate_manifest(lab_id, revision, |resources| {
        let resource = resources
            .get_mut(resource_id)
            .ok_or(LabError::ManifestConflict)?;
        if resource.state != ResourceState::CreationPending {
            return Err(LabError::ManifestConflict);
        }
        let identity = observed.filter(|identity| exact_matches(lab_id, resource, identity));
        resource.state = ResourceState::Retained { identity, reason };
        Ok(())
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupTarget {
    pub resource_id: String,
    pub identity: ExactResource,
    pub lifetime: ResourceLifetime,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReview {
    pub preview_id: String,
    pub lab_id: String,
    pub manifest_revision: u64,
    pub targets: Vec<CleanupTarget>,
    pub retained_resource_ids: Vec<String>,
    pub includes_durable_data: bool,
}

pub struct CleanupPreview {
    review: CleanupReview,
    deadline: Instant,
}

impl CleanupPreview {
    pub fn expired(&self) -> bool {
        self.deadline <= Instant::now()
    }

    pub fn review(&self) -> &CleanupReview {
        &self.review
    }
}

pub fn preview_cleanup(
    manifest: &LabManifest,
    active_claims: bool,
    include_durable_data: bool,
) -> Result<CleanupPreview, LabError> {
    if active_claims {
        return Err(LabError::ManifestConflict);
    }
    let mut review = CleanupReview {
        preview_id: Uuid::new_v4().to_string(),
        lab_id: manifest.lab_id.clone(),
        manifest_revision: manifest.revision,
        targets: Vec::new(),
        retained_resource_ids: Vec::new(),
        includes_durable_data: false,
    };
    let unconfirmed_container = manifest.resources.values().any(|resource| {
        matches!(
            resource.kind,
            ResourceKind::DockerContainer | ResourceKind::ComposeService
        ) && matches!(
            resource.state,
            ResourceState::CreationPending | ResourceState::Retained { identity: None, .. }
        )
    });
    for resource in manifest.resources.values() {
        if resource.kind == ResourceKind::DockerNetwork
            && unconfirmed_container
            && resource.state != ResourceState::Removed
        {
            review.retained_resource_ids.push(resource.id.clone());
            continue;
        }
        if matches!(
            resource.kind,
            ResourceKind::DockerVolume | ResourceKind::ComposeProject | ResourceKind::TestPrefix
        ) && resource.state != ResourceState::Removed
        {
            review.retained_resource_ids.push(resource.id.clone());
            continue;
        }
        let identity = match &resource.state {
            ResourceState::Owned { identity }
            | ResourceState::Retained {
                identity: Some(identity),
                ..
            } => Some(identity),
            ResourceState::Removed => continue,
            _ => None,
        };
        if let Some(identity) = identity
            .filter(|_| resource.lifetime == ResourceLifetime::Disposable || include_durable_data)
        {
            review.includes_durable_data |= resource.lifetime == ResourceLifetime::Durable;
            review.targets.push(CleanupTarget {
                resource_id: resource.id.clone(),
                identity: identity.clone(),
                lifetime: resource.lifetime,
            });
        } else {
            review.retained_resource_ids.push(resource.id.clone());
        }
    }
    review
        .targets
        .sort_by_key(|target| target.identity.kind == ResourceKind::DockerNetwork);
    Ok(CleanupPreview {
        review,
        deadline: Instant::now() + CLEANUP_TTL,
    })
}

/// Missing means the exact reviewed ID is absent, even when its name is reused.
pub enum Observation {
    Missing,
    Exact(ExactResource),
    Changed,
    Occupied,
    MountsUnverified,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "camelCase")]
pub enum CleanupOutcome {
    Removed,
    Retained(RetentionReason),
}

pub trait CleanupBackend {
    fn inspect(&mut self, reviewed: &ExactResource) -> Observation;
    fn remove_exact(&mut self, reviewed: &ExactResource) -> Result<(), ()>;
}

/// The caller holds the lab lifecycle guard from checking active claims to
/// completing apply. The backend is responsible for verified immutable IDs.
pub fn apply_cleanup(
    records: &LabRecords,
    preview: CleanupPreview,
    supplied_id: &str,
    active_claims: bool,
    durable_data_confirmed: bool,
    backend: &mut impl CleanupBackend,
) -> Result<Vec<(String, CleanupOutcome)>, LabError> {
    let review = preview.review;
    if preview.deadline <= Instant::now()
        || review.preview_id != supplied_id
        || active_claims
        || (review.includes_durable_data && !durable_data_confirmed)
    {
        return Err(LabError::ManifestConflict);
    }
    let manifest = records.manifest(&review.lab_id)?;
    if manifest.revision != review.manifest_revision {
        return Err(LabError::ManifestConflict);
    }
    let mut revision = manifest.revision;
    let mut outcomes = Vec::new();
    for target in review.targets {
        let outcome = match backend.inspect(&target.identity) {
            Observation::Missing => CleanupOutcome::Removed,
            Observation::Occupied => CleanupOutcome::Retained(RetentionReason::NetworkOccupied),
            Observation::MountsUnverified => {
                CleanupOutcome::Retained(RetentionReason::MountsUnverified)
            }
            Observation::Unavailable => {
                CleanupOutcome::Retained(RetentionReason::BackendUnavailable)
            }
            Observation::Exact(actual) if actual == target.identity => {
                // Persist intent before native deletion. On an interrupted
                // checkpoint, a fresh preview can reconcile exact absence.
                records.mutate_manifest(&review.lab_id, revision, |resources| {
                    let current = resources
                        .get_mut(&target.resource_id)
                        .ok_or(LabError::ManifestConflict)?;
                    current.state = ResourceState::Retained {
                        identity: Some(target.identity.clone()),
                        reason: RetentionReason::UnconfirmedDeletion,
                    };
                    Ok(())
                })?;
                revision += 1;
                if backend.remove_exact(&target.identity).is_ok()
                    && matches!(backend.inspect(&target.identity), Observation::Missing)
                {
                    CleanupOutcome::Removed
                } else {
                    CleanupOutcome::Retained(RetentionReason::UnconfirmedDeletion)
                }
            }
            Observation::Changed | Observation::Exact(_) => {
                CleanupOutcome::Retained(RetentionReason::IdentityChanged)
            }
        };
        records.mutate_manifest(&review.lab_id, revision, |resources| {
            let current = resources
                .get_mut(&target.resource_id)
                .ok_or(LabError::ManifestConflict)?;
            current.state = match outcome {
                CleanupOutcome::Removed => ResourceState::Removed,
                CleanupOutcome::Retained(reason) => ResourceState::Retained {
                    identity: Some(target.identity.clone()),
                    reason,
                },
            };
            Ok(())
        })?;
        revision += 1;
        outcomes.push((target.resource_id, outcome));
    }
    Ok(outcomes)
}

fn exact_matches(lab_id: &str, resource: &ResourceRecord, identity: &ExactResource) -> bool {
    identity.lab_id == lab_id
        && identity.namespace == namespace(lab_id)
        && identity.name == resource.intended_name
        && identity.kind == resource.kind
        && valid_part(&identity.backend_id)
        && (resource.kind == ResourceKind::DockerVolume || identity.volume.is_none())
        && match resource.kind {
            ResourceKind::DockerContainer | ResourceKind::ComposeService => {
                identity.network.is_none()
                    && identity.docker.as_ref().is_some_and(|docker| {
                        let instance_scope = format!("{}:{lab_id}", lab_id.len());
                        docker.instance_id.starts_with(&instance_scope)
                            && docker.instance_id.len() > instance_scope.len()
                            && docker.generation_id == resource.created_by
                            && valid_part(&docker.daemon_id)
                            && crate::execution_bindings::image_source::valid_sha256(
                                &docker.image_id,
                            )
                            && match (&docker.compose_project, &docker.compose_service) {
                                (Some(project), Some(service)) => {
                                    resource.kind == ResourceKind::ComposeService
                                        && valid_part(project)
                                        && valid_part(service)
                                }
                                (None, None) => resource.kind == ResourceKind::DockerContainer,
                                _ => false,
                            }
                    })
            }
            ResourceKind::DockerVolume => {
                identity.docker.is_none()
                    && identity.network.is_none()
                    && identity.volume.as_ref().is_none_or(|volume| {
                        volume.lab_id == lab_id
                            && volume.owner_token == resource.created_by
                            && volume.name == identity.backend_id
                            && valid_part(&volume.daemon_id)
                            && crate::security::safe_routing_id(&volume.service_id)
                    })
            }
            ResourceKind::DockerNetwork => {
                identity.docker.is_none()
                    && identity.network.as_ref().is_some_and(|network| {
                        network.lab_id == lab_id
                            && network.owner_token == resource.created_by
                            && network.network_id == identity.backend_id
                            && valid_part(&network.daemon_id)
                    })
            }
            _ => identity.docker.is_none() && identity.network.is_none(),
        }
}

fn resource_name(lab: &str, id: &str) -> String {
    let short = lab.get(..16).unwrap_or(lab);
    format!("handy-{short}-{id}")
}

fn valid_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
}

/// Resolve an existing resource directory without traversing a symlink.
pub fn resolve_private_resource_directory(
    profile: &Path,
    lab_id: &str,
    resource_id: &str,
) -> Result<PathBuf, LabError> {
    if !valid_lab_id(lab_id)
        || resource_id.len() != 32
        || !resource_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(LabError::InvalidId);
    }
    let canonical = profile.canonicalize().map_err(|_| LabError::ReadFailed)?;
    let mut root = canonical.join("lab-data");
    for component in [namespace(lab_id), resource_name(lab_id, resource_id)] {
        if !std::fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.is_dir()) {
            return Err(LabError::ManifestConflict);
        }
        root.push(component);
    }
    if !std::fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.is_dir())
        || root.canonicalize().ok().as_ref() != Some(&root)
    {
        return Err(LabError::ManifestConflict);
    }
    Ok(root)
}

#[cfg(test)]
mod network_cleanup_tests {
    use super::*;
    use crate::execution_bindings::docker_network::NetworkIdentity;

    #[test]
    fn review_retains_bridges_with_unconfirmed_container_intent() {
        let lab = "default";
        let network_id = "a".repeat(64);
        let token = Uuid::new_v4().to_string();
        let name = resource_name(lab, "bridge");
        let network = ResourceRecord {
            id: "bridge".into(),
            kind: ResourceKind::DockerNetwork,
            lifetime: ResourceLifetime::Disposable,
            intended_name: name.clone(),
            created_by: token.clone(),
            logical_slot: Some("network-fixture".into()),
            state: ResourceState::Owned {
                identity: ExactResource {
                    backend_id: network_id.clone(),
                    docker: None,
                    volume: None,
                    network: Some(NetworkIdentity {
                        daemon_id: "fixture-daemon".into(),
                        network_id,
                        lab_id: lab.into(),
                        owner_token: token,
                    }),
                    namespace: namespace(lab),
                    lab_id: lab.into(),
                    name,
                    kind: ResourceKind::DockerNetwork,
                },
            },
        };
        let mut manifest = LabManifest::new(lab);
        manifest.resources.insert("bridge".into(), network);
        let review = preview_cleanup(&manifest, false, false).unwrap();
        assert_eq!(review.review().targets.len(), 1);

        manifest.resources.insert(
            "pending".into(),
            ResourceRecord {
                id: "pending".into(),
                kind: ResourceKind::DockerContainer,
                lifetime: ResourceLifetime::Disposable,
                intended_name: resource_name(lab, "pending"),
                created_by: Uuid::new_v4().to_string(),
                logical_slot: None,
                state: ResourceState::CreationPending,
            },
        );
        let review = preview_cleanup(&manifest, false, false).unwrap();
        assert!(review.review().targets.is_empty());
        assert_eq!(review.review().retained_resource_ids, ["bridge", "pending"]);
    }
}
