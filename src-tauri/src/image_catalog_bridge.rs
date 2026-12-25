use super::container_settings_application::{scoped_container_settings, settings_summary};
use super::*;
use crate::execution_bindings::compose::{
    inspect_compose_json_for_connectivity, ComposeError, ComposeInputs, ComposePlan,
};
use crate::execution_bindings::docker_images::{DockerImage, LocalDockerImages, SelectorCache};
use crate::execution_bindings::docker_lifecycle::{DockerLifecycle, PreparedImage};
use crate::execution_bindings::docker_settings::DockerSettingsError;
use crate::execution_bindings::image_catalog_app::{
    ImageArtifactRef, ImageAuthority, ImageCandidatePage, ImageCandidateRecord, ImageCatalogApp,
    ImageCatalogError, ImageCatalogRequest, ImageCatalogScope, ImageEvidence, ImagePreviewRequest,
    ImageSwitchIntent, ImageSwitchRequest, ImageVersionPreview, ImageVersionRecord,
};
use crate::execution_bindings::image_source::ImageSelection;
use crate::execution_bindings::image_source::{BuildInputs, ExactLocalBuild};
use crate::execution_bindings::registry_discovery::{
    self, ImageDiscoverRequest, ImageDiscoveryPage, RegistryError, RegistrySource,
    RegistrySourceSave,
};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerBinding {
    pub docker_executable: PathBuf,
    pub docker_config: PathBuf,
    pub docker_context: String,
    pub artifact: ImageArtifactRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose: Option<ComposeSourceBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connectivity: Option<ContainerConnectivity>,
    #[serde(default)]
    pub candidates: Vec<ImageCandidateRecord>,
    #[serde(default)]
    pub list_local_images: bool,
}

pub(crate) struct PreparedContainerBinding {
    service_id: String,
    binding: Option<ContainerBinding>,
    expected_config_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComposeSourceBinding {
    pub worktree_binding_id: String,
    pub compose_path: PathBuf,
    pub service_id: String,
}

impl ComposeSourceBinding {
    fn valid(&self) -> bool {
        use std::path::{Component, Path};
        let safe = |id: &str| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        };
        safe(&self.worktree_binding_id)
            && safe(&self.service_id)
            && !self.compose_path.as_os_str().is_empty()
            && self.compose_path.as_os_str().len() <= 1024
            && self
                .compose_path
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
            && Path::new(&self.compose_path)
                .extension()
                .and_then(std::ffi::OsStr::to_str)
                == Some("json")
    }
}

impl ContainerBinding {
    pub(super) fn connectivity_for(&self, lab_id: &str) -> Option<&ContainerConnectivity> {
        self.connectivity
            .as_ref()
            .filter(|member| member.lab_id == lab_id)
    }

