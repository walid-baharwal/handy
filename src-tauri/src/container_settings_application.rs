use super::*;
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::PreparedImage;
use crate::execution_bindings::docker_settings::{
    create_volume, validate_targets, verify_volume, DockerLocalSettings, DockerSettingsError,
    LoopbackGateway, VolumeClaim, VolumeIdentity, VolumeIntent, VolumeMount,
};
use crate::execution_bindings::image_catalog_app::{
    ImageArtifact, ImageArtifactRef, ImageCatalogScope,
};
use crate::lab_isolation::lab_records::LabError;
use crate::lab_isolation::lab_resources::{
    begin_creation, cancel_unstarted_creation, finish_creation, retain_unconfirmed_creation,
    ExactResource, ResourceKind, ResourceLifetime, ResourceState,
};
use crate::lab_isolation::port_leases::{PortLease, PortRequest, Transport};
use crate::local_service_inputs::{
    FrozenLocalInputs, LocalConfigFile, LocalEnvironment, LocalSecretBinding, LocalServiceInputs,
    LocalTestEndpoint, ResolvedLocalInputs,
};
use std::net::{IpAddr, Ipv4Addr};

const MAX_APPROVED_ARTIFACTS: usize = 32;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewaySettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ContainerDataSettings>,
    #[serde(flatten)]
    pub inputs: LocalServiceInputs,
}

