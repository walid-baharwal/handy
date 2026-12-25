use super::*;
use crate::lab_isolation::docker_cleanup::LabCleanupBackend;
use crate::lab_isolation::lab_records::{LabCreateRequest, LabError, LabRecord};
use crate::lab_isolation::lab_resources::{
    apply_cleanup, preview_cleanup, CleanupOutcome, CleanupReview, LabManifest, ResourceKind,
    ResourceLifetime, ResourceState, RetentionReason,
};
use crate::lab_isolation::private_directories::PrivateDirectoryBackend;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabCleanupRequest {
    pub lab_id: String,
    pub expected_session_id: String,
    #[serde(default)]
    pub include_durable_data: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabCleanupApply {
    pub lab_id: String,
    pub expected_session_id: String,
    pub preview_id: String,
    #[serde(default)]
    pub durable_data_confirmed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabCleanupResult {
    pub lab_id: String,
    pub outcomes: Vec<(String, CleanupOutcome)>,
}

const MAX_SUMMARY_SERVICES: usize = 256;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabInspection {
    #[serde(flatten)]
    lab: LabRecord,
    resources: LabResourceSummary,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LabResourceSummary {
    source: &'static str,
    live_verified: bool,
    manifest_revision: u64,
    status: RecordedLabStatus,
    service_ids: Vec<String>,
    service_ids_truncated: bool,
    counts: Vec<RecordedResourceCount>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recovery: Vec<startup_recovery::RecoveryReview>,
    retained_review_count: usize,
    retained_by_reason: Vec<RecordedRetentionCount>,
    images: RecordedImageCounts,
    port_leases: LabPortLeaseCounts,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum RecordedLabStatus {
    InUse,
    NeedsReview,
    NoCurrentClaims,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
enum RecordedResourceState {
    CreationPending,
    Owned,
    Retained,
    Removed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedResourceCount {
    kind: ResourceKind,
    lifetime: ResourceLifetime,
    state: RecordedResourceState,
    count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedRetentionCount {
    reason: RetentionReason,
    count: usize,
}

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedImageCounts {
    configured_service_count: usize,
    managed_known_count: usize,
    running_known_count: usize,
    managed_unknown_count: usize,
    distinct_managed_image_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LabPortLeaseCounts {
    configured_count: usize,
    active_count: usize,
    tcp_count: usize,
    udp_count: usize,
}

impl Data {
    pub(super) fn require_known_lab(&self, id: &str) -> Result<(), AppError> {
        #[cfg(test)]
        if self.fixture_labs.contains(id) {
            return Ok(());
        }
        self.lab_records.inspect(id).map(|_| ()).map_err(lab_error)
    }

    fn lab_in_use(&self, id: &str) -> bool {
        self.activations
            .values()
            .any(|activation| activation.lab_id == id && activation.owns())
            || self
                .operations
                .values()
                .any(|operation| operation.lab_id == id && Data::active_operation(operation))
            || self.lab_cleanup_active.contains(id)
    }
}

impl HandyApplication {
    pub fn list_labs(&self) -> Result<Vec<LabRecord>, AppError> {
        self.data
            .lock()
            .unwrap()
            .lab_records
            .list()
            .map_err(lab_error)
    }

    pub(crate) fn validate_runtime_lab(&self, id: &str) -> Result<(), AppError> {
        self.data.lock().unwrap().require_known_lab(id)
    }

    pub fn inspect_lab(&self, id: &str) -> Result<LabRecord, AppError> {
        self.data
            .lock()
            .unwrap()
            .lab_records
            .inspect(id)
            .map_err(lab_error)
    }

    pub fn inspect_lab_resources(&self, id: &str) -> Result<LabInspection, AppError> {
        let data = self.data.lock().unwrap();
        let recorded = data.lab_records.recorded_resources(id).map_err(lab_error)?;
        let runtime = self.runtime.recorded_lab_entries(id);
        let leases = self.port_allocator.recorded_for_lab(id);
        let local = &data.definitions.local;
        let mut service_ids = recorded.service_ids;
        let mut counts = BTreeMap::new();
        let mut reasons = BTreeMap::new();
        let mut creation_pending = false;
        for resource in recorded.manifest.resources.values() {
            let state = match &resource.state {
                ResourceState::CreationPending => {
                    creation_pending = true;
                    RecordedResourceState::CreationPending
                }
                ResourceState::Owned { identity } => {
                    add_resource_service(&mut service_ids, id, identity);
                    RecordedResourceState::Owned
                }
                ResourceState::Retained { identity, reason } => {
                    if let Some(identity) = identity {
                        add_resource_service(&mut service_ids, id, identity);
                    }
                    *reasons.entry(*reason).or_insert(0) += 1;
                    RecordedResourceState::Retained
                }
                ResourceState::Removed => RecordedResourceState::Removed,
            };
            *counts
                .entry((resource.kind, resource.lifetime, state))
                .or_insert(0) += 1;
        }
        for activation in data
            .activations
            .values()
            .filter(|entry| entry.lab_id == id && entry.owns())
        {
            service_ids.extend(activation.service_ids.iter().cloned());
        }
        for operation in data
            .operations
            .values()
            .filter(|entry| entry.lab_id == id && Data::active_operation(entry))
        {
            service_ids.extend(operation.service_ids.iter().cloned());
        }
        service_ids.extend(runtime.iter().map(|entry| entry.command_id.clone()));
        for encoded in leases.instance_ids {
            add_instance_service(&mut service_ids, id, &encoded);
        }
        for (service_id, binding) in &local.containers {
            if id == DEFAULT_LAB_ID || binding.connectivity_for(id).is_some() {
                service_ids.insert(service_id.clone());
            }
        }
        let mut configured_ports = recorded.configured_ports;
        for (instance_id, settings) in &local.container_settings {
            if let Ok(key) = parse_instance_id(instance_id) {
                if key.lab_id() == id {
                    service_ids.insert(key.command_id().into());
                    configured_ports += usize::from(settings.settings.gateway.is_some());
                }
            }
        }

        let mut images = RecordedImageCounts {
            configured_service_count: service_ids
                .iter()
                .filter(|service| local.containers.contains_key(*service))
                .count(),
            ..RecordedImageCounts::default()
        };
        let mut distinct_images = BTreeSet::new();
        for entry in runtime.iter().filter(|entry| entry.managed) {
            let Some(container) = &entry.container else {
                continue;
            };
            if container.verified
                && crate::execution_bindings::image_source::valid_sha256(&container.image_id)
            {
                images.managed_known_count += 1;
                distinct_images.insert(&container.image_id);
                images.running_known_count += usize::from(entry.status == ProcessStatus::Running);
            } else {
                images.managed_unknown_count += 1;
            }
        }
        images.distinct_managed_image_count = distinct_images.len();
        service_ids.retain(|service| {
            crate::security::safe_routing_id(service)
                && self.runtime.environment.redact(service) == *service
        });
        let recovery = self.reviews(&data, &recorded.manifest);
        let retained_review_count = reasons.values().sum();
        let active_leases = leases.tcp + leases.udp;
        let status = if active_leases > 0
            || data.lab_in_use(id)
            || runtime.iter().any(|entry| {
                entry.managed
                    || entry.cleanup_pending
                    || matches!(
                        entry.status,
                        ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping
                    )
            }) {
            RecordedLabStatus::InUse
        } else if retained_review_count > 0 || creation_pending || !recovery.is_empty() {
            RecordedLabStatus::NeedsReview
        } else {
            RecordedLabStatus::NoCurrentClaims
        };

        Ok(LabInspection {
            lab: recorded.lab,
            resources: LabResourceSummary {
                source: "recordedLocalState",
                live_verified: false,
                manifest_revision: recorded.manifest.revision,
                status,
                service_ids_truncated: service_ids.len() > MAX_SUMMARY_SERVICES,
                service_ids: service_ids.into_iter().take(MAX_SUMMARY_SERVICES).collect(),
                counts: counts
                    .into_iter()
                    .map(|((kind, lifetime, state), count)| RecordedResourceCount {
                        kind,
                        lifetime,
                        state,
                        count,
                    })
                    .collect(),
                recovery,
                retained_review_count,
                retained_by_reason: reasons
                    .into_iter()
                    .map(|(reason, count)| RecordedRetentionCount { reason, count })
                    .collect(),
                images,
                port_leases: LabPortLeaseCounts {
                    configured_count: configured_ports,
                    active_count: active_leases,
                    tcp_count: leases.tcp,
                    udp_count: leases.udp,
                },
            },
        })
    }

    pub fn create_lab(&self, request: LabCreateRequest) -> Result<LabRecord, AppError> {
        let data = self.data.lock().unwrap();
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        let created = data
            .lab_records
            .create(request, &self.changes.session_id)
            .map_err(lab_error)?;
        self.changes.notify();
        Ok(created)
    }

    pub fn lab_resource_manifest(&self, id: &str) -> Result<LabManifest, AppError> {
        self.data
            .lock()
            .unwrap()
            .lab_records
            .manifest(id)
            .map_err(lab_error)
    }

    pub fn preview_lab_cleanup(
        &self,
        request: LabCleanupRequest,
    ) -> Result<CleanupReview, AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(lab_error(LabError::SessionChanged));
        }
        let mut data = self.data.lock().unwrap();
        data.require_known_lab(&request.lab_id)?;
        let manifest = data
            .lab_records
            .manifest(&request.lab_id)
            .map_err(lab_error)?;
        let preview = preview_cleanup(
            &manifest,
            data.lab_in_use(&request.lab_id),
            request.include_durable_data,
        )
        .map_err(lab_error)?;
        let review = preview.review().clone();
        data.lab_cleanup_previews.retain(|_, candidate| {
            !candidate.expired() && candidate.review().lab_id != request.lab_id
        });
        data.lab_cleanup_previews
            .insert(review.preview_id.clone(), preview);
        Ok(review)
    }

    /// Desktop-only. Do not route this through the routine stop or automation authorization path.
    pub async fn apply_lab_cleanup(
        self: &Arc<Self>,
        request: LabCleanupApply,
    ) -> Result<LabCleanupResult, AppError> {
        self.apply_lab_cleanup_with(request, |admit| admit()).await
    }

    pub(crate) async fn apply_lab_cleanup_with(
        self: &Arc<Self>,
        request: LabCleanupApply,
        authorize_admission: impl FnOnce(&mut dyn FnMut() -> Result<(), AppError>) -> Result<(), AppError>
            + Send,
    ) -> Result<LabCleanupResult, AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(lab_error(LabError::SessionChanged));
        }
        let _guard = self.gate.lock().await;
        let mut admitted = None;
        authorize_admission(&mut || {
            let mut data = self.data.lock().unwrap();
            data.require_known_lab(&request.lab_id)?;
            if data.lab_in_use(&request.lab_id) || data.closing {
                return Err(lab_error(LabError::ManifestConflict));
            }
            let matches_lab = data
                .lab_cleanup_previews
                .get(&request.preview_id)
                .is_some_and(|candidate| candidate.review().lab_id == request.lab_id);
            if !matches_lab {
                return Err(lab_error(LabError::ManifestConflict));
            }
            let preview = data
                .lab_cleanup_previews
                .remove(&request.preview_id)
                .ok_or_else(|| lab_error(LabError::ManifestConflict))?;
            let bindings: BTreeMap<_, _> = preview
                .review()
                .targets
                .iter()
                .filter_map(|target| target.identity.docker.as_ref())
                .filter_map(|identity| {
                    let key = parse_instance_id(&identity.instance_id).ok()?;
                    if key.lab_id() != request.lab_id {
                        return None;
                    }
                    let binding = data
                        .definitions
                        .local
                        .containers
                        .get(key.command_id())?
                        .clone();
                    Some((identity.instance_id.clone(), binding))
                })
                .collect();
            let network_targets: BTreeSet<_> = preview
                .review()
                .targets
                .iter()
                .filter_map(|target| {
                    target
                        .identity
                        .network
                        .as_ref()
                        .map(|identity| identity.daemon_id.clone())
                })
                .collect();
            let mut network_bindings = BTreeMap::new();
            if !network_targets.is_empty() {
                for binding in data.definitions.local.containers.values() {
                    let engine = (
                        binding.docker_executable.clone(),
                        binding.docker_config.clone(),
                        binding.docker_context.clone(),
                    );
                    network_bindings
                        .entry(engine)
                        .or_insert_with(|| binding.clone());
                }
            }
            data.lab_cleanup_active.insert(request.lab_id.clone());
            admitted = Some((
                data.lab_records.clone(),
                preview,
                bindings,
                (network_targets, network_bindings),
                CleanupAdmission {
                    app: Arc::clone(self),
                    lab_id: request.lab_id.clone(),
                },
            ));
            Ok(())
        })?;
        let (records, preview, bindings, network_bindings, cleanup_guard) =
            admitted.ok_or_else(|| lab_error(LabError::ManifestConflict))?;
        let mut engines = BTreeMap::new();
        for (instance, binding) in bindings {
            if let Ok(engine) = self.local_container_engine(&binding).await {
                engines.insert(instance, engine);
            }
        }
        let (network_targets, network_bindings) = network_bindings;
        let mut network_engines = BTreeMap::new();
        for binding in network_bindings.into_values() {
            if let Ok(engine) = self.local_container_engine(&binding).await {
                if let Ok(daemon_id) = engine.daemon_id().await {
                    if network_targets.contains(&daemon_id) {
                        network_engines.insert(daemon_id, engine);
                        if network_engines.len() == network_targets.len() {
                            break;
                        }
                    }
                }
            }
        }
        let handle = tokio::runtime::Handle::current();
        let profile = self.profile_directory.clone();
        let preview_id = request.preview_id;
        let confirmed = request.durable_data_confirmed;
        let applied = tokio::task::spawn_blocking(move || {
            let _admission = cleanup_guard;
            apply_cleanup(
                &records,
                preview,
                &preview_id,
                false,
                confirmed,
                &mut LabCleanupBackend::new(&profile, engines, network_engines, handle),
            )
        })
        .await;
        let outcomes = applied
            .map_err(|_| lab_error(LabError::WriteUnconfirmed))?
            .map_err(lab_error)?;
        Ok(LabCleanupResult {
            lab_id: request.lab_id,
            outcomes,
        })
    }
}

fn add_resource_service(
    service_ids: &mut BTreeSet<String>,
    lab_id: &str,
    identity: &crate::lab_isolation::lab_resources::ExactResource,
) {
    if let Some(docker) = &identity.docker {
        add_instance_service(service_ids, lab_id, &docker.instance_id);
    }
    if let Some(volume) = &identity.volume {
        if volume.lab_id == lab_id {
            service_ids.insert(volume.service_id.clone());
        }
    }
}

fn add_instance_service(service_ids: &mut BTreeSet<String>, lab_id: &str, instance_id: &str) {
    if let Ok(key) = parse_instance_id(instance_id) {
        if key.lab_id() == lab_id {
            service_ids.insert(key.command_id().into());
        }
    }
}

struct CleanupAdmission {
    app: Arc<HandyApplication>,
    lab_id: String,
}

impl Drop for CleanupAdmission {
    fn drop(&mut self) {
        self.app
            .data
            .lock()
            .unwrap()
            .lab_cleanup_active
            .remove(&self.lab_id);
        self.app.changes.notify();
    }
}

pub(super) fn lab_error(error: LabError) -> AppError {
    use LabError::*;
    let (code, message) = match error {
        InvalidId | InvalidName | InvalidRequest => {
            ("INVALID_LAB", "Choose a valid lab name and request ID")
        }
        UnknownLab => ("LAB_NOT_FOUND", "The requested lab is unavailable"),
        RequestConflict => (
            "IDEMPOTENCY_CONFLICT",
            "The request ID already identifies a different lab creation",
        ),
        SessionChanged => ("SESSION_CHANGED", "Read a fresh runtime snapshot"),
        Capacity => (
            "LAB_CAPACITY",
            "The profile reached its lab or resource capacity",
        ),
        ManifestConflict => (
            "LAB_REVIEW_CHANGED",
            "The lab is active or the reviewed resource manifest changed",
        ),
        Corrupt | ReadFailed => (
            "LAB_READ_FAILED",
            "The local lab records could not be verified",
        ),
        WriteFailed => ("LAB_WRITE_FAILED", "The lab records could not be saved"),
        WriteUnconfirmed => (
            "LAB_WRITE_UNCONFIRMED",
            "Recheck the lab manifest before retrying",
        ),
    };
    AppError::new(code, message)
}

use crate::execution_bindings::image_catalog_app::{
    ExactBuildInputs, ImageArtifactRef, ImageCatalogScope,
};
use crate::execution_bindings::worktree::WorktreeReader;
use crate::lab_isolation::lab_snapshots::{
    self, DependencyCondition, DependencyReference, LabSnapshot, ResourceDeclaration,
    RestoreIntent, RestorePreview, RestoreReview, ServiceSnapshot, SnapshotError, TargetLab,
    TargetService, VersionReference,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabRestoreRequest {
    pub lab_id: String,
    pub expected_session_id: String,
    pub snapshot: LabSnapshot,
    pub selected_service_ids: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabRestoreApply {
    pub lab_id: String,
    pub expected_session_id: String,
    pub preview_id: String,
}

pub(super) struct PendingLabRestore {
    token: RestorePreview,
    snapshot: LabSnapshot,
    selected: BTreeSet<String>,
}

struct TargetEvidence {
    versions: BTreeSet<VersionReference>,
    credentials: BTreeSet<String>,
}

impl HandyApplication {
    pub fn compact_desktop_snapshot_for_lab(
        &self,
        lab_id: &str,
    ) -> Result<(Snapshot, BTreeMap<String, ProcessExecution>), AppError> {
        let mut data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        let execution = data
            .definitions
            .local
            .execution
            .iter()
            .filter_map(|(id, record)| match &record.execution {
                LocalExecution::Process(execution) => Some((id.clone(), execution.clone())),
                LocalExecution::Legacy { .. } | LocalExecution::Unresolved => None,
            })
            .collect();
        let mut snapshot = self.compact_snapshot_for_data(&data, lab_id)?;
        if snapshot.startup_warning.is_none() {
            snapshot.startup_warning = data.recovery.startup_notice(lab_id);
        }
        snapshot.reuse_facts =
            super::reuse_catalog::service_catalog(&data, lab_id, &snapshot.runtime);
        Ok((snapshot, execution))
    }

    pub fn stop_desktop_target_in_lab(
        self: &Arc<Self>,
        target: &TargetRef,
        request_id: &str,
        expected_session_id: &str,
        lab_id: &str,
    ) -> Result<Vec<Operation>, AppError> {
        self.submit_in_lab(
            OperationRequest {
                request_id: request_id.into(),
                expected_session_id: expected_session_id.into(),
                action: Action::Stop,
                target: Some(target.clone()),
                activation_id: None,
            },
            Actor::desktop(),
            lab_id,
        )
        .map(|operation| vec![operation])
    }

    pub fn snapshot_lab(&self, lab_id: &str) -> Result<LabSnapshot, AppError> {
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        let manifest = data.lab_records.manifest(lab_id).map_err(lab_error)?;
        let selections = data
            .lab_records
            .desired_selections(lab_id)
            .map_err(lab_error)?;
        let resources = manifest
            .resources
            .iter()
            .filter(|(_, resource)| {
                !matches!(
                    resource.state,
                    crate::lab_isolation::lab_resources::ResourceState::Removed
                )
            })
            .map(|(id, resource)| {
                (
                    id.clone(),
                    ResourceDeclaration {
                        kind: resource.kind,
                        lifetime: resource.lifetime,
                    },
                )
            })
            .collect();
        let services = data
            .definitions
            .definitions
            .services
            .keys()
            .map(|id| {
                let key = InstanceKey::new(lab_id, id);
                let entry = self.runtime.entry_instance(&key);
                let desired = desired_reference(&data, &selections, id, &entry);
                let observed = entry
                    .container
                    .as_ref()
                    .filter(|container| container.verified)
                    .map(|container| VersionReference::LocalImage {
                        image_id: container.image_id.clone(),
                        platform: container.platform.clone(),
                        recipe_digest: None,
                        build_revision: None,
                    })
                    .or_else(|| {
                        entry
                            .worktree
                            .as_ref()
                            .map(|worktree| VersionReference::Worktree {
                                binding_id: worktree.binding_id.clone(),
                                revision: worktree.revision.clone(),
                                dirty: worktree.dirty,
                            })
                    });
                let dependencies = data
                    .definitions
                    .definitions
                    .readiness
                    .get(id)
                    .into_iter()
                    .flat_map(|policy| policy.dependencies.iter())
                    .map(|edge| DependencyReference {
                        service_id: edge.service_id.clone(),
                        condition: match edge.condition {
                            crate::dependency_graph::DependencyCondition::Started => {
                                DependencyCondition::Started
                            }
                            crate::dependency_graph::DependencyCondition::Ready => {
                                DependencyCondition::Ready
                            }
                            crate::dependency_graph::DependencyCondition::Completed => {
                                DependencyCondition::Completed
                            }
                        },
                    })
                    .collect();
                let credential_refs =
                    if let VersionReference::Worktree { binding_id, .. } = &desired {
                        data.definitions
                            .local
                            .bindings
                            .worktrees
                            .get(binding_id)
                            .into_iter()
                            .flat_map(|worktree| {
                                worktree
                                    .environment
                                    .iter()
                                    .filter_map(|entry| entry.credential_ref.clone())
                            })
                            .collect()
                    } else {
                        BTreeSet::new()
                    };
                let resource_slots = manifest
                    .resources
                    .iter()
                    .filter(|(_, resource)| {
                        resource.lifetime
                            == crate::lab_isolation::lab_resources::ResourceLifetime::Durable
                            && (entry.generation_id.as_deref()
                                == Some(resource.created_by.as_str())
                                || resource.logical_slot.as_deref()
                                    == Some(
                                        format!("service-data-{:x}", Sha256::digest(id.as_bytes()))
                                            .as_str(),
                                    ))
                            && !matches!(
                                resource.state,
                                crate::lab_isolation::lab_resources::ResourceState::Removed
                            )
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                (
                    id.clone(),
                    ServiceSnapshot {
                        desired,
                        observed,
                        dependencies,
                        credential_refs,
                        resource_slots,
                    },
                )
            })
            .collect();
        let snapshot = LabSnapshot {
            version: 1,
            source_lab_id: lab_id.into(),
            definition_revision: data.config_revision,
            manifest_revision: manifest.revision,
            services,
            resources,
        };
        snapshot.validate().map_err(snapshot_error)?;
        Ok(snapshot)
    }

    pub async fn preview_lab_restore(
        &self,
        request: LabRestoreRequest,
    ) -> Result<RestoreReview, AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(lab_error(LabError::SessionChanged));
        }
        request.snapshot.validate().map_err(snapshot_error)?;
        let evidence = self
            .local_snapshot_evidence(
                &request.lab_id,
                &request.snapshot,
                &request.selected_service_ids,
            )
            .await?;
        let mut data = self.data.lock().unwrap();
        let (services, resources, config, manifest) =
            self.restore_target(&data, &request.lab_id)?;
        let token = lab_snapshots::preview_restore(
            request.snapshot.clone(),
            request.selected_service_ids.clone(),
            TargetLab {
                lab_id: &request.lab_id,
                config_revision: config,
                manifest_revision: manifest,
                services: &services,
                available_versions: &evidence.versions,
                available_credentials: &evidence.credentials,
                compatible_resources: &resources,
            },
        )
        .map_err(snapshot_error)?;
        let review = token.review().clone();
        data.lab_restore_previews.retain(|_, pending| {
            !pending.token.expired() && pending.token.review().lab_id != request.lab_id
        });
        data.lab_restore_previews.insert(
            review.preview_id.clone(),
            PendingLabRestore {
                token,
                snapshot: request.snapshot,
                selected: request.selected_service_ids,
            },
        );
        Ok(review)
    }

    pub async fn apply_lab_restore(
        &self,
        request: LabRestoreApply,
    ) -> Result<RestoreIntent, AppError> {
        self.apply_lab_restore_with(request, |commit| commit())
            .await
    }

    pub(crate) async fn apply_lab_restore_with(
        &self,
        request: LabRestoreApply,
        authorize_commit: impl FnOnce(
                &mut dyn FnMut() -> Result<RestoreIntent, AppError>,
            ) -> Result<RestoreIntent, AppError>
            + Send,
    ) -> Result<RestoreIntent, AppError> {
        self.apply_lab_restore_with_admission(request, |admit| admit(), authorize_commit)
            .await
    }

    pub(crate) async fn apply_lab_restore_with_admission(
        &self,
        request: LabRestoreApply,
        authorize_admission: impl FnOnce(&mut dyn FnMut() -> Result<(), AppError>) -> Result<(), AppError>
            + Send,
        authorize_commit: impl FnOnce(
                &mut dyn FnMut() -> Result<RestoreIntent, AppError>,
            ) -> Result<RestoreIntent, AppError>
            + Send,
    ) -> Result<RestoreIntent, AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(lab_error(LabError::SessionChanged));
        }
        let _guard = self.gate.lock().await;
        let mut admitted = None;
        authorize_admission(&mut || {
            let mut data = self.data.lock().unwrap();
            let matches_lab = data
                .lab_restore_previews
                .get(&request.preview_id)
                .is_some_and(|pending| pending.token.review().lab_id == request.lab_id);
            if !matches_lab {
                return Err(snapshot_error(SnapshotError::PreviewChanged));
            }
            admitted = data.lab_restore_previews.remove(&request.preview_id);
            Ok(())
        })?;
        let pending = admitted.ok_or_else(|| snapshot_error(SnapshotError::PreviewChanged))?;
        let evidence = self
            .local_snapshot_evidence(&request.lab_id, &pending.snapshot, &pending.selected)
            .await?;
        let mut pending = Some(pending);
        authorize_commit(&mut || {
            let pending = pending
                .take()
                .ok_or_else(|| snapshot_error(SnapshotError::PreviewChanged))?;
            let mut data = self.data.lock().unwrap();
            let (services, resources, config, manifest) =
                self.restore_target(&data, &request.lab_id)?;
            if data.operations.values().any(|operation| {
                operation.lab_id == request.lab_id && Data::active_operation(operation)
            }) || data.lab_cleanup_active.contains(&request.lab_id)
            {
                return Err(snapshot_error(SnapshotError::PreviewChanged));
            }
            let intent = lab_snapshots::apply_restore(
                pending.token,
                &request.preview_id,
                TargetLab {
                    lab_id: &request.lab_id,
                    config_revision: config,
                    manifest_revision: manifest,
                    services: &services,
                    available_versions: &evidence.versions,
                    available_credentials: &evidence.credentials,
                    compatible_resources: &resources,
                },
            )
            .map_err(snapshot_error)?;
            for change in &intent.changes {
                if let VersionReference::Worktree { binding_id, .. } = &change.selected {
                    let key = InstanceKey::new(&intent.lab_id, &change.service_id);
                    let binding = data
                        .definitions
                        .local
                        .bindings
                        .worktrees
                        .get(binding_id)
                        .ok_or_else(|| snapshot_error(SnapshotError::PreviewChanged))?;
                    self.ensure_replacement_worktree_root(&data, &key, binding)?;
                }
            }
            data.lab_records
                .apply_desired_restore(&intent)
                .map_err(lab_error)?;
            for change in &intent.changes {
                data.binding_overrides
                    .remove(&InstanceKey::new(&intent.lab_id, &change.service_id));
                super::image_catalog_bridge::clear_scoped_image_override(
                    &mut data,
                    &intent.lab_id,
                    &change.service_id,
                );
            }
            self.changes.notify();
            Ok(intent)
        })
    }

    fn restore_target(
        &self,
        data: &Data,
        lab_id: &str,
    ) -> Result<(BTreeMap<String, TargetService>, BTreeSet<String>, u64, u64), AppError> {
        data.require_known_lab(lab_id)?;
        let selections = data
            .lab_records
            .desired_selections(lab_id)
            .map_err(lab_error)?;
        let manifest = data.lab_records.manifest(lab_id).map_err(lab_error)?;
        let services = data
            .definitions
            .definitions
            .services
            .keys()
            .map(|id| {
                let entry = self.runtime.entry_instance(&InstanceKey::new(lab_id, id));
                let owner_ids = data
                    .activations
                    .values()
                    .filter(|activation| {
                        activation.lab_id == lab_id
                            && activation.owns()
                            && entry.generation_id.as_ref().is_some_and(|generation| {
                                activation.acquired_generations.get(id) == Some(generation)
                            })
                    })
                    .map(|activation| activation.id.clone())
                    .collect();
                let desired = desired_reference(data, &selections, id, &entry);
                (
                    id.clone(),
                    TargetService {
                        desired,
                        generation_id: entry.generation_id,
                        owner_ids,
                    },
                )
            })
            .collect();
        // Resources remain local declarations. Treat absent or unverified
        // backend identities as conflicts; this adapter performs no restore IO.
        let mut resources = BTreeSet::new();
        for (id, row) in &manifest.resources {
            if let crate::lab_isolation::lab_resources::ResourceState::Owned { identity } =
                &row.state
            {
                use crate::lab_isolation::lab_resources::{CleanupBackend, Observation};
                if matches!(
                    PrivateDirectoryBackend::new(&self.profile_directory).inspect(identity),
                    Observation::Exact(_)
                ) {
                    resources.insert(id.clone());
                }
            }
        }
        Ok((services, resources, data.config_revision, manifest.revision))
    }

    async fn local_snapshot_evidence(
        &self,
        lab_id: &str,
        snapshot: &LabSnapshot,
        selected: &BTreeSet<String>,
    ) -> Result<TargetEvidence, AppError> {
        if selected
            .iter()
            .any(|id| !snapshot.services.contains_key(id))
        {
            return Err(snapshot_error(SnapshotError::InvalidSelection));
        }
        let definitions = {
            let data = self.data.lock().unwrap();
            data.require_known_lab(lab_id)?;
            data.definitions.clone()
        };
        let mut evidence = TargetEvidence {
            versions: BTreeSet::new(),
            credentials: BTreeSet::new(),
        };
        for id in selected {
            let desired = &snapshot.services[id];
            let verified = match &desired.desired {
                VersionReference::Worktree {
                    binding_id,
                    revision,
                    dirty: false,
                } => {
                    if let Some(binding) = definitions.local.bindings.worktrees.get(binding_id) {
                        if definitions
                            .definitions
                            .services
                            .get(id)
                            .is_none_or(|service| service.root_slot != binding.slot)
                        {
                            false
                        } else if let (Ok(reader), Ok(root)) = (
                            WorktreeReader::new(binding.git.clone()),
                            binding.root.canonicalize(),
                        ) {
                            if definitions
                                .local
                                .approved_roots
                                .get(&binding.slot)
                                .is_none_or(|approved| !root.starts_with(approved))
                            {
                                false
                            } else {
                                evidence
                                    .credentials
                                    .extend(binding.environment.iter().filter_map(|entry| {
                                        entry
                                            .credential_ref
                                            .as_ref()
                                            .filter(|name| {
                                                self.runtime.environment.values.contains_key(
                                                    std::ffi::OsStr::new(name.as_str()),
                                                )
                                            })
                                            .cloned()
                                    }));
                                reader.verify_exact_commit(root, revision).await.is_ok()
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                VersionReference::RemoteEndpoint { endpoint_id } => definitions
                    .local
                    .approved_endpoints
                    .contains_key(endpoint_id),
                VersionReference::PublishedImage { .. } | VersionReference::LocalImage { .. } => {
                    if let (Some(binding), Some(artifact)) = (
                        definitions.local.containers.get(id),
                        snapshot_artifact(&desired.desired),
                    ) {
                        self.prepare_image_artifact(
                            &ImageCatalogScope {
                                lab_id: lab_id.into(),
                                service_id: id.clone(),
                            },
                            binding,
                            &artifact,
                            false,
                        )
                        .await
                        .is_ok()
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if verified {
                evidence.versions.insert(desired.desired.clone());
            }
        }
        Ok(evidence)
    }
}

fn desired_reference(
    data: &Data,
    selections: &BTreeMap<String, VersionReference>,
    id: &str,
    entry: &RuntimeEntry,
) -> VersionReference {
    if let Some(artifact) =
        super::image_catalog_bridge::scoped_image_override(data, &entry.lab_id, id)
    {
        return image_reference(&artifact);
    }
    if let Some(binding_id) = data
        .binding_overrides
        .get(&InstanceKey::new(&entry.lab_id, id))
    {
        if let Some(worktree) = entry
            .worktree
            .as_ref()
            .filter(|worktree| &worktree.binding_id == binding_id)
        {
            return VersionReference::Worktree {
                binding_id: worktree.binding_id.clone(),
                revision: worktree.revision.clone(),
                dirty: worktree.dirty,
            };
        }
    }
    if let Some(desired) = selections.get(id) {
        return desired.clone();
    }
    if let Some(crate::dependency_graph::ReadinessProbe::Remote { endpoint_id }) = data
        .definitions
        .definitions
        .readiness
        .get(id)
        .and_then(|policy| policy.probe.as_ref())
    {
        return VersionReference::RemoteEndpoint {
            endpoint_id: endpoint_id.clone(),
        };
    }
    if let Some(binding) = data.definitions.local.containers.get(id) {
        return image_reference(&binding.artifact);
    }
    if let Some(worktree) = &entry.worktree {
        return VersionReference::Worktree {
            binding_id: worktree.binding_id.clone(),
            revision: worktree.revision.clone(),
            dirty: worktree.dirty,
        };
    }
    if let Some(binding) = data
        .definitions
        .local
        .bindings
        .services
        .get(id)
        .and_then(|id| data.definitions.local.bindings.worktrees.get(id))
    {
        if let Some(revision) = &binding.expected_head {
            return VersionReference::Worktree {
                binding_id: binding.id.clone(),
                revision: revision.clone(),
                dirty: false,
            };
        }
    }
    VersionReference::Unresolved {
        binding_id: data.definitions.definitions.services[id].root_slot.clone(),
    }
}

fn image_reference(artifact: &ImageArtifactRef) -> VersionReference {
    match artifact {
        ImageArtifactRef::Published {
            repository,
            digest,
            platform,
        } => VersionReference::PublishedImage {
            repository: repository.clone(),
            digest: digest.clone(),
            platform: platform.clone(),
        },
        ImageArtifactRef::Local {
            image_id,
            platform,
            exact_build,
        } => VersionReference::LocalImage {
            image_id: image_id.clone(),
            platform: platform.clone(),
            recipe_digest: exact_build
                .as_ref()
                .map(|build| build.recipe_digest.clone()),
            build_revision: exact_build.as_ref().map(|build| build.revision.clone()),
        },
    }
}

pub(super) fn snapshot_artifact(version: &VersionReference) -> Option<ImageArtifactRef> {
    match version {
        VersionReference::PublishedImage {
            repository,
            digest,
            platform,
        } => Some(ImageArtifactRef::Published {
            repository: repository.clone(),
            digest: digest.clone(),
            platform: platform.clone(),
        }),
        VersionReference::LocalImage {
            image_id,
            platform,
            recipe_digest,
            build_revision,
        } => Some(ImageArtifactRef::Local {
            image_id: image_id.clone(),
            platform: platform.clone(),
            exact_build: recipe_digest.as_ref().zip(build_revision.as_ref()).map(
                |(recipe_digest, revision)| ExactBuildInputs {
                    recipe_digest: recipe_digest.clone(),
                    revision: revision.clone(),
                },
            ),
        }),
        _ => None,
    }
}

fn snapshot_error(error: SnapshotError) -> AppError {
    use SnapshotError::*;
    let (code, message) = match error {
        InvalidSnapshot | InvalidSelection => (
            "INVALID_LAB_SNAPSHOT",
            "Select services from a valid versioned lab snapshot",
        ),
        PreviewChanged => (
            "LAB_REVIEW_CHANGED",
            "Preview the restore again before applying",
        ),
        Blocked => (
            "LAB_RESTORE_BLOCKED",
            "Resolve missing exact inputs or competing owners before restoring",
        ),
    };
    AppError::new(code, message)
}

use crate::lab_isolation::port_leases::{PortAllocator, PortLease};
use crate::lab_isolation::process_settings::LabProcessBinding;
use sha2::{Digest, Sha256};
use std::ffi::OsString;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabProcessBindingRequest {
    pub lab_id: String,
    pub service_id: String,
    pub expected_session_id: String,
    pub expected_manifest_revision: u64,
    pub binding: LabProcessBinding,
}

pub(super) struct IsolatedAllocation {
    generation: String,
    values: BTreeMap<OsString, OsString>,
    _leases: Vec<PortLease>,
    port_requests: Vec<crate::lab_isolation::port_leases::PortRequest>,
}

impl Data {
    pub(super) fn lab_start_selections(
        &self,
        lab_id: &str,
    ) -> Result<BTreeMap<String, VersionReference>, AppError> {
        #[cfg(test)]
        if self.fixture_labs.contains(lab_id) {
            return Ok(BTreeMap::new());
        }
        self.lab_records
            .desired_selections(lab_id)
            .map_err(lab_error)
    }

    pub(super) fn is_isolated_lab(&self, lab_id: &str) -> bool {
        if lab_id == DEFAULT_LAB_ID {
            return false;
        }
        #[cfg(test)]
        if self.fixture_labs.contains(lab_id) {
            return false;
        }
        true
    }

    pub(super) fn allows_local_http_endpoint(
        &self,
        key: &InstanceKey,
        generation: &str,
        endpoint: &crate::approved_endpoints::EndpointView,
    ) -> bool {
        if !self.is_isolated_lab(key.lab_id()) {
            return true;
        }
        let Ok(address) = endpoint.host.parse::<std::net::IpAddr>() else {
            return false;
        };
        address.is_loopback()
            && self.isolated_allocations.get(key).is_some_and(|stored| {
                stored.generation == generation
                    && stored._leases.iter().any(|lease| {
                        let allocation = lease.allocation();
                        allocation.address == address
                            && allocation.host_port == endpoint.port
                            && allocation.transport
                                == crate::lab_isolation::port_leases::Transport::Tcp
                    })
            })
    }

    pub(super) fn transfer_isolated_allocation(
        &mut self,
        key: &InstanceKey,
        generation: Option<&str>,
    ) {
        if let Some(generation) = generation {
            if let Some(allocation) = self.isolated_allocations.get_mut(key) {
                allocation.generation = generation.into();
            }
        } else {
            self.isolated_allocations.remove(key);
        }
    }

    pub(super) fn isolated_replacement_settings(
        &self,
        key: &InstanceKey,
        generation: &str,
        settings: LaunchSettings,
    ) -> Result<LaunchSettings, AppError> {
        if !self.is_isolated_lab(key.lab_id()) {
            return Ok(settings);
        }
        let allocation = self
            .isolated_allocations
            .get(key)
            .filter(|allocation| allocation.generation == generation)
            .ok_or_else(|| {
                AppError::new(
                    "LAB_RESOURCE_CONFLICT",
                    "The current generation has no verified lab allocation",
                )
            })?;
        settings
            .with_lab_resources(&allocation.values)
            .map_err(|message| AppError::new("LAB_RESOURCE_CONFLICT", message))
    }

    pub(super) fn isolated_process_binding(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<Option<LabProcessBinding>, AppError> {
        if !self.is_isolated_lab(lab_id) {
            return Ok(None);
        }
        let bindings = self
            .lab_records
            .process_bindings(lab_id)
            .map_err(lab_error)?;
        let binding = bindings.get(service_id).cloned().ok_or_else(|| {
            AppError::new(
                "LAB_BINDING_REQUIRED",
                "Configure a dedicated worktree, writable data path and ports for this lab service",
            )
        })?;
        let service = self
            .definitions
            .definitions
            .services
            .get(service_id)
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Unknown service definition"))?;
        if !matches!(
            &self.definitions.local.execution[service_id].execution,
            LocalExecution::Process(_)
        ) || !self
            .definitions
            .local
            .bindings
            .worktrees
            .get(&binding.worktree_binding_id)
            .is_some_and(|worktree| worktree.slot == service.root_slot)
        {
            return Err(AppError::new(
                "LAB_BINDING_REQUIRED",
                "Choose a compatible structured worktree for this lab service",
            ));
        }
        Ok(Some(binding))
    }
}

impl HandyApplication {
    pub fn lab_process_settings(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<(Option<LabProcessBinding>, u64), AppError> {
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        if !data.config.commands.contains_key(service_id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "Unknown service definition",
            ));
        }
        let manifest = data.lab_records.manifest(lab_id).map_err(lab_error)?;
        let mut bindings = data
            .lab_records
            .process_bindings(lab_id)
            .map_err(lab_error)?;
        Ok((bindings.remove(service_id), manifest.revision))
    }

    /// Desktop-only declaration of the private process data and host ports.
    pub fn configure_lab_process(&self, request: LabProcessBindingRequest) -> Result<(), AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(lab_error(LabError::SessionChanged));
        }
        let data = self.data.lock().unwrap();
        data.require_known_lab(&request.lab_id)?;
        if !data.is_isolated_lab(&request.lab_id)
            || data.lab_in_use(&request.lab_id)
            || !request.binding.valid()
        {
            return Err(lab_error(LabError::ManifestConflict));
        }
        let service = data
            .definitions
            .definitions
            .services
            .get(&request.service_id)
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Unknown service definition"))?;
        let selected = data
            .definitions
            .local
            .bindings
            .worktrees
            .get(&request.binding.worktree_binding_id)
            .filter(|worktree| worktree.slot == service.root_slot)
            .ok_or_else(|| {
                AppError::new(
                    "LAB_BINDING_REQUIRED",
                    "Choose a compatible worktree binding",
                )
            })?;
        if !matches!(
            &data.definitions.local.execution[&request.service_id].execution,
            LocalExecution::Process(_)
        ) {
            return Err(AppError::new(
                "LAB_BINDING_REQUIRED",
                "Legacy shell commands are available only in the default lab",
            ));
        }
        self.ensure_worktree_root_available(
            &data,
            &InstanceKey::new(&request.lab_id, &request.service_id),
            selected,
        )?;
        data.lab_records
            .configure_process(
                &request.lab_id,
                &request.service_id,
                request.expected_manifest_revision,
                request.binding,
            )
            .map_err(lab_error)?;
        self.changes.notify();
        Ok(())
    }

    pub(super) async fn start_isolated_worktree(
        &self,
        key: &InstanceKey,
        settings: LaunchSettings,
        revision: u64,
        declaration: &LabProcessBinding,
        dependencies: &[crate::dependency_graph::DependencyEdge],
        request_id: &str,
    ) -> Result<StartDisposition, String> {
        use crate::lab_isolation::lab_resources::{
            resolve_private_resource_directory, CleanupBackend, Observation, ResourceKind,
            ResourceLifetime, ResourceState,
        };
        use crate::lab_isolation::private_directories::create_private_directory;
        let previous = self.runtime.entry_instance(key);
        let dependency_values = self
            .dependency_port_environment(key, declaration, dependencies)
            .await?;
        let (mut values, mut leases) = {
            let mut data = self.data.lock().unwrap();
            data.isolated_allocations.retain(|instance, stored| {
                let entry = self.runtime.entry_instance(instance);
                entry.managed && entry.generation_id.as_ref() == Some(&stored.generation)
            });
            if let Some(existing) = data.isolated_allocations.get(key) {
                (existing.values.clone(), Vec::new())
            } else {
                if previous.managed || previous.status == ProcessStatus::Running {
                    return Err("LAB_RESOURCE_CONFLICT: an unverified process already occupies this instance".into());
                }
                let mut leases = Vec::new();
                let mut values = BTreeMap::new();
                for port in &declaration.ports {
                    let lease = self
                        .port_allocator
                        .reserve(key.lab_id(), &key.encoded(), &port.request)
                        .map_err(|error| {
                            format!("PORT_UNAVAILABLE: {} ({error:?})", port.request.name)
                        })?;
                    values.insert(
                        OsString::from(port.variable.as_str()),
                        OsString::from(lease.allocation().host_port.to_string()),
                    );
                    leases.push(lease);
                }
                let slot = format!(
                    "service-data-{:x}",
                    Sha256::digest(key.command_id().as_bytes())
                );
                let manifest = data
                    .lab_records
                    .manifest(key.lab_id())
                    .map_err(|error| format!("LAB_RESOURCE_CONFLICT: {error:?}"))?;
                let existing = manifest.resources.values().find(|resource| {
                    resource.logical_slot.as_deref() == Some(slot.as_str())
                        && resource.state != ResourceState::Removed
                });
                let path = if let Some(record) = existing {
                    let ResourceState::Owned { identity } = &record.state else {
                        return Err("LAB_RESOURCE_CONFLICT: the service's existing writable data could not be verified".into());
                    };
                    if !matches!(
                        PrivateDirectoryBackend::new(&self.profile_directory).inspect(identity),
                        Observation::Exact(_)
                    ) {
                        return Err("LAB_RESOURCE_CONFLICT: the service's writable data was replaced or could not be verified".into());
                    }
                    resolve_private_resource_directory(
                        &self.profile_directory,
                        key.lab_id(),
                        &record.id,
                    )
                    .map_err(|error| format!("LAB_RESOURCE_CONFLICT: {error:?}"))?
                } else {
                    create_private_directory(
                        &data.lab_records,
                        &self.profile_directory,
                        key.lab_id(),
                        manifest.revision,
                        ResourceKind::FixtureDirectory,
                        ResourceLifetime::Durable,
                        request_id,
                        Some(&slot),
                    )
                    .map_err(|error| format!("LAB_RESOURCE_CONFLICT: {error:?}"))?
                    .1
                };
                values.insert(
                    OsString::from(declaration.data_variable.as_str()),
                    path.into_os_string(),
                );
                (values, leases)
            }
        };
        for (variable, value) in dependency_values {
            if values.get(&variable).is_some_and(|old| old != &value) {
                return Err("LAB_RESOURCE_CONFLICT: a dependency endpoint changed while this service was in use".into());
            }
            values.insert(variable, value);
        }
        let settings = settings.with_lab_resources(&values)?;
        for lease in &mut leases {
            lease.handoff();
        }
        let result = self
            .runtime
            .start_with_settings(key, settings, revision, false)
            .await;
        let current = self.runtime.entry_instance(key);
        if current.managed && previous.generation_id != current.generation_id {
            if let Some(generation) = current.generation_id {
                self.data.lock().unwrap().isolated_allocations.insert(
                    key.clone(),
                    IsolatedAllocation {
                        generation,
                        values,
                        _leases: leases,
                        port_requests: declaration
                            .ports
                            .iter()
                            .map(|port| port.request.clone())
                            .collect(),
                    },
                );
            }
        }
        result
    }
}

impl HandyApplication {
    async fn dependency_port_environment(
        &self,
        key: &InstanceKey,
        declaration: &LabProcessBinding,
        dependencies: &[crate::dependency_graph::DependencyEdge],
    ) -> Result<BTreeMap<OsString, OsString>, String> {
        use crate::lab_isolation::dependency_ports::{
            bind_dependency_ports, EndpointBindingError, ExpectedProvider, ProviderPorts,
        };
        if declaration.dependency_ports.is_empty() {
            return Ok(BTreeMap::new());
        }
        if !crate::runtime::LISTENER_PROOF_SUPPORTED {
            return Err(format!(
                "LAB_PORT_PROOF_UNSUPPORTED: {}",
                crate::runtime::LISTENER_PROOF_UNSUPPORTED_MESSAGE
            ));
        }
        let providers = {
            let data = self.data.lock().unwrap();
            let mut providers = BTreeMap::new();
            for dependency in dependencies {
                let provider = InstanceKey::new(key.lab_id(), &dependency.service_id);
                if let Some(stored) = data.isolated_allocations.get(&provider) {
                    let entry = self.runtime.entry_instance(&provider);
                    if entry.managed
                        && entry.status == ProcessStatus::Running
                        && entry.generation_id.as_deref() == Some(stored.generation.as_str())
                    {
                        providers.insert(
                            dependency.service_id.clone(),
                            (
                                provider.encoded(),
                                stored.generation.clone(),
                                stored
                                    ._leases
                                    .iter()
                                    .map(|lease| lease.allocation().clone())
                                    .collect::<Vec<_>>(),
                            ),
                        );
                    }
                }
            }
            providers
        };
        let expected = providers
            .iter()
            .map(|(service, (instance_id, generation_id, _))| {
                (
                    service.clone(),
                    ExpectedProvider {
                        instance_id,
                        generation_id,
                    },
                )
            })
            .collect();
        let values = bind_dependency_ports(
            key.lab_id(),
            &declaration.dependency_ports,
            &expected,
            |service| {
                providers
                    .get(service)
                    .map(|(instance_id, generation_id, allocations)| ProviderPorts {
                        instance_id,
                        generation_id,
                        allocations,
                    })
            },
        )
        .map_err(|error| match error {
            EndpointBindingError::TransportUnverified => {
                "LAB_DEPENDENCY_PORT_UNVERIFIED: only TCP dependency endpoints can be verified"
                    .into()
            }
            _ => format!("LAB_DEPENDENCY_PORT_UNAVAILABLE: {error:?}"),
        })?;
        for mapping in &declaration.dependency_ports {
            let (_, generation, allocations) = &providers[&mapping.service_id];
            let selected = allocations
                .iter()
                .find(|allocation| allocation.name == mapping.port_name)
                .ok_or("LAB_DEPENDENCY_PORT_UNAVAILABLE: missing declared allocation")?;
            let address = match selected.address {
                std::net::IpAddr::V4(address) if address.is_unspecified() => {
                    std::net::Ipv4Addr::LOCALHOST.into()
                }
                std::net::IpAddr::V6(address) if address.is_unspecified() => {
                    std::net::Ipv6Addr::LOCALHOST.into()
                }
                address => address,
            };
            let provider = InstanceKey::new(key.lab_id(), &mapping.service_id);
            if self
                .owned_tcp_proof(&provider, generation, (address, selected.host_port).into())
                .await
                .is_none()
            {
                return Err("LAB_DEPENDENCY_PORT_UNVERIFIED: the dependency's exact generation does not own the allocated TCP listener".into());
            }
        }
        Ok(values)
    }

    pub(super) fn scoped_tcp_probe(
        &self,
        key: &InstanceKey,
        generation: &str,
        host: std::net::IpAddr,
        port: u16,
    ) -> Option<(std::net::SocketAddr, bool)> {
        let data = self.data.lock().unwrap();
        let isolated = data.is_isolated_lab(key.lab_id());
        let Some(stored) = data.isolated_allocations.get(key) else {
            return (!isolated).then(|| ((host, port).into(), false));
        };
        if stored.generation != generation {
            return None;
        }
        let allocations: Vec<_> = stored
            ._leases
            .iter()
            .map(|lease| lease.allocation().clone())
            .collect();
        use crate::lab_isolation::dependency_ports::{tcp_probe_endpoint, tcp_probe_port};
        let request = tcp_probe_port(stored.port_requests.iter(), host, port)?;
        tcp_probe_endpoint(&allocations, request).map(|endpoint| (endpoint.into(), true))
    }

    pub(super) async fn owned_tcp_proof(
        &self,
        key: &InstanceKey,
        generation: &str,
        endpoint: std::net::SocketAddr,
    ) -> Option<Vec<u64>> {
        let runtime = Arc::clone(&self.runtime);
        let key = key.clone();
        let generation = generation.to_owned();
        tokio::task::spawn_blocking(move || runtime.tcp_listener_proof(&key, &generation, endpoint))
            .await
            .ok()
            .flatten()
    }
}

impl HandyApplication {
    pub(super) fn ensure_replacement_worktree_root(
        &self,
        data: &Data,
        key: &InstanceKey,
        binding: &WorktreeBinding,
    ) -> Result<(), AppError> {
        let isolated = data.isolated_process_binding(key.lab_id(), key.command_id())?;
        if !data.definitions.portable_launch_bindings_ready(
            key.command_id(),
            key.lab_id(),
            Some(&binding.id),
            isolated.as_ref(),
        ) {
            return Err(AppError::new(
                "BINDING_UNRESOLVED",
                "The selected worktree does not satisfy this service's portable bindings",
            ));
        }
        self.ensure_worktree_root_available(data, key, binding)
    }

    pub(super) fn ensure_lab_worktree_retargets(
        &self,
        data: &Data,
        next: &DefinitionDocument,
    ) -> Result<(), AppError> {
        let current = &data.definitions.local.bindings.worktrees;
        let proposed = &next.local.bindings.worktrees;
        let retargeted: BTreeSet<_> = proposed
            .iter()
            .filter(|(id, binding)| {
                current
                    .get(*id)
                    .is_some_and(|previous| previous.root != binding.root)
            })
            .map(|(id, _)| id.as_str())
            .collect();
        if retargeted.is_empty() {
            return Ok(());
        }
        let mut claims = Vec::new();
        for lab in data.lab_records.list().map_err(lab_error)? {
            for id in persisted_worktree_claims(&data.lab_records, &lab.lab_id)? {
                if let Some(binding) = proposed.get(&id) {
                    let changed = retargeted.contains(id.as_str());
                    let root = match binding.root.canonicalize() {
                        Ok(root) => root,
                        Err(_) if changed => return Err(lab_error(LabError::ReadFailed)),
                        Err(_) => binding.root.clone(),
                    };
                    claims.push((lab.lab_id.clone(), root, changed));
                }
            }
        }
        for (lab, root, changed) in &claims {
            if *changed
                && claims.iter().any(|(other_lab, other_root, _)| {
                    lab != other_lab
                        && (root.starts_with(other_root) || other_root.starts_with(root))
                })
            {
                return Err(AppError::new(
                    "LAB_RESOURCE_CONFLICT",
                    "The worktree change overlaps a root already declared by another lab",
                ));
            }
        }
        Ok(())
    }

    fn ensure_worktree_root_available(
        &self,
        data: &Data,
        key: &InstanceKey,
        binding: &WorktreeBinding,
    ) -> Result<(), AppError> {
        let root = binding
            .root
            .canonicalize()
            .map_err(|_| lab_error(LabError::ReadFailed))?;
        for lab in data.lab_records.list().map_err(lab_error)? {
            if lab.lab_id == key.lab_id() {
                continue;
            }
            let mut worktrees = persisted_worktree_claims(&data.lab_records, &lab.lab_id)?;
            worktrees.extend(
                data.binding_overrides
                    .iter()
                    .filter(|(instance, _)| instance.lab_id() == lab.lab_id)
                    .map(|(_, binding_id)| binding_id.clone()),
            );
            for id in data.config.commands.keys() {
                let entry = self
                    .runtime
                    .entry_instance(&InstanceKey::new(&lab.lab_id, id));
                if entry.managed {
                    if let Some(evidence) = entry.worktree {
                        worktrees.insert(evidence.binding_id);
                    }
                }
            }
            if worktrees
                .iter()
                .filter_map(|id| data.definitions.local.bindings.worktrees.get(id))
                .any(|other| {
                    other
                        .root
                        .canonicalize()
                        .is_ok_and(|other| root.starts_with(&other) || other.starts_with(&root))
                })
            {
                return Err(AppError::new(
                    "LAB_RESOURCE_CONFLICT",
                    "Another lab already declares this worktree root",
                ));
            }
        }
        Ok(())
    }
}

fn persisted_worktree_claims(
    records: &LabRecords,
    lab_id: &str,
) -> Result<BTreeSet<String>, AppError> {
    let mut worktrees: BTreeSet<_> = records
        .process_bindings(lab_id)
        .map_err(lab_error)?
        .into_values()
        .map(|binding| binding.worktree_binding_id)
        .collect();
    worktrees.extend(
        records
            .desired_selections(lab_id)
            .map_err(lab_error)?
            .into_values()
            .filter_map(|version| match version {
                VersionReference::Worktree { binding_id, .. } => Some(binding_id),
                _ => None,
            }),
    );
    Ok(worktrees)
}

#[cfg(test)]
mod configuration_tests {
    use super::*;
    use crate::definitions::Program;
    use crate::lab_isolation::process_settings::LabProcessBinding;

    #[tokio::test]
    async fn initial_lab_process_binding_can_be_configured() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        app.save_project(
            Project {
                id: "project".into(),
                name: "Project".into(),
                base_dir: directory.to_string_lossy().into_owned(),
                command_ids: Vec::new(),
            },
            vec![HandyCommand {
                id: "service".into(),
                project_id: "project".into(),
                name: "Service".into(),
                command: "unused".into(),
                cwd: ".".into(),
                stop_command: None,
                status_command: None,
            }],
            app.snapshot().config_revision,
        )
        .unwrap();
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Fixture".into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        {
            // Supply inert structured metadata; configuring a lab must not run Git or the program.
            let mut data = app.data.lock().unwrap();
            data.definitions
                .local
                .execution
                .get_mut("service")
                .unwrap()
                .execution = LocalExecution::Process(ProcessExecution {
                start: Program {
                    executable: "fixture-command".into(),
                    args: Vec::new(),
                },
                status: None,
                cleanup: None,
            });
            data.definitions.local.bindings.worktrees.insert(
                "binding".into(),
                WorktreeBinding {
                    id: "binding".into(),
                    name: "Fixture worktree".into(),
                    slot: "project".into(),
                    root: directory.clone(),
                    git: directory.join("unused"),
                    expected_head: None,
                    environment: Vec::new(),
                },
            );
        }
        let binding = LabProcessBinding {
            worktree_binding_id: "binding".into(),
            data_variable: "FIXTURE_DATA".into(),
            ports: Vec::new(),
            dependency_ports: Vec::new(),
        };
        app.configure_lab_process(LabProcessBindingRequest {
            lab_id: lab.lab_id.clone(),
            service_id: "service".into(),
            expected_session_id: app.changes.session_id.clone(),
            expected_manifest_revision: app.lab_resource_manifest(&lab.lab_id).unwrap().revision,
            binding: binding.clone(),
        })
        .unwrap();
        assert_eq!(
            app.data
                .lock()
                .unwrap()
                .isolated_process_binding(&lab.lab_id, "service")
                .unwrap(),
            Some(binding),
        );
        {
            use crate::dependency_graph::{ReadinessPolicy, ReadinessProbe};
            app.data
                .lock()
                .unwrap()
                .definitions
                .definitions
                .readiness
                .insert(
                    "service".into(),
                    ReadinessPolicy {
                        probe: Some(ReadinessProbe::Tcp {
                            host: std::net::Ipv4Addr::LOCALHOST.into(),
                            port: 54321,
                        }),
                        ..ReadinessPolicy::default()
                    },
                );
        }
        let target = TargetRef {
            kind: TargetKind::Command,
            id: "service".into(),
        };
        let error = app.preview_launch_plan(&target, &lab.lab_id).unwrap_err();
        assert_eq!(
            error.code,
            if crate::runtime::LISTENER_PROOF_SUPPORTED {
                "LAB_TCP_PROBE_UNBOUND"
            } else {
                "LAB_PORT_PROOF_UNSUPPORTED"
            }
        );
        assert!(app.preview_launch_plan(&target, DEFAULT_LAB_ID).is_ok());
        assert!(app.snapshot().operations.is_empty());
        crate::core_tests::close_profile(app, &directory).await;
    }

    #[tokio::test]
    async fn restored_worktree_claims_conflict_in_both_lab_orders() {
        use crate::lab_isolation::lab_snapshots::RestoreChange;

        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Isolation fixture".into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        let nested = directory.join("nested-worktree");
        std::fs::create_dir(&nested).unwrap();
        let parent = WorktreeBinding {
            id: "parent".into(),
            name: "Parent".into(),
            slot: "slot".into(),
            root: directory.clone(),
            git: directory.join("unused"),
            expected_head: None,
            environment: Vec::new(),
        };
        let child = WorktreeBinding {
            id: "child".into(),
            root: nested,
            ..parent.clone()
        };
        {
            let mut data = app.data.lock().unwrap();
            data.definitions
                .local
                .bindings
                .worktrees
                .insert(parent.id.clone(), parent.clone());
            data.definitions
                .local
                .bindings
                .worktrees
                .insert(child.id.clone(), child.clone());
            for (claimed_lab, existing, incoming_lab, incoming) in [
                (lab.lab_id.as_str(), &child, DEFAULT_LAB_ID, &parent),
                (DEFAULT_LAB_ID, &parent, lab.lab_id.as_str(), &child),
            ] {
                data.lab_records
                    .apply_desired_restore(&RestoreIntent {
                        lab_id: claimed_lab.into(),
                        expected_config_revision: data.config_revision,
                        expected_manifest_revision: data
                            .lab_records
                            .manifest(claimed_lab)
                            .unwrap()
                            .revision,
                        changes: vec![RestoreChange {
                            service_id: "service".into(),
                            current: None,
                            selected: VersionReference::Worktree {
                                binding_id: existing.id.clone(),
                                revision: "a".repeat(40),
                                dirty: false,
                            },
                        }],
                    })
                    .unwrap();
                let error = app
                    .ensure_worktree_root_available(
                        &data,
                        &InstanceKey::new(incoming_lab, "service"),
                        incoming,
                    )
                    .unwrap_err();
                assert_eq!(error.code, "LAB_RESOURCE_CONFLICT");
            }
        }
        crate::core_tests::close_profile(app, &directory).await;
    }
}

#[cfg(test)]
mod resource_summary_tests {
    use super::*;
    use crate::ipc::{connect, LocalEndpoint};
    use crate::lab_isolation::lab_resources::{
        begin_creation, ResourceKind, ResourceLifetime, ResourceState, RetentionReason,
    };
    use crate::lab_isolation::port_leases::{PortRequest, Transport};
    use rmcp::{model::CallToolRequestParams, ServiceExt};

    #[tokio::test]
    async fn cleanup_preview_survives_an_apply_for_the_wrong_lab() {
        let fixture = crate::core_tests::Fixture::new();
        let app = &fixture.app;
        let session = &app.changes.session_id;
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Cleanup scope fixture".into(),
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        let preview = app
            .preview_lab_cleanup(LabCleanupRequest {
                lab_id: lab.lab_id.clone(),
                expected_session_id: session.clone(),
                include_durable_data: false,
            })
            .unwrap();
        let apply = LabCleanupApply {
            lab_id: lab.lab_id,
            expected_session_id: session.clone(),
            preview_id: preview.preview_id,
            durable_data_confirmed: false,
        };
        let wrong_lab = app
            .apply_lab_cleanup(LabCleanupApply {
                lab_id: DEFAULT_LAB_ID.into(),
                ..apply.clone()
            })
            .await;
        let correct_lab = app.apply_lab_cleanup(apply.clone()).await;
        fixture.close().await;
        assert_eq!(wrong_lab.unwrap_err().code, "LAB_REVIEW_CHANGED");
        assert_eq!(correct_lab.unwrap().lab_id, apply.lab_id);
    }

    #[tokio::test]
    async fn lab_resource_inspection_is_opt_in_scoped_and_recorded_only() {
        let directory = std::env::temp_dir().join(format!("hs-{}", Uuid::new_v4().simple()));
        std::fs::create_dir(&directory).unwrap();
        let app = HandyApplication::open(directory.clone()).unwrap();
        let lab = |name: &str| {
            app.create_lab(LabCreateRequest {
                name: name.into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap()
        };
        let selected = lab("Selected fixture");
        let neighbor = lab("Neighbor fixture");
        let records = app.data.lock().unwrap().lab_records.clone();
        let record = |lab: &LabRecord, kind, lifetime, private: &str| {
            let revision = records.manifest(&lab.lab_id).unwrap().revision;
            begin_creation(
                &records,
                &lab.lab_id,
                revision,
                kind,
                lifetime,
                private,
                None,
            )
            .unwrap()
        };
        let retained = record(
            &selected,
            ResourceKind::DockerVolume,
            ResourceLifetime::Durable,
            "fixture-private-owner",
        );
        let revision = records.manifest(&selected.lab_id).unwrap().revision;
        records
            .mutate_manifest(&selected.lab_id, revision, |resources| {
                resources.get_mut(&retained.id).unwrap().state = ResourceState::Retained {
                    identity: None,
                    reason: RetentionReason::MountsUnverified,
                };
                Ok(())
            })
            .unwrap();
        record(
            &neighbor,
            ResourceKind::DockerNetwork,
            ResourceLifetime::Disposable,
            "fixture-neighbor-owner",
        );
        let lease = |lab: &LabRecord, service: &str| {
            app.port_allocator
                .reserve(
                    &lab.lab_id,
                    &InstanceKey::new(&lab.lab_id, service).encoded(),
                    &PortRequest {
                        name: "fixture-port".into(),
                        address: "127.0.0.1".parse().unwrap(),
                        port: 0,
                        transport: Transport::Tcp,
                    },
                )
                .unwrap()
        };
        let selected_lease = lease(&selected, "fixture-api");
        let neighbor_lease = lease(&neighbor, "fixture-neighbor");
        let lease_only = app.inspect_lab(DEFAULT_LAB_ID).unwrap();
        let default_lease = lease(&lease_only, "fixture-lease-only");

        let endpoint = LocalEndpoint::start(app.clone(), &directory).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        let client = ()
            .serve(
                connect(&PathBuf::from(status.connection_file))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        let inspect = |arguments: Value| {
            CallToolRequestParams::new("handy_lab_inspect")
                .with_arguments(arguments.as_object().unwrap().clone())
        };
        let identity = client
            .call_tool(inspect(json!({"labId":selected.lab_id})))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(identity, serde_json::to_value(&selected).unwrap());

        let before = std::fs::read(directory.join("labs-v1.json")).unwrap();
        let response = client
            .call_tool(inspect(json!({"labId":selected.lab_id,"resources":true})))
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(false), "{response:?}");
        let mut data = response.structured_content.unwrap();
        let resources = data.as_object_mut().unwrap().remove("resources").unwrap();
        assert_eq!(data, identity);
        assert_eq!(resources["source"], "recordedLocalState");
        assert_eq!(resources["liveVerified"], false);
        assert_eq!(resources["status"], "inUse");
        assert_eq!(resources["manifestRevision"], revision + 1);
        assert_eq!(
            resources["counts"],
            json!([{
                "kind":"dockerVolume","lifetime":"durable","state":"retained","count":1
            }])
        );
        assert_eq!(resources["retainedReviewCount"], 1);
        assert_eq!(
            resources["retainedByReason"],
            json!([{"reason":"mountsUnverified","count":1}])
        );
        assert_eq!(resources["portLeases"]["activeCount"], 1);
        assert_eq!(resources["portLeases"]["tcpCount"], 1);
        assert_eq!(resources["serviceIds"], json!(["fixture-api"]));
        assert_eq!(resources["images"]["runningKnownCount"], 0);
        let payload = resources.to_string();
        assert!(!payload.contains("fixture-private-owner"));
        assert!(!payload.contains(&retained.id));
        assert!(!payload.contains("fixture-neighbor"));
        assert_eq!(
            std::fs::read(directory.join("labs-v1.json")).unwrap(),
            before
        );

        let lease_summary = client
            .call_tool(inspect(json!({"labId":lease_only.lab_id,"resources":true})))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(lease_summary["resources"]["status"], "inUse");
        assert_eq!(lease_summary["resources"]["portLeases"]["activeCount"], 1);
        assert_eq!(
            lease_summary["resources"]["serviceIds"],
            json!(["fixture-lease-only"])
        );
        assert_eq!(lease_summary["resources"]["counts"], json!([]));
        drop(selected_lease);
        let retained_only = client
            .call_tool(inspect(json!({"labId":selected.lab_id,"resources":true})))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(retained_only["resources"]["status"], "needsReview");
        assert_eq!(retained_only["resources"]["portLeases"]["activeCount"], 0);
        assert_eq!(retained_only["resources"]["retainedReviewCount"], 1);

        let invalid = client
            .call_tool(inspect(json!({"labId":selected.lab_id,"resources":"yes"})))
            .await
            .unwrap();
        assert_eq!(invalid.is_error, Some(true));
        let snapshot = client
            .call_tool(
                CallToolRequestParams::new("handy_lab_snapshot").with_arguments(
                    json!({"labId":selected.lab_id,"resources":true})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(snapshot.is_error, Some(true));

        client.cancel().await.unwrap();
        drop(endpoint);
        drop((default_lease, neighbor_lease));
        crate::core_tests::close_profile(app, &directory).await;
    }
}