    pub(crate) fn validate(&self) -> bool {
        self.docker_executable.is_absolute()
            && self.docker_config.is_absolute()
            && !self.docker_context.is_empty()
            && self.docker_context.len() <= 64
            && self.artifact.valid()
            && self
                .compose
                .as_ref()
                .is_none_or(ComposeSourceBinding::valid)
            && self
                .connectivity
                .as_ref()
                .is_none_or(ContainerConnectivity::valid)
            && self.candidates.len() <= 200
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DurableImageIntent {
    preview_id: String,
    intent: ImageSwitchIntent,
}

#[derive(Default)]
pub(super) struct ImageOperations {
    catalog: ImageCatalogApp,
    engines: std::collections::HashMap<ContainerBindingKey, Arc<LocalDockerImages>>,
    versions: BTreeMap<ImageCatalogScope, ImageVersionRecord>,
    overrides: BTreeMap<ImageCatalogScope, ImageArtifactRef>,
    trusted_builds: BTreeMap<ImageCatalogScope, Vec<ImageArtifactRef>>,
    build_previews: BTreeMap<String, PendingBuild>,
    approved_builds: BTreeMap<String, ApprovedBuildOperation>,
    queued_builds: BTreeMap<String, ApprovedBuildOperation>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ContainerBindingKey {
    executable: PathBuf,
    config: PathBuf,
    context: String,
}

impl From<&ContainerBinding> for ContainerBindingKey {
    fn from(binding: &ContainerBinding) -> Self {
        Self {
            executable: binding.docker_executable.clone(),
            config: binding.docker_config.clone(),
            context: binding.docker_context.clone(),
        }
    }
}

fn image_review_authority(actor: &Actor) -> &str {
    if actor.full_definition_control {
        "full-agent-control"
    } else {
        &actor.kind
    }
}

fn image_error(error: ImageCatalogError) -> AppError {
    use ImageCatalogError::*;
    let (code, message) = match error {
        InvalidScope => ("INVALID_TARGET", "Choose a valid lab and service"),
        InvalidFilter => (
            "INVALID_FILTER",
            "Use valid image filters and a limit between 1 and 200",
        ),
        InvalidCandidate | DuplicateCandidate => (
            "INVALID_IMAGE_CANDIDATE",
            "Image candidate records are invalid or ambiguous",
        ),
        TooManyCandidates | TooManyPreviews => (
            "RUNTIME_BUSY",
            "The image catalog or preview capacity is full",
        ),
        CandidateNotFound => (
            "TARGET_NOT_FOUND",
            "The image candidate is no longer available",
        ),
        CandidateUnavailable => (
            "IMAGE_UNAVAILABLE",
            "The selected record does not contain a runnable image",
        ),
        OwnershipConflict => (
            "INSTANCE_SHARED",
            "Release competing activations before replacing this instance",
        ),
        SessionChanged => ("SESSION_CHANGED", "Read a fresh runtime snapshot"),
        PreviewExpired | StalePreview => (
            "IMAGE_PREVIEW_CHANGED",
            "Preview the image again before applying",
        ),
        PullApprovalRequired => (
            "PULL_APPROVAL_REQUIRED",
            "Preview the exact digest again with pull approval",
        ),
        Artifact(_) => (
            "IMAGE_UNAVAILABLE",
            "The exact image or its provenance could not be verified",
        ),
    };
    AppError::new(code, message)
}

fn docker_unavailable() -> AppError {
    AppError::new(
        "DOCKER_UNAVAILABLE",
        "The configured local Docker engine could not be verified",
    )
}

pub(super) fn scope_binding(
    data: &Data,
    scope: &ImageCatalogScope,
) -> Result<ContainerBinding, AppError> {
    data.require_known_lab(&scope.lab_id)?;
    service_binding(data, &scope.service_id)
}

fn service_binding(data: &Data, service_id: &str) -> Result<ContainerBinding, AppError> {
    if !data.config.commands.contains_key(service_id) {
        return Err(AppError::new(
            "TARGET_NOT_FOUND",
            "The service is unavailable",
        ));
    }
    data.definitions
        .local
        .containers
        .get(service_id)
        .cloned()
        .ok_or_else(|| {
            AppError::new(
                "CONTAINER_BINDING_REQUIRED",
                "Configure a local container binding for this service",
            )
        })
}

pub(super) fn settings_approval_artifact(
    data: &Data,
    scope: &ImageCatalogScope,
    binding: &ContainerBinding,
    candidate: Option<&str>,
    restore: bool,
) -> Result<ImageArtifactRef, AppError> {
    if restore && candidate.is_some() {
        return Err(AppError::new(
            "INVALID_LOCAL_INPUTS",
            "Choose one exact image to approve",
        ));
    }
    let versions = versions(data, scope);
    if !restore && candidate.is_none() {
        return Ok(versions.current.unwrap_or_else(|| binding.artifact.clone()));
    }
    cache_catalog_configuration(data, scope, binding)?;
    data.image_operations
        .catalog
        .candidate_artifact(
            &ImagePreviewRequest {
                scope: scope.clone(),
                candidate_id: candidate.map(str::to_owned),
                restore,
                pull_requested: false,
                expected_session_id: String::new(),
            },
            &versions,
        )
        .map_err(image_error)
}

fn versions(data: &Data, scope: &ImageCatalogScope) -> ImageVersionRecord {
    data.image_operations
        .versions
        .get(scope)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn scoped_image_override(
    data: &Data,
    lab_id: &str,
    service_id: &str,
) -> Option<ImageArtifactRef> {
    data.image_operations
        .overrides
        .get(&ImageCatalogScope {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
        })
        .cloned()
}

pub(super) fn clear_scoped_image_override(data: &mut Data, lab_id: &str, service_id: &str) {
    data.image_operations.overrides.remove(&ImageCatalogScope {
        lab_id: lab_id.into(),
        service_id: service_id.into(),
    });
}

fn instance(scope: &ImageCatalogScope) -> InstanceKey {
    InstanceKey::new(&scope.lab_id, &scope.service_id)
}

fn compose_error(error: ComposeError) -> AppError {
    use ComposeError::*;
    let (code, message) = match error {
        PathNotApproved => (
            "COMPOSE_SOURCE_NOT_APPROVED",
            "Select a Compose JSON file inside the approved worktree",
        ),
        ServiceMissing => (
            "COMPOSE_SERVICE_MISSING",
            "The selected Compose service is missing",
        ),
        ImageNotPinned => (
            "COMPOSE_IMAGE_NOT_PINNED",
            "Pin the selected Compose service to an exact digest or immutable local image ID",
        ),
        DependencyNotSelected | DependencyOrderingUnavailable => (
            "COMPOSE_DEPENDENCY_UNSUPPORTED",
            "Declare dependencies in Handy and omit depends_on from this isolated Compose service",
        ),
        ConnectedSourceRequired => (
            "COMPOSE_CONNECTIVITY_UNSUPPORTED",
            "Connected Compose must omit network_mode and custom network and port declarations",
        ),
        _ => (
            "COMPOSE_CONFIGURATION_UNSUPPORTED",
            "Use self-contained Compose JSON with an immutable image and no custom networking",
        ),
    };
    AppError::new(code, message)
}

fn compose_plan(
    data: &Data,
    scope: &ImageCatalogScope,
    binding: &ContainerBinding,
) -> Result<Option<ComposePlan>, AppError> {
    let Some(compose) = &binding.compose else {
        return Ok(None);
    };
    let service = data
        .definitions
        .definitions
        .services
        .get(&scope.service_id)
        .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "The service is unavailable"))?;
    let worktree = data
        .definitions
        .local
        .bindings
        .worktrees
        .get(&compose.worktree_binding_id)
        .filter(|binding| binding.slot == service.root_slot)
        .ok_or_else(|| compose_error(ComposeError::PathNotApproved))?;
    let approved = data
        .definitions
        .local
        .approved_roots
        .get(&worktree.slot)
        .ok_or_else(|| compose_error(ComposeError::PathNotApproved))?;
    let canonical = worktree
        .root
        .canonicalize()
        .map_err(|_| compose_error(ComposeError::PathNotApproved))?;
    if canonical != worktree.root || !canonical.starts_with(approved) {
        return Err(compose_error(ComposeError::PathNotApproved));
    }
    let platform = binding.artifact.project().platform;
    let mut fingerprint = Sha256::new();
    for input in [
        scope.lab_id.as_bytes(),
        compose.worktree_binding_id.as_bytes(),
        compose.compose_path.as_os_str().as_encoded_bytes(),
    ] {
        fingerprint.update(input.len().to_be_bytes());
        fingerprint.update(input);
    }
    let hash = format!("{:x}", fingerprint.finalize());
    let project = format!("handy-{}", &hash[..32]);
    let plan = inspect_compose_json_for_connectivity(
        ComposeInputs {
            approved_root: &canonical,
            compose_path: &compose.compose_path,
            project_name: &project,
            service_id: &compose.service_id,
            explicit_services: &[&compose.service_id],
            selected_platform: &platform,
        },
        binding.connectivity_for(&scope.lab_id).is_some(),
    )
    .map_err(compose_error)?;
    let matches = match (plan.selection(false), &binding.artifact) {
        (
            ImageSelection::Published {
                repository, digest, ..
            },
            ImageArtifactRef::Published {
                repository: expected_repository,
                digest: expected_digest,
                ..
            },
        ) => repository == expected_repository && digest == expected_digest,
        (
            ImageSelection::Local { image_id, .. },
            ImageArtifactRef::Local {
                image_id: expected_image,
                ..
            },
        ) => image_id == expected_image,
        _ => false,
    };
    if !matches {
        return Err(AppError::new(
            "COMPOSE_IMAGE_CHANGED",
            "The selected Compose service no longer matches the approved base image",
        ));
    }
    Ok(Some(plan))
}

fn validate_compose_candidate(
    compose: Option<&ComposePlan>,
    artifact: &ImageArtifactRef,
) -> Result<(), AppError> {
    if compose.is_some_and(|plan| plan.platform() != artifact.project().platform) {
        return Err(AppError::new(
            "COMPOSE_PLATFORM_CONFLICT",
            "The candidate must match the approved Compose service platform",
        ));
    }
    Ok(())
}

fn configured_candidate(artifact: &ImageArtifactRef) -> ImageCandidateRecord {
    ImageCandidateRecord {
        candidate_id: "configured-image".into(),
        source_id: "configured".into(),
        pull_request: None,
        commit: match artifact {
            ImageArtifactRef::Local {
                exact_build: Some(build),
                ..
            } => Some(build.revision.clone()),
            _ => None,
        },
        tag: None,
        recorded_at: 0,
        evidence: match artifact {
            ImageArtifactRef::Published { .. } => ImageEvidence::PublishedDigest,
            ImageArtifactRef::Local {
                exact_build: Some(_),
                ..
            } => ImageEvidence::ExactLocalBuild,
            _ => ImageEvidence::InspectedLocalImage,
        },
        artifact: Some(artifact.clone()),
    }
}

fn cache_catalog_configuration(
    data: &Data,
    scope: &ImageCatalogScope,
    binding: &ContainerBinding,
) -> Result<(), AppError> {
    let mut sources = BTreeMap::<&str, Vec<ImageCandidateRecord>>::new();
    sources
        .entry("configured")
        .or_default()
        .push(configured_candidate(&binding.artifact));
    for candidate in &binding.candidates {
        if candidate.source_id == "local-cache" {
            return Err(image_error(ImageCatalogError::InvalidCandidate));
        }
        sources
            .entry(&candidate.source_id)
            .or_default()
            .push(candidate.clone());
    }
    for (source, candidates) in sources {
        data.image_operations
            .catalog
            .refresh_source(scope.clone(), source, candidates)
            .map_err(image_error)?;
    }
    let recent = data
        .receipts
        .local_build_receipts(&scope.lab_id, &scope.service_id, None)
        .map_err(receipt_read_error)?;
    let mut restored = BTreeMap::new();
    for receipt in recent {
        if let Some(artifact) = receipt.build_artifact {
            let candidate = trusted_build_candidate(
                &artifact.image_id,
                &artifact.revision,
                &artifact.recipe_digest,
                &artifact.platform,
                receipt.created_at,
            );
            restored
                .entry(candidate.candidate_id.clone())
                .or_insert(candidate);
        }
    }
    data.image_operations
        .catalog
        .refresh_source(scope.clone(), "local-build", restored.into_values())
        .map_err(image_error)?;
    Ok(())
}

impl HandyApplication {
    pub(super) async fn local_container_engine(
        &self,
        binding: &ContainerBinding,
    ) -> Result<Arc<LocalDockerImages>, AppError> {
        let key = ContainerBindingKey::from(binding);
        if let Some(configured) = self
            .data
            .lock()
            .unwrap()
            .image_operations
            .engines
            .get(&key)
            .cloned()
        {
            return Ok(configured);
        }
        let opened = Arc::new(
            LocalDockerImages::open(key.executable.clone(), key.config.clone(), &key.context)
                .await
                .map_err(|_| docker_unavailable())?,
        );
        let mut data = self.data.lock().unwrap();
        Ok(data
            .image_operations
            .engines
            .entry(key)
            .or_insert(opened)
            .clone())
    }

    pub fn list_images(
        &self,
        request: ImageCatalogRequest,
    ) -> Result<ImageCandidatePage, AppError> {
        let data = self.data.lock().unwrap();
        let binding = scope_binding(&data, &request.scope)?;
        cache_catalog_configuration(&data, &request.scope, &binding)?;
        data.image_operations
            .catalog
            .list(&request, &versions(&data, &request.scope))
            .map_err(image_error)
    }

    pub async fn refresh_images(
        &self,
        request: ImageCatalogRequest,
    ) -> Result<ImageCandidatePage, AppError> {
        let binding = {
            let data = self.data.lock().unwrap();
            scope_binding(&data, &request.scope)?
        };
        if binding.list_local_images {
            let engine = self.local_container_engine(&binding).await?;
            let mut cursor = None;
            let mut candidates = Vec::new();
            // Bound explicit discovery to four daemon pages. Report a bounded
            // scope overflow instead of silently publishing a partial catalog.
            for _ in 0..4 {
                let page = engine
                    .list(cursor.as_deref(), 50)
                    .await
                    .map_err(|_| docker_unavailable())?;
                candidates.extend(page.images.into_iter().map(|image| ImageCandidateRecord {
                    candidate_id: format!("local-{}", image.image_id.trim_start_matches("sha256:")),
                    source_id: "local-cache".into(),
                    pull_request: None,
                    commit: None,
                    tag: None,
                    recorded_at: 0,
                    evidence: ImageEvidence::InspectedLocalImage,
                    artifact: Some(ImageArtifactRef::Local {
                        image_id: image.image_id,
                        platform: image.platform,
                        exact_build: None,
                    }),
                }));
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            if cursor.is_some() {
                return Err(image_error(ImageCatalogError::TooManyCandidates));
            }
            let data = self.data.lock().unwrap();
            if scope_binding(&data, &request.scope)? != binding {
                return Err(image_error(ImageCatalogError::StalePreview));
            }
            data.image_operations
                .catalog
                .refresh_source(request.scope.clone(), "local-cache", candidates)
                .map_err(image_error)?;
        }
        self.list_images(request)
    }

    fn require_verified_image_instance(&self, key: &InstanceKey) -> Result<(), AppError> {
        if self.runtime.frozen_container(key).is_none() {
            return Err(AppError::new(
                "INSTANCE_NOT_RUNNING",
                "Start a verified container generation before choosing an image",
            ));
        }
        Ok(())
    }

    pub async fn preview_image_switch(
        &self,
        request: ImagePreviewRequest,
        actor: Actor,
    ) -> Result<ImageVersionPreview, AppError> {
        let _network_guard = self.network_gate.lock().await;
        let (binding, artifact, generation, previous, settings, current_id) = {
            let data = self.data.lock().unwrap();
            let binding = scope_binding(&data, &request.scope)?;
            let compose = compose_plan(&data, &request.scope, &binding)?;
            let key = instance(&request.scope);
            let (_, entry) = self.sole_binding_owner(&data, &key)?;
            self.require_verified_image_instance(&key)?;
            let previous = self
                .runtime
                .frozen_container(&key)
                .ok_or_else(|| image_error(ImageCatalogError::StalePreview))?;
            cache_catalog_configuration(&data, &request.scope, &binding)?;
            let current = versions(&data, &request.scope);
            let artifact = data
                .image_operations
                .catalog
                .candidate_artifact(&request, &current)
                .map_err(image_error)?;
            if current.current.as_ref() == Some(&artifact) {
                return Err(AppError::new(
                    "IMAGE_ALREADY_SELECTED",
                    "This exact image is already selected for the instance",
                ));
            }
            validate_compose_candidate(compose.as_ref(), &artifact)?;
            let settings = self.checked_launch_settings(&data, &key, &binding, &artifact)?;
            if previous.input_revision != settings.as_ref().map(|settings| settings.input_revision)
            {
                return Err(image_error(ImageCatalogError::StalePreview));
            }
            let current_id = entry.container.and_then(|container| container.runtime_id);
            (
                binding,
                artifact,
                entry.generation_id,
                previous,
                settings,
                current_id,
            )
        };
        if let Some(identity) = previous.prepared.network_identity() {
            self.verify_scoped_bridge(&previous.docker, identity)
                .await?;
        }
        let engine = self.local_container_engine(&binding).await?;
        if settings.is_some() {
            DockerLifecycle::new(&engine)
                .verify_local_settings(&previous.prepared, current_id.as_deref())
                .await
                .map_err(local_settings_error)?;
        }
        let observed = observe_image(&engine, &artifact).await?;
        let cache = SelectorCache::new(&observed);
        let data = self.data.lock().unwrap();
        if scope_binding(&data, &request.scope)? != binding {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        let key = instance(&request.scope);
        let (owner, entry) = self.sole_binding_owner(&data, &key)?;
        self.require_verified_image_instance(&key)?;
        if entry.generation_id != generation {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        let scope = request.scope.clone();
        let connectivity = self.connectivity_view(&data, &scope.lab_id, &scope.service_id)?;
        let summary = settings_summary(&data, &key);
        if summary.revision != settings.as_ref().map(|settings| settings.revision) {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        self.checked_launch_settings(&data, &key, &binding, &artifact)?;
        let limits = previous.prepared.limits();
        let owners = [owner];
        let versions = versions(&data, &scope);
        if versions.current.as_ref() == Some(&artifact)
            || data
                .image_operations
                .catalog
                .candidate_artifact(&request, &versions)
                .map_err(image_error)?
                != artifact
        {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        let build_records = trusted_artifact_records(&data, &scope, &artifact)?;
        let builds = matching_builds(&build_records, &artifact);
        let deadline = Self::replacement_policy(&data, &key).map(|(_, timing)| timing.deadline_ms);
        data.image_operations
            .catalog
            .preview(
                request,
                ImageAuthority {
                    scope: &scope,
                    session_id: &self.changes.session_id,
                    actor_id: image_review_authority(&actor),
                    generation_id: entry.generation_id.as_deref().unwrap_or_default(),
                    owner_ids: &owners,
                    settings_revision: summary.revision,
                    versions: &versions,
                },
                &cache.views(),
                &builds,
            )
            .map(|mut preview| {
                preview.readiness_deadline_ms = deadline;
                preview.connectivity = Some(connectivity);
                preview.service_settings = summary.revision.is_some().then_some(summary);
                preview.applied_limits = (!limits.is_empty()).then_some(limits);
                preview
            })
            .map_err(image_error)
    }

    pub fn admit_image_operation(
        &self,
        mut request: ImageSwitchRequest,
        actor: Actor,
        restoring: bool,
    ) -> Result<Operation, AppError> {
        request.request_id = Uuid::parse_str(&request.request_id)
            .map_err(|_| AppError::new("INVALID_REQUEST_ID", "requestId must be a UUID"))?
            .to_string();
        let mut data = self.data.lock().unwrap();
        if let Some(operation) = data.operation_by_request(&request.request_id)? {
            if operation.original_intent.as_ref().is_some_and(|stored| {
                stored.expected_session_id == request.expected_session_id
                    && stored.image.as_ref().is_some_and(|image| {
                        image.preview_id == request.preview_id
                            && image.intent.restoring == restoring
                    })
            }) {
                return Ok(operation);
            }
            return Err(AppError::new(
                "IDEMPOTENCY_CONFLICT",
                "This request key already identifies a different operation",
            ));
        }
        self.reconcile_definition_commit(&mut data)?;
        data.flush_receipts()
            .map_err(|message| AppError::new("RECEIPT_WRITE_FAILED", message))?;
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(image_error(ImageCatalogError::SessionChanged));
        }
        let scope = data
            .image_operations
            .catalog
            .scope_for_preview(&request, image_review_authority(&actor))
            .map_err(image_error)?;
        let binding = scope_binding(&data, &scope)?;
        let key = instance(&scope);
        let (owner, entry) = self.sole_binding_owner(&data, &key)?;
        self.require_verified_image_instance(&key)?;
        let owners = [owner.clone()];
        let intent = data
            .image_operations
            .catalog
            .authorize_switch(
                &request,
                ImageAuthority {
                    scope: &scope,
                    session_id: &self.changes.session_id,
                    actor_id: image_review_authority(&actor),
                    generation_id: entry.generation_id.as_deref().unwrap_or_default(),
                    owner_ids: &owners,
                    settings_revision: scoped_container_settings(&data, &key)
                        .map(|settings| settings.revision),
                    versions: &versions(&data, &scope),
                },
            )
            .map_err(image_error)?;
        self.checked_launch_settings(&data, &key, &binding, &intent.artifact)?;
        if intent.restoring != restoring {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        let target = Some(TargetRef {
            kind: TargetKind::Command,
            id: scope.service_id.clone(),
        });
        let operation = Operation {
            id: Uuid::new_v4().to_string(),
            request_id: request.request_id,
            runtime_session_id: self.changes.session_id.clone(),
            lab_id: scope.lab_id.clone(),
            action: Action::Switch,
            target: target.clone(),
            activation_id: Some(owner.clone()),
            actor,
            state: "queued".into(),
            created_at: timestamp_millis(),
            service_ids: vec![scope.service_id],
            results: Vec::new(),
            readiness: Vec::new(),
            error: None,
            durable_state: None,
            durable_result_count: None,
            build_artifact: None,
            original_intent: Some(OriginalIntent {
                external_revision: None,
                version: 1,
                action: Action::Switch,
                target,
                activation_id: Some(owner),
                expected_session_id: request.expected_session_id,
                lab_id: scope.lab_id,
                binding: None,
                build: None,
                image: Some(DurableImageIntent {
                    preview_id: request.preview_id,
                    intent,
                }),
            }),
        };
        self.admit_operation(&mut data, operation, None)
    }

    pub(super) async fn prepare_container_start(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Option<Result<(Arc<LocalDockerImages>, PreparedImage, ImageArtifactRef), AppError>> {
        let scope = ImageCatalogScope {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
        };
        let (binding, selected) = {
            let data = self.data.lock().unwrap();
            let binding = data.definitions.local.containers.get(service_id)?.clone();
            if let Some(frozen) = self.runtime.frozen_container(&instance(&scope)) {
                if let Some(current) = versions(&data, &scope).current {
                    if let Err(error) =
                        self.checked_launch_settings(&data, &instance(&scope), &binding, &current)
                    {
                        return Some(Err(error));
                    }
                    return Some(Ok((frozen.docker, frozen.prepared, current)));
                }
                return Some(Err(AppError::new(
                    "DOCKER_IDENTITY_UNVERIFIED",
                    "The managed image selection could not be verified",
                )));
            }
            let desired = match data.lab_records.desired_selections(lab_id) {
                Ok(desired) => desired,
                #[cfg(test)]
                Err(crate::lab_isolation::lab_records::LabError::UnknownLab)
                    if data.fixture_labs.contains(lab_id) =>
                {
                    BTreeMap::new()
                }
                Err(_) => {
                    return Some(Err(AppError::new(
                        "LAB_READ_FAILED",
                        "The lab image selection could not be read",
                    )))
                }
            };
            let selected = scoped_image_override(&data, lab_id, service_id)
                .or_else(|| {
                    desired
                        .get(service_id)
                        .and_then(super::lab_application::snapshot_artifact)
                })
                .unwrap_or_else(|| binding.artifact.clone());
            if let Err(error) =
                self.checked_launch_settings(&data, &instance(&scope), &binding, &selected)
            {
                return Some(Err(error));
            }
            (binding, selected)
        };
        let launch = async {
            use crate::execution_bindings::docker_lifecycle::DockerLimits;
            let limits = self.resource_launch_limits(lab_id, service_id)?;
            let (engine, mut prepared) = self
                .prepare_image_artifact(&scope, &binding, &selected, false)
                .await?;
            if let Some(limits) = limits {
                let explain = |_| {
                    AppError::new(
                    "RESOURCE_LIMIT_UNSUPPORTED",
                    "The approved local Docker engine cannot enforce the selected resource limits",
                )
                };
                let limits = DockerLimits {
                    cpu_millicores: limits.cpu_millis,
                    memory_bytes: limits.memory_bytes,
                };
                DockerLifecycle::new(&engine)
                    .require_limit_support(limits)
                    .await
                    .map_err(explain)?;
                prepared = prepared.with_limits(limits).map_err(explain)?;
            }
            Ok((engine, prepared, selected))
        }
        .await;
        Some(launch)
    }

    pub(super) async fn prepare_image_artifact(
        &self,
        scope: &ImageCatalogScope,
        binding: &ContainerBinding,
        artifact: &ImageArtifactRef,
        pull: bool,
    ) -> Result<(Arc<LocalDockerImages>, PreparedImage), AppError> {
        let compose = compose_plan(&self.data.lock().unwrap(), scope, binding)?;
        validate_compose_candidate(compose.as_ref(), artifact)?;
        let engine = self.local_container_engine(binding).await?;
        let observed = observe_image(&engine, artifact).await?;
        let cache = SelectorCache::new(&observed);
        let records = trusted_artifact_records(&self.data.lock().unwrap(), scope, artifact)?;
        let builds = matching_builds(&records, artifact);
        let lifecycle = DockerLifecycle::new(&engine);
        let prepared = match &compose {
            Some(plan) => {
                lifecycle
                    .prepare_compose_selection(plan, artifact.selection(pull), &cache, &builds)
                    .await
            }
            None => {
                lifecycle
                    .prepare(artifact.selection(pull), &cache, &builds)
                    .await
            }
        }
        .map_err(|_| {
            AppError::new(
                "IMAGE_UNAVAILABLE",
                "The selected immutable image could not be verified locally",
            )
        })?;
        Ok((engine, prepared))
    }

    pub(super) fn record_started_image(
        &self,
        lab_id: &str,
        service_id: &str,
        artifact: ImageArtifactRef,
    ) {
        let mut data = self.data.lock().unwrap();
        let scope = ImageCatalogScope {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
        };
        data.image_operations
            .versions
            .entry(scope)
            .or_default()
            .current = Some(artifact);
    }
}

async fn observe_image(
    engine: &LocalDockerImages,
    artifact: &ImageArtifactRef,
) -> Result<Vec<DockerImage>, AppError> {
    let observed = match artifact {
        ImageArtifactRef::Published {
            repository, digest, ..
        } => {
            match engine
                .inspect_reference(&format!("{repository}@{digest}"))
                .await
            {
                Ok(image) => Some(image),
                Err(crate::execution_bindings::docker_images::DockerReadError::CommandFailed) => {
                    None
                }
                Err(_) => return Err(docker_unavailable()),
            }
        }
        ImageArtifactRef::Local { image_id, .. } => Some(
            engine
                .inspect(image_id)
                .await
                .map_err(|_| docker_unavailable())?,
        ),
    };
    Ok(observed.into_iter().collect())
}

impl HandyApplication {
    pub fn desktop_container_binding(
        &self,
        service_id: &str,
    ) -> Result<(Option<ContainerBinding>, u64), AppError> {
        let data = self.data.lock().unwrap();
        if !data.config.commands.contains_key(service_id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "The service is unavailable",
            ));
        }
        Ok((
            data.definitions.local.containers.get(service_id).cloned(),
            data.config_revision,
        ))
    }

    pub async fn save_container_binding(
        &self,
        service_id: &str,
        binding: Option<ContainerBinding>,
        expected_config_revision: u64,
    ) -> Result<(), AppError> {
        let prepared = self
            .prepare_container_binding(service_id, binding, expected_config_revision)
            .await?;
        self.commit_container_binding(prepared)
    }

    /// The engine preflight runs without an authorization lock. Callers with
    /// revocable authority must hold it when committing this frozen request.
    pub(crate) async fn prepare_container_binding(
        &self,
        service_id: &str,
        binding: Option<ContainerBinding>,
        expected_config_revision: u64,
    ) -> Result<PreparedContainerBinding, AppError> {
        if let Some(binding) = &binding {
            if !binding.validate() {
                return Err(AppError::new(
                    "INVALID_CONTAINER_BINDING",
                    "Choose valid local Docker settings and an immutable image",
                ));
            }
            self.local_container_engine(binding).await?;
            let mut sources = BTreeMap::<&str, Vec<ImageCandidateRecord>>::new();
            for source in &binding.candidates {
                sources
                    .entry(&source.source_id)
                    .or_default()
                    .push(source.clone());
            }
            let scratch = ImageCatalogApp::default();
            for (source, records) in sources {
                if source == "local-cache"
                    || records
                        .iter()
                        .any(|row| row.candidate_id == "configured-image")
                {
                    return Err(image_error(ImageCatalogError::InvalidCandidate));
                }
                scratch
                    .refresh_source(
                        ImageCatalogScope {
                            lab_id: DEFAULT_LAB_ID.into(),
                            service_id: service_id.into(),
                        },
                        source,
                        records,
                    )
                    .map_err(image_error)?;
            }
        }
        Ok(PreparedContainerBinding {
            service_id: service_id.to_owned(),
            binding,
            expected_config_revision,
        })
    }

    pub(crate) fn commit_container_binding(
        &self,
        prepared: PreparedContainerBinding,
    ) -> Result<(), AppError> {
        let PreparedContainerBinding {
            service_id,
            binding,
            expected_config_revision,
        } = prepared;
        let service_id = service_id.as_str();
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        if !data.config.commands.contains_key(service_id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "The service is unavailable",
            ));
        }
        let mut next = data.definitions.clone();
        if let Some(binding) = binding {
            next.local.containers.insert(service_id.into(), binding);
        } else {
            next.local.containers.remove(service_id);
            next.local.registry_sources.remove(service_id);
        }
        if let Some(binding) = next.local.containers.get(service_id) {
            if let Some(member) = &binding.connectivity {
                data.require_known_lab(&member.lab_id)?;
            }
            let scope = ImageCatalogScope {
                lab_id: binding
                    .connectivity
                    .as_ref()
                    .map_or_else(|| DEFAULT_LAB_ID.into(), |member| member.lab_id.clone()),
                service_id: service_id.into(),
            };
            compose_plan(&data, &scope, binding)?;
        }
        self.require_edit_safe(&data, &next)?;
        next.revision = next.revision.saturating_add(1);
        self.commit_definitions(&mut data, next, None)?;
        data.image_operations.catalog.remove_service(service_id);
        data.image_operations
            .overrides
            .retain(|scope, _| scope.service_id != service_id);
        data.image_operations
            .versions
            .retain(|scope, _| scope.service_id != service_id);
        Ok(())
    }

    pub(super) async fn execute_image_operation(
        self: &Arc<Self>,
        operation: &mut Operation,
        frozen: DurableImageIntent,
    ) {
        let intent = frozen.intent;
        let key = instance(&intent.scope);
        let lifecycle = self.instance_lifecycle_lock(&key);
        let _lifecycle = lifecycle.lock().await;
        let started = std::time::Instant::now();
        let result = self.replace_image(&intent, &key).await;
        let entry = self.runtime.entry_instance(&key);
        if entry.generation_id.is_some()
            && entry.generation_id.as_deref() != Some(intent.expected_generation.as_str())
        {
            use crate::readiness_scheduler::{LaunchEvidence, NodePhase, NodeResult};
            let evidence = entry
                .generation_id
                .as_ref()
                .map(|generation| LaunchEvidence {
                    generation_id: generation.clone(),
                    worktree_revision: None,
                    image_id: entry
                        .container
                        .as_ref()
                        .map(|container| container.image_id.clone()),
                });
            operation.readiness.push(NodeResult {
                service_id: key.command_id().into(),
                instance_id: entry.instance_id.clone(),
                phase: match entry.status {
                    ProcessStatus::Completed => NodePhase::Completed,
                    ProcessStatus::Running => NodePhase::Started,
                    _ => NodePhase::Failed,
                },
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                evidence,
                cause: None,
            });
        }
        operation.state = if result.is_ok() {
            "succeeded"
        } else {
            "failed"
        }
        .into();
        operation.error = result.err();
        operation.results.push(ServiceResult {
            command_id: intent.scope.service_id.clone(),
            instance_id: Some(entry.instance_id),
            generation_id: entry.generation_id.clone(),
            lab_id: Some(entry.lab_id.clone()),
            network_alias: entry
                .container
                .as_ref()
                .and_then(|evidence| evidence.network_alias.clone()),
            outcome: match operation.error.as_ref().map(|error| error.code.as_str()) {
                None => "replaced",
                Some("REPLACEMENT_RESTORED") => "restored",
                Some("REPLACEMENT_CLEANUP_PENDING" | "IMAGE_MOUNTS_RETAINED") => "cleanupPending",
                Some(_) => "failed",
            }
            .into(),
            status: entry.status,
            message: operation.error.as_ref().map(|error| error.message.clone()),
        });
        let mut data = self.data.lock().unwrap();
        if operation.error.is_none() {
            let record = data
                .image_operations
                .versions
                .entry(intent.scope.clone())
                .or_default();
            *record = record.switched(intent.artifact.clone());
            data.image_operations
                .overrides
                .insert(intent.scope.clone(), intent.artifact);
        }
        if let Some(activation) = data.activations.get_mut(&intent.expected_owner) {
            if let Some(generation) = entry.generation_id.filter(|_| entry.managed) {
                activation
                    .acquired_generations
                    .insert(intent.scope.service_id, generation);
            } else {
                activation
                    .acquired_generations
                    .remove(&intent.scope.service_id);
                activation
                    .observed_service_ids
                    .remove(&intent.scope.service_id);
                activation
                    .service_ids
                    .retain(|id| id != &intent.scope.service_id);
                activation.instance_ids.retain(|id| id != &key.encoded());
            }
        }
        if let Some(activation) = data.activations.get(&intent.expected_owner).cloned() {
            data.dirty_activations
                .insert(activation.id.clone(), activation);
        }
        // Publish ownership before starting the generation monitor. Otherwise its first
        // poll can see an unclaimed replacement and exit before sampling anything.
        let readiness = Self::replacement_policy(&data, &key)
            .filter(|_| operation.error.is_none() && entry.status == ProcessStatus::Running)
            .zip(
                operation
                    .readiness
                    .first()
                    .and_then(|node| node.evidence.as_ref())
                    .map(|evidence| evidence.generation_id.clone()),
            );
        if readiness.is_some() {
            operation.state = "running".into();
        }
        self.checkpoint(&mut data, operation);
        drop(data);
        if let Some((policy, generation)) = readiness {
            self.wait_for_image_readiness(key, generation, operation.clone(), started, policy);
        } else {
            self.monitor_replacement(&key);
        }
    }

    async fn replace_image(
        &self,
        intent: &ImageSwitchIntent,
        key: &InstanceKey,
    ) -> Result<(), AppError> {
        let _network_guard = self.network_gate.lock().await;
        let (binding, previous, local_settings, current_id) = {
            let data = self.data.lock().unwrap();
            let (owner, entry) = self.sole_binding_owner(&data, key)?;
            let current = versions(&data, &intent.scope).current;
            if owner != intent.expected_owner
                || entry.generation_id.as_deref() != Some(intent.expected_generation.as_str())
                || current != intent.expected_current
            {
                return Err(image_error(ImageCatalogError::StalePreview));
            }
            let previous = self.runtime.frozen_container(key).ok_or_else(|| {
                AppError::new(
                    "INSTANCE_NOT_RUNNING",
                    "No verified container generation is available",
                )
            })?;
            let binding = scope_binding(&data, &intent.scope)?;
            let settings = self.checked_launch_settings(&data, key, &binding, &intent.artifact)?;
            if settings.as_ref().map(|settings| settings.revision) != intent.settings_revision
                || previous.input_revision
                    != settings.as_ref().map(|settings| settings.input_revision)
            {
                return Err(image_error(ImageCatalogError::StalePreview));
            }
            if let Some(previous_artifact) = current.as_ref() {
                self.checked_launch_settings(&data, key, &binding, previous_artifact)?;
            }
            let current_id = entry.container.and_then(|container| container.runtime_id);
            (binding, previous, settings, current_id)
        };
        let prior = previous
            .docker
            .inspect(previous.prepared.image_id())
            .await
            .map_err(|_| {
                AppError::new(
                    "ROLLBACK_IMAGE_UNAVAILABLE",
                    "The previous immutable local image is unavailable",
                )
            })?;
        if prior.platform != previous.prepared.platform() {
            return Err(AppError::new(
                "ROLLBACK_IMAGE_UNAVAILABLE",
                "The previous local image platform changed",
            ));
        }
        let (engine, prepared) = self
            .prepare_image_artifact(
                &intent.scope,
                &binding,
                &intent.artifact,
                intent.pull_requested,
            )
            .await?;
        let limits = previous.prepared.limits();
        let mut prepared = prepared
            .with_limits(limits)
            .map_err(|_| image_limit_error())?;
        prepared
            .preserve_network_from(&previous.prepared)
            .map_err(|_| {
                AppError::new(
                    "LAB_NETWORK_CHANGED",
                    "The replacement cannot preserve verified connectivity",
                )
            })?;
        if let Some(identity) = previous.prepared.network_identity() {
            self.verify_scoped_bridge(&engine, identity).await?;
            if !binding
                .connectivity_for(key.lab_id())
                .is_some_and(|member| {
                    Some(member.alias.as_str()) == previous.prepared.network_alias()
                        && member.peers.as_slice() == previous.prepared.network_peers()
                })
            {
                return Err(AppError::new(
                    "LAB_NETWORK_CHANGED",
                    "The approved lab membership changed",
                ));
            }
        }
        let lifecycle = DockerLifecycle::new(&engine);
        lifecycle
            .require_limit_support(limits)
            .await
            .map_err(|_| image_limit_error())?;
        let resolved_inputs = if let Some(settings) = &local_settings {
            prepared = prepared
                .with_local_settings(previous.prepared.local_settings().clone())
                .map_err(local_settings_error)?
                .with_host_relay(previous.prepared.is_host_relay());
            lifecycle
                .verify_local_settings(&prepared, current_id.as_deref())
                .await
                .map_err(local_settings_error)?;
            settings
                .resolve_inputs(&self.profile_directory, &self.runtime.environment)
                .map(Some)?
        } else {
            None
        };
        lifecycle
            .verify_image_mount_requirements(&prepared, resolved_inputs.as_deref())
            .await
            .map_err(local_settings_error)?;
        DockerLifecycle::new(&previous.docker)
            .verify_image_mount_requirements(&previous.prepared, previous.resolved_inputs.as_deref())
            .await
            .map_err(|error| match error {
                crate::execution_bindings::docker_lifecycle::LifecycleError::LocalSettings(
                    DockerSettingsError::UnexpectedMounts,
                ) => AppError::new(
                    "IMAGE_MOUNTS_RETAINED",
                    "The current image cannot be restored with its approved mounts. The running container and its data were retained for review",
                ),
                _ => local_settings_error(error),
            })?;
        self.runtime
            .verify_current_container_mounts(key, &intent.expected_generation)
            .await
            .map_err(local_settings_error)?;
        if !self
            .runtime
            .release_managed_instance(key)
            .await
            .map_err(|error| {
                local_replacement_failure(&error)
                    .unwrap_or_else(|| AppError::new("STOP_FAILED", error))
            })?
        {
            return Err(AppError::new(
                "STOP_FAILED",
                "The original container was not released",
            ));
        }
        let identity = prepared.network_identity().cloned();
        let environment = resolved_inputs.as_ref().map_or_else(
            || self.runtime.environment.clone(),
            |resolved| Arc::new(resolved.redactor(&self.runtime.environment)),
        );
        let launch = crate::runtime::ContainerLaunchSettings {
            docker: engine.clone(),
            prepared,
            environment,
            one_shot: previous.one_shot,
            gateway_lease: previous.gateway_lease.clone(),
            resolved_inputs,
            input_revision: previous.input_revision,
        };
        let launch_result = self
            .runtime
            .launch_container_with_settings(key, launch)
            .await;
        if launch_result.is_ok() {
            if let Some(identity) = &identity {
                self.verify_scoped_bridge(&engine, identity)
                    .await
                    .map_err(|_| {
                        AppError::new(
                        "REPLACEMENT_CLEANUP_PENDING",
                        "The replacement launched but exact lab membership could not be confirmed",
                    )
                    })?;
            }
            return Ok(());
        }
        if self.runtime.entry_instance(key).managed {
            if let Some(error) = launch_result
                .as_ref()
                .err()
                .and_then(|message| local_replacement_failure(message))
                .filter(|error| error.code == "IMAGE_MOUNTS_RETAINED")
            {
                return Err(error);
            }
            return Err(AppError::new(
                "REPLACEMENT_CLEANUP_PENDING",
                "Replacement failed and retains its cleanup obligation",
            ));
        }
        let launch_error = launch_result
            .err()
            .as_deref()
            .and_then(local_replacement_failure);
        if local_settings.as_ref().is_some_and(|settings| {
            intent
                .expected_current
                .as_ref()
                .is_none_or(|artifact| settings.check_artifact(&binding, artifact).is_err())
        }) {
            return Err(AppError::new("LOCAL_INPUT_CHANGED", "Replacement failed and the previous approved inputs changed; review before restoring"));
        }
        let previous_engine = previous.docker.clone();
        if self
            .runtime
            .launch_container_with_settings(key, previous)
            .await
            .is_ok()
        {
            if let Some(identity) = &identity {
                self.verify_scoped_bridge(&previous_engine, identity).await.map_err(|_| {
                    AppError::new("REPLACEMENT_CLEANUP_PENDING", "The previous image launched but exact lab membership could not be confirmed")
                })?;
            }
            return Err(AppError::new(
                "REPLACEMENT_RESTORED",
                launch_error.as_ref().map_or_else(
                    || "Replacement failed; the previous image was restored".to_owned(),
                    |failure| format!("{}; the previous image was restored", failure.message),
                ),
            ));
        }
        if self.runtime.entry_instance(key).managed {
            return Err(AppError::new(
                "REPLACEMENT_CLEANUP_PENDING",
                "The previous image could not be restored and retains its cleanup obligation",
            ));
        }
        Err(launch_error.map_or_else(
            || {
                AppError::new(
                    "REPLACEMENT_FAILED",
                    "The replacement failed and the previous image could not be restored",
                )
            },
            |failure| {
                AppError::new(
                    &failure.code,
                    format!(
                        "{}; the previous image could not be restored",
                        failure.message
                    ),
                )
            },
        ))
    }
}

fn image_limit_error() -> AppError {
    AppError::new(
        "RESOURCE_LIMIT_UNSUPPORTED",
        "The replacement Docker backend cannot enforce the running generation's hard limits",
    )
}

fn trusted_build_candidate(
    image_id: &str,
    revision: &str,
    recipe_digest: &str,
    platform: &str,
    recorded_at: u64,
) -> ImageCandidateRecord {
    use crate::execution_bindings::image_catalog_app::ExactBuildInputs;
    let artifact = ImageArtifactRef::Local {
        image_id: image_id.into(),
        platform: platform.into(),
        exact_build: Some(ExactBuildInputs {
            revision: revision.into(),
            recipe_digest: recipe_digest.into(),
        }),
    };
    ImageCandidateRecord {
        candidate_id: format!(
            "build-{:x}",
            Sha256::digest(format!("{image_id}:{revision}:{recipe_digest}").as_bytes())
        ),
        source_id: "local-build".into(),
        pull_request: None,
        commit: Some(revision.into()),
        tag: None,
        recorded_at,
        evidence: ImageEvidence::ExactLocalBuild,
        artifact: Some(artifact),
    }
}

fn trusted_artifact_records(
    data: &Data,
    scope: &ImageCatalogScope,
    requested: &ImageArtifactRef,
) -> Result<Vec<ImageArtifactRef>, AppError> {
    let ImageArtifactRef::Local {
        image_id,
        platform,
        exact_build: Some(exact),
    } = requested
    else {
        return Ok(Vec::new());
    };
    if data
        .image_operations
        .trusted_builds
        .get(scope)
        .is_some_and(|rows| rows.contains(requested))
    {
        return Ok(vec![requested.clone()]);
    }
    let mut receipts = data
        .receipts
        .local_build_receipts(
            &scope.lab_id,
            &scope.service_id,
            Some((image_id, &exact.revision, &exact.recipe_digest, platform)),
        )
        .map_err(receipt_read_error)?;
    let Some(operation) = receipts.pop() else {
        return Ok(Vec::new());
    };
    let Some(artifact) = operation.build_artifact else {
        return Ok(Vec::new());
    };
    let recovered = trusted_build_candidate(
        &artifact.image_id,
        &artifact.revision,
        &artifact.recipe_digest,
        &artifact.platform,
        operation.created_at,
    )
    .artifact;
    Ok(recovered
        .filter(|recovered| recovered == requested)
        .into_iter()
        .collect())
}

fn matching_builds<'a>(
    records: &'a [ImageArtifactRef],
    artifact: &ImageArtifactRef,
) -> Vec<ExactLocalBuild<'a>> {
    records
        .iter()
        .filter(|record| *record == artifact)
        .filter_map(|record| match record {
            ImageArtifactRef::Local {
                image_id,
                platform,
                exact_build: Some(input),
            } => Some(ExactLocalBuild {
                image_id,
                inputs: BuildInputs {
                    revision: &input.revision,
                    recipe_digest: &input.recipe_digest,
                    platform,
                },
            }),
            _ => None,
        })
        .collect()
}

fn registry_error(error: RegistryError) -> AppError {
    use RegistryError::*;
    let (code, message) = match error {
        InvalidSource => ("INVALID_REGISTRY_SOURCE", "Choose a valid HTTPS registry repository and local HTTPS executable"),
        InvalidFilter => ("INVALID_FILTER", "Use an exact commit, pull request, or registry tag"),
        Transport | Timeout | BadStatus => ("REGISTRY_UNAVAILABLE", "The approved registry did not return a usable response"),
        Unauthorized => ("REGISTRY_ACCESS_DENIED", "The registry requires unsupported authentication or returned an unapproved token origin"),
        InvalidResponse | DigestMismatch => ("IMAGE_PROVENANCE_INVALID", "The requested registry manifest could not be verified"),
        PlatformUnavailable | AmbiguousPlatform => ("IMAGE_PLATFORM_UNAVAILABLE", "The registry did not provide exactly one matching platform"),
        AmbiguousRevision => ("IMAGE_REVISION_AMBIGUOUS", "The exact revision has conflicting evidence or more than one immutable image"),
        IncompleteRevisionScan => ("IMAGE_DISCOVERY_LIMIT", "Narrow exact revision discovery to an explicit tag and retry"),
    };
    AppError::new(code, message)
}

impl HandyApplication {
    /// Returns the machine-local registry definition for settings editors.
    pub fn list_image_registry_sources(
        &self,
        scope: ImageCatalogScope,
    ) -> Result<Vec<RegistrySource>, AppError> {
        let data = self.data.lock().unwrap();
        scope_binding(&data, &scope)?;
        Ok(data
            .definitions
            .local
            .registry_sources
            .get(&scope.service_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn save_image_registry_source(&self, request: RegistrySourceSave) -> Result<(), AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let binding = scope_binding(&data, &request.scope)?;
        request.source.validate().map_err(registry_error)?;
        if ["configured", "local-cache", "local-build"].contains(&request.source.id.as_str())
            || binding
                .candidates
                .iter()
                .any(|candidate| candidate.source_id == request.source.id)
        {
            return Err(registry_error(RegistryError::InvalidSource));
        }
        let mut next = data.definitions.clone();
        let sources = next
            .local
            .registry_sources
            .entry(request.scope.service_id.clone())
            .or_default();
        if let Some(existing) = sources
            .iter_mut()
            .find(|source| source.id == request.source.id)
        {
            *existing = request.source;
        } else {
            if sources.len() >= 8 {
                return Err(registry_error(RegistryError::InvalidSource));
            }
            sources.push(request.source);
        }
        self.require_edit_safe(&data, &next)?;
        next.revision = next.revision.saturating_add(1);
        self.commit_definitions(&mut data, next, None)?;
        data.image_operations
            .catalog
            .remove_service(&request.scope.service_id);
        Ok(())
    }

    pub async fn discover_images(
        &self,
        request: ImageDiscoverRequest,
    ) -> Result<ImageDiscoveryPage, AppError> {
        let source = {
            let data = self.data.lock().unwrap();
            scope_binding(&data, &request.scope)?;
            data.definitions
                .local
                .registry_sources
                .get(&request.scope.service_id)
                .and_then(|sources| sources.iter().find(|source| source.id == request.source_id))
                .cloned()
                .ok_or_else(|| {
                    AppError::new(
                        "TARGET_NOT_FOUND",
                        "The approved registry source is unavailable",
                    )
                })?
        };
        let discovered = registry_discovery::discover(&source, &request)
            .await
            .map_err(registry_error)?;
        let data = self.data.lock().unwrap();
        scope_binding(&data, &request.scope)?;
        if !data
            .definitions
            .local
            .registry_sources
            .get(&request.scope.service_id)
            .is_some_and(|sources| sources.contains(&source))
        {
            return Err(image_error(ImageCatalogError::StalePreview));
        }
        data.image_operations
            .catalog
            .merge_source(request.scope.clone(), &source.id, &discovered.records)
            .map_err(image_error)?;
        let revisions = versions(&data, &request.scope);
        Ok(ImageDiscoveryPage {
            page: ImageCandidatePage {
                candidates: discovered
                    .records
                    .iter()
                    .map(ImageCandidateRecord::project)
                    .collect(),
                next_cursor: None,
                current: revisions.current.as_ref().map(ImageArtifactRef::project),
                previous: revisions.previous.as_ref().map(ImageArtifactRef::project),
            },
            next_tag: discovered.next_tag,
        })
    }

    /// Call only from the verified local builder after inspecting the produced
    /// immutable image. An external candidate record cannot grant this proof.
    pub(crate) fn record_trusted_image_build(
        &self,
        scope: ImageCatalogScope,
        image_id: String,
        revision: String,
        recipe_digest: String,
        platform: String,
        recorded_at: u64,
    ) -> Result<crate::execution_bindings::image_catalog_app::ImageCandidate, AppError> {
        let candidate =
            trusted_build_candidate(&image_id, &revision, &recipe_digest, &platform, recorded_at);
        let artifact = candidate
            .artifact
            .as_ref()
            .expect("an exact build candidate has an artifact")
            .clone();
        let mut data = self.data.lock().unwrap();
        scope_binding(&data, &scope)?;
        data.image_operations
            .catalog
            .merge_source(
                scope.clone(),
                "local-build",
                std::slice::from_ref(&candidate),
            )
            .map_err(image_error)?;
        let builds = data
            .image_operations
            .trusted_builds
            .entry(scope)
            .or_default();
        if !builds.contains(&artifact) {
            if builds.len() >= 200 {
                builds.remove(0);
            }
            builds.push(artifact);
        }
        Ok(candidate.project())
    }
}

use crate::execution_bindings::build_requests::{
    ImageBuildApplyRequest, ImageBuildApprovalRequest, ImageBuildPreviewRequest,
};
use crate::execution_bindings::local_build::{
    self, ApprovedBuild, ApprovedBuildSource, BuildPreview, BuildReview, LocalBuildError,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DurableBuildIntent {
    request: ImageBuildApplyRequest,
    scope: ImageCatalogScope,
}

struct PendingBuild {
    preview: BuildPreview,
    inputs: BuildOperationInputs,
}

struct ApprovedBuildOperation {
    approval: ApprovedBuild,
    inputs: BuildOperationInputs,
}

struct BuildOperationInputs {
    scope: ImageCatalogScope,
    binding_id: String,
    recipe_digest: String,
    config_revision: u64,
    expires: Instant,
}

fn build_error(error: LocalBuildError) -> AppError {
    use crate::execution_bindings::{docker_images::DockerReadError, worktree::WorktreeError};
    use LocalBuildError::*;
    let (code, message) = match error {
        InvalidRecipe => (
            "BUILD_RECIPE_UNSUPPORTED",
            "Use a full lowercase commit ID, relative context and Dockerfile paths, a Linux platform, 1–16 CPUs, and 16 MiB–4 GiB of memory. Supply only bounded public arguments.",
        ),
        UnsupportedDockerfile => (
            "BUILD_RECIPE_UNSUPPORTED",
            "Use FROM scratch for every stage. COPY may use archived files or an earlier build stage. Remove external images, parser directives and flags other than COPY --from.",
        ),
        UnsupportedCredentials => (
            "BUILD_RECIPE_UNSUPPORTED",
            "This offline build accepts public arguments only. Remove credentialRefs and keep credentials out of build arguments.",
        ),
        UnapprovedSource => (
            "BUILD_SOURCE_UNVERIFIED",
            "Choose an approved worktree and Git executable for this service.",
        ),
        Worktree(WorktreeError::DirtyWorktree) => (
            "BUILD_SOURCE_UNVERIFIED",
            "Choose a clean worktree. Commit or remove local changes in the approved source before previewing.",
        ),
        Worktree(WorktreeError::GitTimeout) | ArchiveTimedOut => (
            "BUILD_SOURCE_UNVERIFIED",
            "Reading the approved Git worktree or its commit archive timed out. Retry when the repository is responsive.",
        ),
        Worktree(WorktreeError::UnsupportedGitFilter | WorktreeError::UnsupportedSubmodule) => (
            "BUILD_SOURCE_UNVERIFIED",
            "Choose an approved source without Git filters or submodules.",
        ),
        Worktree(_) => (
            "BUILD_SOURCE_UNVERIFIED",
            "Verify that the approved Git executable can read the worktree and that its HEAD is the exact requested commit.",
        ),
        ArchiveUnavailable => (
            "BUILD_SOURCE_UNVERIFIED",
            "Git could not archive the selected commit context. Verify that the context exists at the exact commit and that the configured Git supports git archive --mtime.",
        ),
        SourceChanged => (
            "BUILD_SOURCE_UNVERIFIED",
            "The local source or archived bytes changed after review. Create and approve a fresh preview.",
        ),
        ApprovalExpired | ApprovalChanged => (
            "BUILD_APPROVAL_REQUIRED",
            "Approve a fresh preview in the desktop settings.",
        ),
        ArchiveTooLarge => (
            "BUILD_ARCHIVE_INVALID",
            "The commit archive exceeds 64 MiB. Choose a smaller context.",
        ),
        InvalidArchive => (
            "BUILD_ARCHIVE_INVALID",
            "Choose an archive with regular files and directories and a UTF-8 Dockerfile up to 64 KiB at the specified context-relative path.",
        ),
        PrivateStorageUnavailable => (
            "BUILD_FAILED",
            "Handy could not create private build storage. Check free space and write access in the local profile before approving a new build.",
        ),
        BuildOutcomeUnconfirmed(DockerReadError::Timeout) => (
            "BUILD_FAILED",
            "Docker did not confirm the build within five minutes. Check the original operation and local engine before submitting another build.",
        ),
        BuildOutcomeUnconfirmed(DockerReadError::OutputLimit) => (
            "BUILD_FAILED",
            "Docker exceeded the output limit before Handy could confirm the build. Check the original operation and local engine before submitting another build.",
        ),
        BuildOutcomeUnconfirmed(_) => (
            "BUILD_FAILED",
            "Docker did not confirm a successful offline build. Verify that the approved local engine supports the isolated classic builder and inspect local engine diagnostics.",
        ),
        ImageUnverified => (
            "BUILD_FAILED",
            "Docker did not return a verifiable immutable image ID for the requested platform. Check the local engine before approving a new build.",
        ),
    };
    AppError::new(code, message)
}

impl HandyApplication {
    fn approved_build_source(
        &self,
        data: &Data,
        scope: &ImageCatalogScope,
        binding_id: &str,
    ) -> Result<(ContainerBinding, ApprovedBuildSource), AppError> {
        let container = scope_binding(data, scope)?;
        let service = &data.definitions.definitions.services[&scope.service_id];
        let source = data
            .definitions
            .local
            .bindings
            .worktrees
            .get(binding_id)
            .filter(|binding| binding.slot == service.root_slot)
            .ok_or_else(|| build_error(LocalBuildError::UnapprovedSource))?;
        let approved = data
            .definitions
            .local
            .approved_roots
            .get(&service.root_slot)
            .ok_or_else(|| build_error(LocalBuildError::UnapprovedSource))?;
        let root = source
            .root
            .canonicalize()
            .map_err(|_| build_error(LocalBuildError::UnapprovedSource))?;
        if !root.starts_with(approved) {
            return Err(build_error(LocalBuildError::UnapprovedSource));
        }
        let local =
            ApprovedBuildSource::new(root, source.git.clone(), self.profile_directory.clone())
                .map_err(build_error)?;
        Ok((container, local))
    }

    pub async fn preview_image_build(
        &self,
        request: ImageBuildPreviewRequest,
    ) -> Result<BuildReview, AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(image_error(ImageCatalogError::SessionChanged));
        }
        let (binding, source, config_revision) = {
            let data = self.data.lock().unwrap();
            let (binding, source) =
                self.approved_build_source(&data, &request.scope, &request.binding_id)?;
            (binding, source, data.config_revision)
        };
        let engine = self.local_container_engine(&binding).await?;
        let preview = local_build::preview(&source, &engine, request.recipe, config_revision)
            .await
            .map_err(build_error)?;
        let result = preview.review().clone();
        let mut data = self.data.lock().unwrap();
        self.check_definition_revision(&data, config_revision)?;
        let now = Instant::now();
        data.image_operations
            .build_previews
            .retain(|_, build| build.inputs.expires > now);
        data.image_operations
            .approved_builds
            .retain(|_, build| build.inputs.expires > now);
        if data.image_operations.build_previews.len() + data.image_operations.approved_builds.len()
            >= 32
        {
            return Err(image_error(ImageCatalogError::TooManyPreviews));
        }
        data.image_operations.build_previews.insert(
            result.preview_id.clone(),
            PendingBuild {
                preview,
                inputs: BuildOperationInputs {
                    scope: request.scope,
                    binding_id: request.binding_id,
                    recipe_digest: result.recipe_digest.clone(),
                    config_revision,
                    expires: now + std::time::Duration::from_secs(600),
                },
            },
        );
        Ok(result)
    }

    /// Approves one exact reviewed recipe before a separate build admission.
    pub fn approve_image_build(&self, request: ImageBuildApprovalRequest) -> Result<(), AppError> {
        if request.expected_session_id != self.changes.session_id {
            return Err(image_error(ImageCatalogError::SessionChanged));
        }
        let mut data = self.data.lock().unwrap();
        let row = data
            .image_operations
            .build_previews
            .remove(&request.preview_id)
            .ok_or_else(|| build_error(LocalBuildError::ApprovalExpired))?;
        let approval = row
            .preview
            .approve(
                &request.preview_id,
                &request.recipe_digest,
                data.config_revision,
            )
            .map_err(build_error)?;
        data.image_operations.approved_builds.insert(
            request.preview_id,
            ApprovedBuildOperation {
                approval,
                inputs: row.inputs,
            },
        );
        Ok(())
    }

    pub fn admit_image_build(
        &self,
        mut request: ImageBuildApplyRequest,
        actor: Actor,
    ) -> Result<Operation, AppError> {
        request.request_id = Uuid::parse_str(&request.request_id)
            .map_err(|_| AppError::new("INVALID_REQUEST_ID", "requestId must be a UUID"))?
            .to_string();
        let mut data = self.data.lock().unwrap();
        if let Some(operation) = data.operation_by_request(&request.request_id)? {
            if operation
                .original_intent
                .as_ref()
                .and_then(|intent| intent.build.as_ref())
                .is_some_and(|intent| intent.request == request)
            {
                return Ok(operation);
            }
            return Err(AppError::new(
                "IDEMPOTENCY_CONFLICT",
                "This request key already identifies a different operation",
            ));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(image_error(ImageCatalogError::SessionChanged));
        }
        self.reconcile_definition_commit(&mut data)?;
        data.flush_receipts()
            .map_err(|message| AppError::new("RECEIPT_WRITE_FAILED", message))?;
        if data.closing
            || !data.image_operations.queued_builds.is_empty()
            || data.operations.values().any(|operation| {
                operation.action == Action::Build && Data::active_operation(operation)
            })
        {
            return Err(AppError::new(
                "RUNTIME_BUSY",
                "Another local image build is active",
            ));
        }
        let pending = data
            .image_operations
            .approved_builds
            .get(&request.preview_id)
            .filter(|build| {
                build.inputs.expires > Instant::now()
                    && build.inputs.config_revision == data.config_revision
                    && build.inputs.recipe_digest == request.recipe_digest
            })
            .ok_or_else(|| build_error(LocalBuildError::ApprovalExpired))?;
        let scope = pending.inputs.scope.clone();
        let target = Some(TargetRef {
            kind: TargetKind::Command,
            id: scope.service_id.clone(),
        });
        let operation = Operation {
            id: Uuid::new_v4().to_string(),
            request_id: request.request_id.clone(),
            runtime_session_id: self.changes.session_id.clone(),
            lab_id: scope.lab_id.clone(),
            action: Action::Build,
            target: target.clone(),
            activation_id: None,
            actor,
            state: "queued".into(),
            created_at: timestamp_millis(),
            service_ids: vec![scope.service_id.clone()],
            results: Vec::new(),
            readiness: Vec::new(),
            error: None,
            durable_state: None,
            durable_result_count: None,
            build_artifact: None,
            original_intent: Some(OriginalIntent {
                external_revision: None,
                version: 1,
                action: Action::Build,
                target,
                activation_id: None,
                expected_session_id: request.expected_session_id.clone(),
                lab_id: scope.lab_id.clone(),
                binding: None,
                image: None,
                build: Some(DurableBuildIntent {
                    request: request.clone(),
                    scope,
                }),
            }),
        };
        let receipt = self.admit_operation(&mut data, operation, None)?;
        let approved = data
            .image_operations
            .approved_builds
            .remove(&request.preview_id)
            .unwrap();
        data.image_operations
            .queued_builds
            .insert(request.request_id, approved);
        Ok(receipt)
    }

    pub(super) async fn execute_build_operation(&self, operation: &mut Operation) {
        let authorized = self
            .data
            .lock()
            .unwrap()
            .image_operations
            .queued_builds
            .remove(&operation.request_id)
            .ok_or_else(|| build_error(LocalBuildError::ApprovalExpired));
        let result = async {
            let authorized = authorized?;
            let (binding, source, revision) = {
                let data = self.data.lock().unwrap();
                let (binding, source) = self.approved_build_source(
                    &data,
                    &authorized.inputs.scope,
                    &authorized.inputs.binding_id,
                )?;
                (binding, source, data.config_revision)
            };
            let engine = self.local_container_engine(&binding).await?;
            let artifact = local_build::execute(&source, &engine, authorized.approval, revision)
                .await
                .map_err(build_error)?;
            self.record_trusted_image_build(
                authorized.inputs.scope,
                artifact.image_id.clone(),
                artifact.revision.clone(),
                artifact.recipe_digest.clone(),
                artifact.platform.clone(),
                operation.created_at,
            )?;
            Ok::<_, AppError>(artifact)
        }
        .await;
        match result {
            Ok(artifact) => {
                operation.state = "succeeded".into();
                operation.build_artifact = Some(artifact);
            }
            Err(error) => {
                operation.state = "failed".into();
                operation.error = Some(error);
            }
        }
        self.checkpoint(&mut self.data.lock().unwrap(), operation);
    }
}

fn local_settings_error(
    error: crate::execution_bindings::docker_lifecycle::LifecycleError,
) -> AppError {
    use crate::execution_bindings::docker_lifecycle::LifecycleError::LocalSettings;
    match error {
        LocalSettings(
            DockerSettingsError::GatewayUnsupported | DockerSettingsError::GatewayUnreachable,
        ) => AppError::new(
            "LOCAL_GATEWAY_UNSUPPORTED",
            "The approved engine could not verify a reachable IPv4 loopback gateway",
        ),
        LocalSettings(DockerSettingsError::PortUnavailable) => AppError::new(
            "LOCAL_GATEWAY_PORT_UNAVAILABLE",
            "The fixed loopback port could not be verified",
        ),
        LocalSettings(DockerSettingsError::VolumeOccupied) => AppError::new(
            "LOCAL_VOLUME_OCCUPIED",
            "The approved data volume has another writer",
        ),
        LocalSettings(
            DockerSettingsError::VolumeUnverified | DockerSettingsError::Unconfirmed { .. },
        ) => AppError::new(
            "LOCAL_VOLUME_UNVERIFIED",
            "The selected persistent volume could not be verified",
        ),
        LocalSettings(DockerSettingsError::UnexpectedMounts) => AppError::new(
            "IMAGE_MOUNTS_UNAPPROVED",
            "Review the exact image volume targets and approve matching local mounts before trying again",
        ),
        LocalSettings(DockerSettingsError::UnapprovedMountsRetained) => AppError::new(
            "IMAGE_MOUNTS_RETAINED",
            "The exact container and its unapproved mounts were retained for review",
        ),
        LocalSettings(DockerSettingsError::FileChanged) => {
            super::container_settings_application::local_input_changed()
        }
        _ => AppError::new(
            "LOCAL_INPUT_UNAVAILABLE",
            "The approved local inputs could not be verified on the selected engine",
        ),
    }
}

fn local_replacement_failure(error: &str) -> Option<AppError> {
    let (code, _) = error.split_once(':')?;
    let message = match code {
        "LOCAL_GATEWAY_PORT_UNAVAILABLE" => "The fixed loopback port became unavailable",
        "LOCAL_GATEWAY_UNSUPPORTED" => "The engine could not verify the loopback gateway",
        "LOCAL_VOLUME_OCCUPIED" => "Another container holds the approved data volume",
        "LOCAL_VOLUME_UNVERIFIED" => "The approved data volume could not be verified",
        "LOCAL_INPUT_UNAVAILABLE" => "The approved local inputs could not be verified",
        "IMAGE_MOUNTS_UNAPPROVED" => {
            "The exact image volume targets require matching approved local mounts"
        }
        "IMAGE_MOUNTS_RETAINED" => {
            "The exact container and its unapproved mounts were retained for review"
        }
        _ => return None,
    };
    Some(AppError::new(code, message))
}