impl<'de> Deserialize<'de> for ContainerSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase", deny_unknown_fields)]
        struct Wire {
            gateway: Option<GatewaySettings>,
            data: Option<ContainerDataSettings>,
            files: Vec<LocalConfigFile>,
            environment: Vec<LocalEnvironment>,
            secrets: Vec<LocalSecretBinding>,
            local_endpoint: Option<LocalTestEndpoint>,
        }

        let Wire {
            gateway,
            data,
            files,
            environment,
            secrets,
            local_endpoint,
        } = Wire::deserialize(deserializer)?;
        Ok(Self {
            gateway,
            data,
            inputs: LocalServiceInputs {
                files,
                environment,
                secrets,
                local_endpoint,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewaySettings {
    pub container_port: u16,
    pub host_port: u16,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerDataSettings {
    pub target: String,
    pub format: String,
    #[serde(default)]
    pub fresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerSettingsRequest {
    pub lab_id: String,
    pub service_id: String,
    pub expected_config_revision: u64,
    pub settings: Option<ContainerSettings>,
    pub approved_candidate_id: Option<String>,
    #[serde(default)]
    pub approve_restore: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSettingsView {
    pub lab_id: String,
    pub service_id: String,
    pub config_revision: u64,
    pub settings: Option<ContainerSettings>,
    pub revision: Option<u64>,
    pub approved_images: Vec<ImageArtifact>,
    pub data_choices: Vec<ContainerDataChoice>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSettingsSummary {
    pub lab_id: String,
    pub service_id: String,
    pub revision: Option<u64>,
    pub gateway_container_port: Option<u16>,
    pub loopback_port: Option<u16>,
    pub data: bool,
    pub config_files: usize,
    pub secret_inputs: usize,
    pub environment: usize,
    pub local_endpoint: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSettingsPreview {
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub lab_id: String,
    pub service_id: String,
    pub changes: Vec<String>,
    pub restart_required: bool,
    pub affected_activation_ids: Vec<String>,
    pub approved_image: Option<ImageArtifact>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ApprovedContainerSettings {
    pub(crate) settings: ContainerSettings,
    pub(super) revision: u64,
    #[serde(default)]
    pub(super) input_revision: Uuid,
    binding: SettingsBinding,
    inputs: FrozenLocalInputs,
    volume_token: Option<Uuid>,
    #[serde(default)]
    data_history: BTreeMap<Uuid, String>,
    approved_images: Vec<ImageArtifactRef>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDataChoice {
    pub id: Uuid,
    pub format: String,
    pub current: bool,
}

/// Capture only the actual launch binding; candidate discovery is independent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SettingsBinding {
    docker_executable: PathBuf,
    docker_config: PathBuf,
    docker_context: String,
    compose: Option<ComposeSourceBinding>,
    connectivity: Option<ContainerConnectivity>,
}

impl From<&ContainerBinding> for SettingsBinding {
    fn from(binding: &ContainerBinding) -> Self {
        Self {
            docker_executable: binding.docker_executable.clone(),
            docker_config: binding.docker_config.clone(),
            docker_context: binding.docker_context.clone(),
            compose: binding.compose.clone(),
            connectivity: binding.connectivity.clone(),
        }
    }
}

impl ApprovedContainerSettings {
    fn same_inputs(&self, other: &Self) -> bool {
        self.settings == other.settings
            && self.binding == other.binding
            && self.inputs == other.inputs
            && self.volume_token == other.volume_token
    }

    pub(super) fn check_artifact(
        &self,
        binding: &ContainerBinding,
        artifact: &ImageArtifactRef,
    ) -> Result<(), AppError> {
        if self.binding != SettingsBinding::from(binding)
            || !self.approved_images.contains(artifact)
        {
            return Err(AppError::new(
                "LOCAL_INPUT_APPROVAL_REQUIRED",
                "Review this exact image and the current local settings on this desktop before starting it",
            ));
        }
        self.inputs
            .revalidate_files()
            .map_err(|_| local_input_changed())
    }

    pub(super) fn resolve_inputs(
        &self,
        profile: &std::path::Path,
        environment: &Environment,
    ) -> Result<Arc<ResolvedLocalInputs>, AppError> {
        self.inputs.resolve(profile, environment).map(Arc::new).map_err(|_| {
            AppError::new("LOCAL_INPUT_UNAVAILABLE", "An approved configuration file, secret reference or local endpoint is unavailable")
        })
    }
}

impl HandyApplication {
    pub fn container_settings(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<ContainerSettingsView, AppError> {
        let data = self.data.lock().unwrap();
        let scope = ImageCatalogScope {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
        };
        super::image_catalog_bridge::scope_binding(&data, &scope)?;
        let record = scoped_container_settings(&data, &InstanceKey::new(lab_id, service_id));
        Ok(ContainerSettingsView {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
            config_revision: data.config_revision,
            settings: record.map(|record| record.settings.clone()),
            revision: record.map(|record| record.revision),
            approved_images: record.map_or_else(Vec::new, |record| {
                record
                    .approved_images
                    .iter()
                    .map(ImageArtifactRef::project)
                    .collect()
            }),
            data_choices: record.map_or_else(Vec::new, |record| {
                record
                    .data_history
                    .iter()
                    .map(|(id, format)| ContainerDataChoice {
                        id: *id,
                        format: format.clone(),
                        current: Some(*id) == record.volume_token,
                    })
                    .collect()
            }),
        })
    }

    pub fn container_settings_summary(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<ContainerSettingsSummary, AppError> {
        let data = self.data.lock().unwrap();
        let scope = ImageCatalogScope {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
        };
        super::image_catalog_bridge::scope_binding(&data, &scope)?;
        Ok(settings_summary(
            &data,
            &InstanceKey::new(lab_id, service_id),
        ))
    }

    pub async fn preview_container_settings(
        &self,
        request: ContainerSettingsRequest,
    ) -> Result<ContainerSettingsPreview, AppError> {
        self.preview_container_settings_for_actor(request, Actor::desktop())
            .await
    }

    pub(crate) async fn preview_container_settings_for_actor(
        &self,
        request: ContainerSettingsRequest,
        actor: Actor,
    ) -> Result<ContainerSettingsPreview, AppError> {
        let key = InstanceKey::new(&request.lab_id, &request.service_id);
        let scope = ImageCatalogScope {
            lab_id: request.lab_id.clone(),
            service_id: request.service_id.clone(),
        };
        let (binding, previous, aliases, artifact) = {
            let data = self.data.lock().unwrap();
            self.check_definition_revision(&data, request.expected_config_revision)?;
            let binding = super::image_catalog_bridge::scope_binding(&data, &scope)?;
            let aliases = self
                .connectivity_view(&data, key.lab_id(), key.command_id())?
                .peers
                .into_iter()
                .map(|peer| peer.alias)
                .collect::<Vec<_>>();
            let selected = super::image_catalog_bridge::settings_approval_artifact(
                &data,
                &scope,
                &binding,
                request.approved_candidate_id.as_deref(),
                request.approve_restore,
            )?;
            (
                binding,
                scoped_container_settings(&data, &key).cloned(),
                aliases,
                selected,
            )
        };
        let approval_requested = request.approval_requested();
        let mut changes = Vec::new();
        let next_record = if let Some(mut settings) = request.settings {
            let wants_fresh = settings.data.as_ref().is_some_and(|data| data.fresh);
            let mut history = previous
                .as_ref()
                .map_or_else(BTreeMap::new, |record| record.data_history.clone());
            let existing_volume = settings.data.as_ref().and_then(|data| data.volume_id);
            if let Some(data) = &mut settings.data {
                validate_data(data)?;
                data.fresh = false;
            }
            let volume_token = match &settings.data {
                Some(config) if existing_volume.is_some() && !wants_fresh => {
                    if existing_volume.and_then(|id| history.get(&id)) != Some(&config.format) {
                        return Err(AppError::new(
                            "LOCAL_DATA_FORMAT_CHANGED",
                            "Select an owned volume in this lab with the exact declared data format",
                        ));
                    }
                    existing_volume
                }
                Some(_) if wants_fresh => Some(Uuid::new_v4()),
                Some(config) => match previous
                    .as_ref()
                    .and_then(|record| record.settings.data.as_ref())
                {
                    Some(current) if current.format != config.format => {
                        return Err(AppError::new(
                            "LOCAL_DATA_FORMAT_CHANGED",
                            "Approve a fresh volume before changing the declared data format",
                        ));
                    }
                    Some(_) => previous.as_ref().and_then(|record| record.volume_token),
                    None => Some(Uuid::new_v4()),
                },
                None => None,
            };
            if let (Some(config), Some(token)) = (&mut settings.data, volume_token) {
                config.volume_id = Some(token);
                if history.len() >= 64 && !history.contains_key(&token) {
                    return Err(AppError::new(
                        "LOCAL_APPROVAL_CAPACITY",
                        "This service already retains the maximum number of prior data volumes",
                    ));
                }
                history.insert(token, config.format.clone());
            }
            if let Some(gateway) = &mut settings.gateway {
                if gateway.container_port == 0 || binding.connectivity_for(key.lab_id()).is_none() {
                    return Err(AppError::new(
                        "LOCAL_GATEWAY_UNSUPPORTED",
                        "Choose a container port and approve an internal bridge in this lab",
                    ));
                }
                let old_gateway = previous.as_ref().and_then(|record| record.settings.gateway);
                if gateway.host_port == 0 {
                    gateway.host_port = old_gateway.map_or(0, |old| old.host_port);
                }
                let current_stable = old_gateway
                    .is_some_and(|old| old.host_port == gateway.host_port)
                    && self.runtime.frozen_container(&key).is_some();
                if !current_stable {
                    let lease = self.reserve_container_gateway(&key, *gateway)?;
                    gateway.host_port = lease.allocation().host_port;
                }
            }
            validate_targets(
                settings
                    .inputs
                    .files
                    .iter()
                    .map(|file| file.target.as_str())
                    .chain(
                        settings
                            .inputs
                            .secrets
                            .iter()
                            .filter_map(|secret| secret.target.as_deref()),
                    )
                    .chain(settings.data.iter().map(|data| data.target.as_str())),
            )
            .map_err(|_| {
                AppError::new(
                    "INVALID_LOCAL_INPUTS",
                    "Choose distinct allowed container paths for files and persistent data",
                )
            })?;
            let inputs = settings.inputs.freeze(&aliases).map_err(|_| {
                AppError::new("INVALID_LOCAL_INPUTS", "Use approved regular files, valid distinct input names and an explicit same-lab test endpoint")
            })?;
            let mut record = ApprovedContainerSettings {
                settings,
                revision: previous
                    .as_ref()
                    .map_or(1, |current| current.revision.saturating_add(1)),
                input_revision: Uuid::new_v4(),
                binding: SettingsBinding::from(&binding),
                inputs,
                volume_token,
                data_history: history,
                approved_images: Vec::new(),
            };
            if let Some(current) = previous
                .as_ref()
                .filter(|current| current.same_inputs(&record))
            {
                record.approved_images = current.approved_images.clone();
                record.input_revision = current.input_revision;
            } else {
                record_changes(previous.as_ref(), &record, &mut changes);
            }
            if !record.approved_images.contains(&artifact) {
                if record.approved_images.len() >= MAX_APPROVED_ARTIFACTS {
                    return Err(AppError::new("LOCAL_APPROVAL_CAPACITY", "Remove and review the service settings before adding further image approvals"));
                }
                record.approved_images.push(artifact.clone());
                changes.push("Approve the exact image to receive these local inputs".into());
            }
            Some(record)
        } else {
            if approval_requested {
                return Err(AppError::new(
                    "INVALID_LOCAL_INPUTS",
                    "Add local settings before approving an image for them",
                ));
            }
            if previous.is_some() {
                changes.push(
                    "Remove these local settings and their image approvals; prior data is retained"
                        .into(),
                );
            }
            None
        };
        let approved_image = next_record.as_ref().map(|_| artifact.project());
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let mut next = data.definitions.clone();
        if let Some(record) = next_record {
            next.local.container_settings.insert(key.encoded(), record);
        } else {
            next.local.container_settings.remove(&key.encoded());
        }
        validate_container_settings_document(&next)?;
        let restart_required = match (
            previous.as_ref(),
            scoped_container_settings_document(&next, &key),
        ) {
            (Some(before), Some(after)) => !before.same_inputs(after),
            (None, None) => false,
            _ => true,
        };
        let affected_activation_ids = data
            .activations
            .values()
            .filter(|activation| {
                activation.lab_id == key.lab_id()
                    && activation
                        .acquired_generations
                        .contains_key(key.command_id())
            })
            .map(|activation| activation.id.clone())
            .collect();
        next.revision = next.revision.saturating_add(1);
        let target = DefinitionRef {
            kind: DefinitionKind::Service,
            id: request.service_id.clone(),
        };
        let mut preview = self.create_definition_preview(&mut data, next, vec![target], &actor)?;
        for change in &changes {
            preview.validation.diff.push(DefinitionDiff {
                field: "localContainerSettings".into(),
                before: Value::Null,
                after: Value::String(change.clone()),
            });
        }
        data.previews
            .get_mut(&preview.preview_id)
            .expect("registered preview")
            .response = preview.clone();
        Ok(ContainerSettingsPreview {
            preview_id: preview.preview_id,
            session_id: self.changes.session_id.clone(),
            config_revision: request.expected_config_revision,
            lab_id: request.lab_id,
            service_id: request.service_id,
            changes,
            restart_required,
            affected_activation_ids,
            approved_image,
        })
    }

    pub(super) fn checked_launch_settings(
        &self,
        data: &Data,
        key: &InstanceKey,
        binding: &ContainerBinding,
        artifact: &ImageArtifactRef,
    ) -> Result<Option<ApprovedContainerSettings>, AppError> {
        if !data
            .definitions
            .portable_container_inputs_ready(key.command_id(), key.lab_id())
        {
            return Err(AppError::new(
                "BINDING_UNRESOLVED",
                "Resolve the portable service input roles in the selected lab",
            ));
        }
        let Some(record) = scoped_container_settings(data, key) else {
            return Ok(None);
        };
        record.check_artifact(binding, artifact)?;
        let aliases: Vec<_> = self
            .connectivity_view(data, key.lab_id(), key.command_id())?
            .peers
            .into_iter()
            .map(|peer| peer.alias)
            .collect();
        let current = record
            .settings
            .inputs
            .freeze(&aliases)
            .map_err(|_| local_input_changed())?;
        if current != record.inputs {
            return Err(local_input_changed());
        }
        Ok(Some(record.clone()))
    }

    pub(super) async fn prepare_scoped_local_inputs(
        &self,
        key: &InstanceKey,
        docker: &LocalDockerImages,
        image: PreparedImage,
        settings: &ApprovedContainerSettings,
    ) -> Result<
        (
            PreparedImage,
            Option<Arc<PortLease>>,
            Option<Arc<ResolvedLocalInputs>>,
        ),
        AppError,
    > {
        let lease = settings
            .settings
            .gateway
            .map(|gateway| self.reserve_container_gateway(key, gateway).map(Arc::new))
            .transpose()?;
        let inputs = (!settings.settings.inputs.is_empty())
            .then(|| settings.resolve_inputs(&self.profile_directory, &self.runtime.environment))
            .transpose()?;
        let volumes = match (&settings.settings.data, settings.volume_token) {
            (Some(data), Some(token)) => vec![VolumeMount {
                claim: self.ensure_scoped_volume(key, docker, token).await?,
                target: data.target.clone(),
            }],
            (None, None) => Vec::new(),
            _ => return Err(local_volume_pending()),
        };
        let prepared = image
            .with_local_settings(DockerLocalSettings {
                gateway: settings.settings.gateway.map(|gateway| LoopbackGateway {
                    host_port: gateway.host_port,
                    container_port: gateway.container_port,
                }),
                volumes,
                ..DockerLocalSettings::default()
            })
            .map_err(|_| {
                AppError::new(
                    "INVALID_LOCAL_INPUTS",
                    "The approved inputs cannot be used with this container selection",
                )
            })?;
        let use_relay = settings.settings.gateway.is_some()
            && prepared
                .network_identity()
                .is_some_and(|network| crate::runtime::host_relay_supported(&network.network_id));
        Ok((prepared.with_host_relay(use_relay), lease, inputs))
    }

    async fn ensure_scoped_volume(
        &self,
        key: &InstanceKey,
        docker: &LocalDockerImages,
        token: Uuid,
    ) -> Result<VolumeClaim, AppError> {
        let records = self.data.lock().unwrap().lab_records.clone();
        let lab = key.lab_id();
        let token = token.to_string();
        let slot = format!("volume-{token}");
        let manifest = records.manifest(lab).map_err(|_| local_volume_pending())?;
        if let Some(record) = manifest.resources.values().find(|record| {
            record.logical_slot.as_deref() == Some(slot.as_str())
                && record.state != ResourceState::Removed
        }) {
            let ResourceState::Owned { identity } = &record.state else {
                return Err(local_volume_pending());
            };
            let identity = identity
                .volume
                .as_ref()
                .filter(|identity| identity.service_id == key.command_id())
                .ok_or_else(local_volume_pending)?;
            return verify_volume(docker, identity).await.map_err(|_| {
                AppError::new("LOCAL_VOLUME_UNVERIFIED", "The approved volume no longer matches its exact local engine and ownership record")
            });
        }
        let intent = VolumeIntent::new(lab, key.command_id(), &token).map_err(|_| {
            AppError::new(
                "INVALID_LOCAL_DATA",
                "The selected volume scope is unsupported",
            )
        })?;
        let record = retry_manifest(&records, lab, |revision| {
            begin_creation(
                &records,
                lab,
                revision,
                ResourceKind::DockerVolume,
                ResourceLifetime::Durable,
                &token,
                Some(&slot),
            )
        })?;
        let exact = |identity: &VolumeIdentity| ExactResource {
            backend_id: identity.name.clone(),
            docker: None,
            network: None,
            volume: Some(identity.clone()),
            namespace: format!("handy-{lab}"),
            lab_id: lab.into(),
            name: record.intended_name.clone(),
            kind: ResourceKind::DockerVolume,
        };
        match create_volume(docker, &intent).await {
            Ok(claim) => {
                retry_manifest(&records, lab, |revision| {
                    finish_creation(
                        &records,
                        lab,
                        revision,
                        &record.id,
                        Some(exact(claim.identity())),
                    )
                })?;
                let manifest = records.manifest(lab).map_err(|_| local_volume_pending())?;
                if !manifest.resources.get(&record.id).is_some_and(|record| {
                    matches!(&record.state, ResourceState::Owned { identity } if identity.volume.as_ref() == Some(claim.identity()))
                }) {
                    return Err(local_volume_pending());
                }
                Ok(claim)
            }
            Err(
                DockerSettingsError::BackendUnavailable | DockerSettingsError::VolumeUnverified,
            ) => {
                retry_manifest(&records, lab, |revision| {
                    cancel_unstarted_creation(&records, lab, revision, &record.id)
                })?;
                Err(AppError::new(
                    "LOCAL_VOLUME_UNVERIFIED",
                    "The exact volume could not be created on the approved engine",
                ))
            }
            Err(error) => {
                let identity = match error {
                    DockerSettingsError::Unconfirmed { identity } => identity.as_ref().map(exact),
                    _ => None,
                };
                retry_manifest(&records, lab, |revision| {
                    retain_unconfirmed_creation(
                        &records,
                        lab,
                        revision,
                        &record.id,
                        identity.clone(),
                    )
                })?;
                Err(local_volume_pending())
            }
        }
    }

    pub(super) fn reserve_container_gateway(
        &self,
        key: &InstanceKey,
        gateway: GatewaySettings,
    ) -> Result<PortLease, AppError> {
        self.port_allocator
            .reserve(
                key.lab_id(),
                &key.encoded(),
                &PortRequest {
                    name: "container-gateway".into(),
                    address: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    port: gateway.host_port,
                    transport: Transport::Tcp,
                },
            )
            .map_err(|_| {
                AppError::new(
                    "LOCAL_GATEWAY_PORT_UNAVAILABLE",
                    "The approved loopback port cannot be reserved",
                )
            })
    }

    pub(super) fn check_container_settings_changes(
        &self,
        data: &Data,
        next: &DefinitionDocument,
    ) -> Result<(), AppError> {
        if data.definitions.local.container_settings == next.local.container_settings {
            return Ok(());
        }
        validate_container_settings_document(next)?;
        let keys: BTreeSet<_> = data
            .definitions
            .local
            .container_settings
            .keys()
            .chain(next.local.container_settings.keys())
            .collect();
        for id in keys {
            let before = data.definitions.local.container_settings.get(id);
            let after = next.local.container_settings.get(id);
            if before == after {
                continue;
            }
            let key = parse_instance_id(id)?;
            data.require_known_lab(key.lab_id())?;
            let changed_inputs = match (before, after) {
                (Some(before), Some(after)) => !before.same_inputs(after),
                _ => true,
            };
            let runtime = self.runtime.entry_instance(&key);
            // Definition commit holds data until the settings are persisted. An
            // admission holding this instance lock must finish before a change;
            // an admission that acquires it later reads the committed settings.
            let admitting = changed_inputs
                && data
                    .readiness_locks
                    .get(&key)
                    .and_then(std::sync::Weak::upgrade)
                    .is_some_and(|lock| lock.try_lock().is_err());
            if changed_inputs
                && (runtime.managed
                    || runtime.cleanup_pending
                    || runtime.status == ProcessStatus::Starting
                    || admitting)
            {
                return Err(AppError::new(
                    "SERVICE_IN_USE",
                    "Release the selected lab instance before changing its local settings",
                ));
            }
            if let Some(after) = after {
                after
                    .inputs
                    .revalidate_files()
                    .map_err(|_| local_input_changed())?;
                if let Some(gateway) = after.settings.gateway.filter(|_| changed_inputs) {
                    self.reserve_container_gateway(&key, gateway)?;
                }
            }
        }
        Ok(())
    }
}

impl ContainerSettingsRequest {
    fn approval_requested(&self) -> bool {
        self.approved_candidate_id.is_some() || self.approve_restore
    }
}

pub(super) fn scoped_container_settings<'a>(
    data: &'a Data,
    key: &InstanceKey,
) -> Option<&'a ApprovedContainerSettings> {
    scoped_container_settings_document(&data.definitions, key)
}

fn scoped_container_settings_document<'a>(
    document: &'a DefinitionDocument,
    key: &InstanceKey,
) -> Option<&'a ApprovedContainerSettings> {
    document.local.container_settings.get(&key.encoded())
}

pub(super) fn settings_summary(data: &Data, key: &InstanceKey) -> ContainerSettingsSummary {
    let record = scoped_container_settings(data, key);
    let gateway = record.and_then(|record| record.settings.gateway);
    ContainerSettingsSummary {
        lab_id: key.lab_id().into(),
        service_id: key.command_id().into(),
        revision: record.map(|record| record.revision),
        gateway_container_port: gateway.map(|gateway| gateway.container_port),
        loopback_port: gateway.map(|gateway| gateway.host_port),
        data: record.is_some_and(|record| record.settings.data.is_some()),
        config_files: record.map_or(0, |record| record.settings.inputs.files.len()),
        secret_inputs: record.map_or(0, |record| record.settings.inputs.secrets.len()),
        environment: record.map_or(0, |record| record.settings.inputs.environment.len()),
        local_endpoint: record
            .is_some_and(|record| record.settings.inputs.local_endpoint.is_some()),
    }
}

pub(super) fn validate_container_settings_document(
    document: &DefinitionDocument,
) -> Result<(), AppError> {
    let mut claimed = BTreeSet::new();
    for (encoded, record) in &document.local.container_settings {
        let key = parse_instance_id(encoded)?;
        if !document.local.containers.contains_key(key.command_id()) {
            return Err(AppError::new(
                "LOCAL_INPUTS_IN_USE",
                "Remove the scoped local settings before deleting their container binding",
            ));
        }
        if let Some(gateway) = record.settings.gateway {
            if gateway.host_port == 0 || !claimed.insert(gateway.host_port) {
                return Err(AppError::new(
                    "LOCAL_GATEWAY_PORT_UNAVAILABLE",
                    "Each approved gateway must use a distinct loopback port",
                ));
            }
        }
    }
    Ok(())
}

fn validate_data(data: &ContainerDataSettings) -> Result<(), AppError> {
    let safe = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    if data.format.len() > 64
        || !safe(&data.format)
        || data.target.len() > 255
        || !data
            .target
            .strip_prefix('/')
            .is_some_and(|target| target.split('/').all(safe))
    {
        return Err(AppError::new(
            "INVALID_LOCAL_DATA",
            "Choose an exact container data path and a declared compatibility format",
        ));
    }
    Ok(())
}

fn record_changes(
    before: Option<&ApprovedContainerSettings>,
    after: &ApprovedContainerSettings,
    changes: &mut Vec<String>,
) {
    let prior = before.map(|before| &before.settings);
    let settings = &after.settings;
    if prior.and_then(|prior| prior.gateway) != settings.gateway {
        changes.push(match settings.gateway {
            Some(gateway) => format!(
                "Publish container TCP {} on 127.0.0.1:{}",
                gateway.container_port, gateway.host_port
            ),
            None => "Remove loopback gateway publication".into(),
        });
    }
    if before.and_then(|before| before.volume_token) != after.volume_token
        || prior.and_then(|prior| prior.data.as_ref()) != settings.data.as_ref()
    {
        changes.push(
            "Change the approved persistent data mount; previous volumes are retained".into(),
        );
    }
    if before.is_none_or(|before| before.inputs != after.inputs) {
        changes.push("Review private configuration files, environment, secret references and local endpoint settings".into());
    }
    if before.is_some_and(|before| before.binding != after.binding) {
        changes.push("Review the changed container execution binding".into());
    }
}

pub(super) fn local_input_changed() -> AppError {
    AppError::new(
        "LOCAL_INPUT_CHANGED",
        "A reviewed local input changed; create a fresh settings preview",
    )
}

fn local_volume_pending() -> AppError {
    AppError::new(
        "LOCAL_VOLUME_UNCONFIRMED",
        "The selected persistent volume has an unresolved ownership record",
    )
}

fn retry_manifest<T>(
    records: &LabRecords,
    lab_id: &str,
    mut edit: impl FnMut(u64) -> Result<T, LabError>,
) -> Result<T, AppError> {
    for _ in 0..4 {
        let revision = records
            .manifest(lab_id)
            .map_err(|_| local_volume_pending())?
            .revision;
        match edit(revision) {
            Err(LabError::ManifestConflict) => continue,
            outcome => return outcome.map_err(|_| local_volume_pending()),
        }
    }
    Err(local_volume_pending())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::core_tests::Fixture;

    async fn local_service_fixture() -> Fixture {
        let fixture = Fixture::new();
        let config = fixture.directory.join("fake-docker-config");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(config.join("mode"), "mixed_lab").unwrap();
        let executable = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/execution_bindings/docker_lifecycle_fixture.py");
        fixture
            .app
            .save_container_binding(
                "db",
                Some(ContainerBinding {
                    compose: None,
                    docker_executable: executable,
                    docker_config: config,
                    docker_context: "fixture".into(),
                    artifact: ImageArtifactRef::Local {
                        image_id: format!("sha256:{}", "1".repeat(64)),
                        platform: "linux/amd64".into(),
                        exact_build: None,
                    },
                    candidates: Vec::new(),
                    connectivity: None,
                    list_local_images: false,
                }),
                fixture.app.snapshot().config_revision,
            )
            .await
            .unwrap();
        fixture
    }

    async fn volume_settings(fixture: &Fixture) -> DefinitionApplyRequest {
        let preview = fixture
            .app
            .preview_container_settings(ContainerSettingsRequest {
                lab_id: DEFAULT_LAB_ID.into(),
                service_id: "db".into(),
                expected_config_revision: fixture.app.snapshot().config_revision,
                settings: Some(ContainerSettings {
                    data: Some(ContainerDataSettings {
                        target: "/data".into(),
                        format: "fixture-v1".into(),
                        fresh: false,
                        volume_id: None,
                    }),
                    ..ContainerSettings::default()
                }),
                approved_candidate_id: None,
                approve_restore: false,
            })
            .await
            .unwrap();
        DefinitionApplyRequest {
            preview_id: preview.preview_id,
            expected_session_id: preview.session_id,
            expected_config_revision: preview.config_revision,
            request_id: Uuid::new_v4().to_string(),
        }
    }

    #[tokio::test]
    async fn local_settings_apply_waits_for_instance_admission() {
        let fixture = local_service_fixture().await;
        let apply = volume_settings(&fixture).await;
        let key = InstanceKey::new(DEFAULT_LAB_ID, "db");
        let lock = fixture.app.instance_lifecycle_lock(&key);
        let admitting = lock.lock().await;
        assert!(!fixture.app.runtime.entry_instance(&key).managed);

        let error = fixture
            .app
            .apply_definition(apply.clone(), Actor::desktop())
            .unwrap_err();
        assert_eq!(error.code, "SERVICE_IN_USE");
        assert!(fixture
            .app
            .container_settings(DEFAULT_LAB_ID, "db")
            .unwrap()
            .settings
            .is_none());

        drop(admitting);
        fixture
            .app
            .apply_definition(apply, Actor::desktop())
            .unwrap();
        assert!(fixture
            .app
            .container_settings(DEFAULT_LAB_ID, "db")
            .unwrap()
            .settings
            .is_some());
        fixture.close().await;
    }

    #[tokio::test]
    async fn earlier_container_preparation_reuses_the_volume_generation() {
        let fixture = local_service_fixture().await;
        let apply = volume_settings(&fixture).await;
        let app = &fixture.app;
        app.apply_definition(apply, Actor::desktop()).unwrap();
        let key = InstanceKey::new(DEFAULT_LAB_ID, "db");
        let (engine, prepared, artifact) = app
            .prepare_container_start(DEFAULT_LAB_ID, "db")
            .await
            .unwrap()
            .unwrap();
        let earlier_preparation = prepared.clone();
        let lock = app.instance_lifecycle_lock(&key);
        let guard = lock.lock().await;
        assert!(matches!(
            app.launch_configured_container(&key, engine.clone(), prepared, &artifact, false,)
                .await,
            Ok(crate::runtime::StartDisposition::Managed)
        ));
        let initial = app.runtime.entry_instance(&key);
        assert!(initial.generation_id.is_some());
        assert!(matches!(
            app.launch_configured_container(&key, engine, earlier_preparation, &artifact, false,)
                .await,
            Ok(crate::runtime::StartDisposition::Managed)
        ));
        assert_eq!(
            app.runtime.entry_instance(&key).generation_id,
            initial.generation_id
        );
        assert!(app.runtime.release_managed_instance(&key).await.unwrap());
        drop(guard);
        fixture.close().await;
    }
}
