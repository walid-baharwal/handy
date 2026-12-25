use super::compose::ComposePlan;
use super::docker_images::{DockerReadError, LocalDockerImages, SelectorCache};
use super::docker_network::{
    valid_alias, valid_peer_settings, verify_bridge, verify_bridge_endpoint, NetworkClaim,
    NetworkError, NetworkIdentity, PeerSetting,
};
use super::docker_settings::{
    safe_mount_source, supports_loopback_publish, valid_env_key, validate_targets,
    verify_volume_writers, DockerLocalSettings, DockerSettingsError, LoopbackGateway,
};
use super::image_source::{
    resolve_selected, verify_running_image, ExactLocalBuild, ImageSelection, LaunchImage,
    RuntimeVerification, SelectionError,
};
use crate::local_service_inputs::ResolvedLocalInputs;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;

const INSTANCE_LABEL: &str = "io.handy.instance";
const GENERATION_LABEL: &str = "io.handy.generation";
const COMPOSE_PROJECT_LABEL: &str = "io.handy.compose-project";
const COMPOSE_SERVICE_LABEL: &str = "io.handy.compose-service";
const PULL_DEADLINE: Duration = Duration::from_secs(45);
// Never copy Config.Env through the CLI output pipe.
const INSPECT_EVIDENCE: &str = r#"{"Id":{{json .Id}},"Name":{{json .Name}},"Image":{{json .Image}},"Config":{"Labels":{{json .Config.Labels}}},"State":{{json .State}},"HostConfig":{{json .HostConfig}},"NetworkSettings":{{json .NetworkSettings}},"Mounts":{{json .Mounts}}}"#;

#[derive(Debug, Eq, PartialEq)]
pub enum LifecycleError {
    InvalidIdentity,
    InvalidLogLimit,
    LimitsUnsupported,
    LocalSettings(DockerSettingsError),
    Network(NetworkError),
    StaleGeneration,
    IdentityMismatch,
    ExitedBeforeAcknowledgement,
    Backend(DockerReadError),
    Source(SelectionError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DockerObservation {
    Running,
    Exited(i32),
    NotRunning,
}

impl From<DockerReadError> for LifecycleError {
    fn from(error: DockerReadError) -> Self {
        Self::Backend(error)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DockerLimits {
    pub(crate) cpu_millicores: Option<u64>,
    pub(crate) memory_bytes: Option<u64>,
}

impl DockerLimits {
    pub(crate) fn is_empty(self) -> bool {
        self.cpu_millicores.is_none() && self.memory_bytes.is_none()
    }
}

/// Produced only by preflight against the caller's explicitly selected image.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedImage {
    id: String,
    platform: String,
    backend_session_id: u64,
    compose: Option<ComposeIdentity>,
    limits: DockerLimits,
    network: Option<ContainerNetwork>,
    local_settings: DockerLocalSettings,
    host_relay: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ContainerNetwork {
    claim: NetworkClaim,
    alias: String,
    peers: Vec<PeerSetting>,
}

impl ContainerNetwork {
    fn is_instance_lab(&self, instance: &str) -> bool {
        let lab = &self.claim.identity().lab_id;
        instance
            .strip_prefix(&format!("{}:{lab}", lab.len()))
            .is_some_and(|service| !service.is_empty())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ComposeIdentity {
    project: String,
    service: String,
    connected: bool,
}

impl PreparedImage {
    pub fn image_id(&self) -> &str {
        &self.id
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub fn with_local_settings(
        mut self,
        settings: DockerLocalSettings,
    ) -> Result<Self, LifecycleError> {
        settings.validate().map_err(LifecycleError::LocalSettings)?;
        self.local_settings = settings;
        Ok(self)
    }

    pub(crate) fn with_host_relay(mut self, enabled: bool) -> Self {
        self.host_relay = enabled;
        self
    }

    pub(crate) fn is_host_relay(&self) -> bool {
        self.host_relay
    }

    pub fn local_settings(&self) -> &DockerLocalSettings {
        &self.local_settings
    }

    pub fn with_network(
        mut self,
        claim: NetworkClaim,
        alias: &str,
        peers: Vec<PeerSetting>,
    ) -> Result<Self, LifecycleError> {
        if !valid_alias(alias)
            || !valid_peer_settings(&peers)
            || self.compose.as_ref().is_some_and(|plan| !plan.connected)
        {
            return Err(LifecycleError::Network(NetworkError::InvalidIdentity));
        }
        self.network = Some(ContainerNetwork {
            claim,
            alias: alias.into(),
            peers,
        });
        Ok(self)
    }

    pub fn network_identity(&self) -> Option<&NetworkIdentity> {
        self.network
            .as_ref()
            .map(|network| network.claim.identity())
    }

    pub fn network_alias(&self) -> Option<&str> {
        self.network.as_ref().map(|network| network.alias.as_str())
    }

    pub fn network_peers(&self) -> &[PeerSetting] {
        self.network
            .as_ref()
            .map_or(&[], |network| network.peers.as_slice())
    }

    pub fn preserve_network_from(&mut self, previous: &Self) -> Result<(), LifecycleError> {
        if self.compose != previous.compose
            || (self.network.is_some() && self.network != previous.network)
        {
            return Err(LifecycleError::Network(NetworkError::IdentityMismatch));
        }
        self.network = previous.network.clone();
        Ok(())
    }

    pub(crate) fn limits(&self) -> DockerLimits {
        self.limits
    }

    pub(crate) fn with_limits(mut self, limits: DockerLimits) -> Result<Self, LifecycleError> {
        if limits
            .cpu_millicores
            .is_some_and(|cpu| cpu < 10 || cpu > i64::MAX as u64 / 1_000_000)
            || limits
                .memory_bytes
                .is_some_and(|memory| !(6 * 1024 * 1024..=i64::MAX as u64).contains(&memory))
        {
            return Err(LifecycleError::LimitsUnsupported);
        }
        self.limits = limits;
        Ok(self)
    }
}

/// Returned by a run acknowledgement with an exact ID. Cleanup must still
/// confirm all backend facts before applying any effect.
#[derive(Debug, Eq, PartialEq)]
pub struct PendingContainerClaim(ContainerClaim);

impl PendingContainerClaim {
    pub fn runtime_id(&self) -> &str {
        self.0.runtime_id()
    }

    pub(crate) fn durable_identity(&self, daemon_id: String) -> DurableDockerIdentity {
        self.0.durable_identity(daemon_id)
    }
}

/// Authority for one exact container returned by a successful typed launch.
/// A caller cannot construct it from a container name or matching labels.
#[derive(Debug, Eq, PartialEq)]
pub struct ContainerClaim {
    id: String,
    instance: String,
    generation: String,
    image: PreparedImage,
    used_transient_inputs: bool,
    mount_digest: String,
}

impl ContainerClaim {
    pub fn runtime_id(&self) -> &str {
        &self.id
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn image_id(&self) -> &str {
        &self.image.id
    }
    pub fn image_platform(&self) -> &str {
        &self.image.platform
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum LaunchFailure {
    /// Input failed before the run command, or the stopped failed container
    /// has been verified and removed. No unresolved launch cleanup remains.
    Safe(LifecycleError),
    /// The adapter could not prove the launch or cleanup outcome. Expose the
    /// exact ID if returned by Docker, and retain the attempted generation.
    Unconfirmed {
        error: LifecycleError,
        generation: String,
        container_id: Option<String>,
        pending: Option<PendingContainerClaim>,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum ReplacementFailure {
    Preflight {
        error: LifecycleError,
        previous: ContainerClaim,
    },
    PreviousCleanup {
        error: LifecycleError,
        previous: ContainerClaim,
    },
    Restored {
        replacement: LaunchFailure,
        restored: ContainerClaim,
    },
    RestoreFailed {
        replacement: LaunchFailure,
        restore: LaunchFailure,
    },
    ReplacementUnconfirmed(LaunchFailure),
}

pub struct ReplacementInputs<'a> {
    pub expected_generation: &'a str,
    pub next_generation: &'a str,
    pub rollback_generation: &'a str,
    pub selection: ImageSelection<'a>,
    pub cache: &'a SelectorCache<'a>,
    pub local_builds: &'a [ExactLocalBuild<'a>],
}

pub struct DockerLifecycle<'a> {
    docker: &'a LocalDockerImages,
}

impl<'a> DockerLifecycle<'a> {
    pub fn new(docker: &'a LocalDockerImages) -> Self {
        Self { docker }
    }

    /// Cache evidence comes from the selected local context. Re-inspect the
    /// exact immutable ID here before issuing a run or stopping a predecessor.
    pub async fn prepare(
        &self,
        selection: ImageSelection<'_>,
        cache: &SelectorCache<'_>,
        local_builds: &[ExactLocalBuild<'_>],
    ) -> Result<PreparedImage, LifecycleError> {
        let planned = resolve_selected(selection, &cache.views(), local_builds)
            .map_err(LifecycleError::Source)?;
        let image = match planned {
            LaunchImage::LocalId { image_id, .. } => self.docker.inspect(image_id).await?,
            LaunchImage::RegistryPin {
                repository,
                digest,
                platform,
            } => {
                // RegistryPin requires explicit pull consent from the typed resolver.
                let reference = format!("{repository}@{digest}");
                self.docker
                    .run_with_deadline(
                        &[
                            "image",
                            "pull",
                            "--quiet",
                            "--platform",
                            platform,
                            "--",
                            &reference,
                        ],
                        PULL_DEADLINE,
                    )
                    .await?;
                self.docker.inspect_reference(&reference).await?
            }
        };
        let cache = SelectorCache::new(std::slice::from_ref(&image));
        let views = cache.views();
        if verify_running_image(planned, views.first().copied()) != RuntimeVerification::Verified {
            return Err(LifecycleError::IdentityMismatch);
        }
        if let ImageSelection::Published {
            repository,
            digest,
            platform,
            ..
        } = selection
        {
            let expected = LaunchImage::RegistryPin {
                repository,
                digest,
                platform,
            };
            if verify_running_image(expected, views.first().copied())
                != RuntimeVerification::Verified
            {
                return Err(LifecycleError::IdentityMismatch);
            }
        }
        Ok(PreparedImage {
            id: image.image_id,
            platform: image.platform,
            backend_session_id: self.docker.session_id(),
            compose: None,
            limits: DockerLimits::default(),
            network: None,
            local_settings: DockerLocalSettings::default(),
            host_relay: false,
        })
    }

    pub async fn prepare_compose(
        &self,
        plan: &ComposePlan,
        pull_requested: bool,
        cache: &SelectorCache<'_>,
    ) -> Result<PreparedImage, LifecycleError> {
        self.prepare_compose_selection(plan, plan.selection(pull_requested), cache, &[])
            .await
    }

    pub(crate) async fn prepare_compose_selection(
        &self,
        plan: &ComposePlan,
        selection: ImageSelection<'_>,
        cache: &SelectorCache<'_>,
        builds: &[ExactLocalBuild<'_>],
    ) -> Result<PreparedImage, LifecycleError> {
        let mut image = self.prepare(selection, cache, builds).await?;
        if image.platform != plan.platform() {
            return Err(LifecycleError::IdentityMismatch);
        }
        image.compose = Some(ComposeIdentity {
            project: plan.project_name().into(),
            service: plan.service_id().into(),
            connected: plan.connected(),
        });
        Ok(image)
    }

    pub async fn launch(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
    ) -> Result<ContainerClaim, LaunchFailure> {
        self.launch_with_inputs(instance, generation, image, None, false, |_| true)
            .await
            .map(|(claim, _)| claim)
    }

    pub(crate) async fn launch_one_shot(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
    ) -> Result<(ContainerClaim, DockerObservation), LaunchFailure> {
        self.launch_with_inputs(instance, generation, image, None, true, |_| true)
            .await
    }

    pub(crate) async fn launch_with_inputs(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
        inputs: Option<&ResolvedLocalInputs>,
        allow_exit: bool,
        checkpoint: impl FnOnce(&ContainerClaim) -> bool,
    ) -> Result<(ContainerClaim, DockerObservation), LaunchFailure> {
        if !valid_launch_key(instance, generation) {
            return Err(LaunchFailure::Safe(LifecycleError::InvalidIdentity));
        }
        self.check_image(&image)
            .await
            .map_err(LaunchFailure::Safe)?;
        self.require_limit_support(image.limits)
            .await
            .map_err(LaunchFailure::Safe)?;
        if let Some(network) = &image.network {
            if !network.is_instance_lab(instance) {
                return Err(LaunchFailure::Safe(LifecycleError::Network(
                    NetworkError::InvalidIdentity,
                )));
            }
            tokio::time::timeout(Duration::from_secs(8), self.verify_alias_available(network))
                .await
                .map_err(|_| {
                    LaunchFailure::Safe(LifecycleError::Network(NetworkError::Unavailable))
                })?
                .map_err(LaunchFailure::Safe)?;
        } else {
            self.verify_prepared_network(&image)
                .await
                .map_err(LaunchFailure::Safe)?;
        }
        if image
            .local_settings
            .volumes
            .iter()
            .any(|mount| !mount.claim.matches_instance(instance))
        {
            return Err(LaunchFailure::Safe(LifecycleError::LocalSettings(
                DockerSettingsError::VolumeUnverified,
            )));
        }
        let duplicate_peer_env = image.network_peers().iter().any(|peer| {
            image
                .local_settings
                .environment
                .contains_key(&peer.variable)
                || inputs.is_some_and(|inputs| {
                    inputs.environment_names().any(|key| key == peer.variable)
                })
        });
        if duplicate_peer_env {
            return Err(LaunchFailure::Safe(LifecycleError::LocalSettings(
                DockerSettingsError::InvalidSettings,
            )));
        }
        let mounts =
            LaunchMounts::prepare(&image.local_settings, inputs).map_err(LaunchFailure::Safe)?;
        let peer_env: Vec<_> = image
            .network_peers()
            .iter()
            .map(|peer| format!("{}={}", peer.variable, peer.alias))
            .collect();
        let cpu_arg = image
            .limits
            .cpu_millicores
            .map(|cpu| format!("{}.{:03}", cpu / 1000, cpu % 1000));
        let memory_arg = image.limits.memory_bytes.map(|bytes| bytes.to_string());
        let name = format!("handy-{generation}");
        let instance_label = format!("{INSTANCE_LABEL}={instance}");
        let generation_label = format!("{GENERATION_LABEL}={generation}");
        let mut args = vec![
            "container",
            "run",
            "--detach",
            "--pull=never",
            "--name",
            &name,
            "--label",
            &instance_label,
            "--label",
            &generation_label,
        ];
        if let Some(network) = &image.network {
            args.extend([
                "--network",
                &network.claim.identity().network_id,
                "--network-alias",
                &network.alias,
            ]);
            for setting in &peer_env {
                args.extend(["--env", setting]);
            }
        } else {
            args.insert(4, "--network=none");
        }
        let compose_labels = image.compose.as_ref().map(|compose| {
            [
                format!("{COMPOSE_PROJECT_LABEL}={}", compose.project),
                format!("{COMPOSE_SERVICE_LABEL}={}", compose.service),
            ]
        });
        if let Some(labels) = &compose_labels {
            args.extend(["--label", labels[0].as_str(), "--label", labels[1].as_str()]);
        }
        if let Some(cpu) = &cpu_arg {
            args.extend(["--cpus", cpu]);
        }
        if let Some(memory) = &memory_arg {
            args.extend(["--memory", memory]);
        }
        self.verify_image_mount_requirements(&image, inputs)
            .await
            .map_err(LaunchFailure::Safe)?;
        self.verify_local_settings(&image, None)
            .await
            .map_err(LaunchFailure::Safe)?;
        let env_file = inputs
            .map(ResolvedLocalInputs::docker_env_file)
            .transpose()
            .map_err(|_| {
                LaunchFailure::Safe(LifecycleError::LocalSettings(
                    DockerSettingsError::InvalidSettings,
                ))
            })?
            .flatten();
        let publish = image
            .local_settings
            .gateway
            .filter(|_| !image.is_host_relay())
            .map(LoopbackGateway::publish_argument);
        if let Some(publish) = &publish {
            args.extend(["--publish", publish]);
        }
        for mount in &mounts.arguments {
            args.extend(["--mount", mount]);
        }
        if let Some(file) = &env_file {
            let path =
                file.path()
                    .to_str()
                    .ok_or(LaunchFailure::Safe(LifecycleError::LocalSettings(
                        DockerSettingsError::InvalidSettings,
                    )))?;
            args.extend(["--env-file", path]);
        }
        let plain_env = image
            .local_settings
            .environment
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>();
        for setting in &plain_env {
            args.extend(["--env", setting]);
        }
        args.extend(["--", image.id.as_str()]);
        let output = self.docker.run(&args).await;
        drop(env_file);
        let output = match output {
            Ok(output) => output,
            Err(DockerReadError::LaunchFailed) => {
                return Err(LaunchFailure::Safe(if image.limits.is_empty() {
                    DockerReadError::LaunchFailed.into()
                } else {
                    LifecycleError::LimitsUnsupported
                }))
            }
            Err(error) => return Err(unconfirmed(error.into(), generation, None)),
        };
        let Some(id) = std::str::from_utf8(&output)
            .ok()
            .map(str::trim)
            .filter(|value| valid_container_id(value))
        else {
            return Err(unconfirmed(
                LifecycleError::InvalidIdentity,
                generation,
                None,
            ));
        };
        let claim = ContainerClaim {
            id: id.into(),
            instance: instance.into(),
            generation: generation.into(),
            image,
            used_transient_inputs: inputs.is_some(),
            mount_digest: mount_digest(&mounts.expected),
        };
        // Do not yield between parsing the acknowledgement and saving its
        // immutable identity. An interrupted inspection is reviewable on reopen.
        if !checkpoint(&claim) {
            return Err(unconfirmed(
                LifecycleError::IdentityMismatch,
                generation,
                Some(claim),
            ));
        }
        let inspected = match self.inspect_claim(&claim).await {
            Ok(inspected) => inspected,
            Err(error) => return Err(unconfirmed(error, generation, Some(claim))),
        };
        if !inspected.has_limits(claim.image.limits) {
            if let Err(error) = self.stop(&claim).await {
                return Err(unconfirmed(error, generation, Some(claim)));
            }
            return Err(LaunchFailure::Safe(LifecycleError::LimitsUnsupported));
        }
        if let Some(network) = &claim.image.network {
            if let Err(error) = self.verify_attachment(&claim.id, network, &inspected).await {
                if let Err(cleanup_error) = self.stop(&claim).await {
                    return Err(unconfirmed(cleanup_error, generation, Some(claim)));
                }
                return Err(LaunchFailure::Safe(error));
            }
        }
        if let Err(error) = self.confirm_local_launch(&claim, &inspected, &mounts).await {
            if let Err(cleanup_error) = self.stop(&claim).await {
                return Err(unconfirmed(cleanup_error, generation, Some(claim)));
            }
            return Err(LaunchFailure::Safe(error));
        }
        let observed = observation(inspected.state);
        if matches!(observed, DockerObservation::Running)
            || (allow_exit && matches!(observed, DockerObservation::Exited(_)))
        {
            return Ok((claim, observed));
        }
        if let Err(error) = self.stop(&claim).await {
            return Err(unconfirmed(error, generation, Some(claim)));
        }
        Err(LaunchFailure::Safe(
            LifecycleError::ExitedBeforeAcknowledgement,
        ))
    }

    /// Verifies the exact backend claim before reporting the Docker running bit.
    pub async fn is_running(&self, claim: &ContainerClaim) -> Result<bool, LifecycleError> {
        Ok(self.observe(claim).await? == DockerObservation::Running)
    }

    pub(crate) async fn observe(
        &self,
        claim: &ContainerClaim,
    ) -> Result<DockerObservation, LifecycleError> {
        let inspected = self.inspect_claim(claim).await?;
        claim.verify_inspected_mounts(&inspected)?;
        if !inspected.has_limits(claim.image.limits) {
            return Err(LifecycleError::LimitsUnsupported);
        }
        if inspected.state.running {
            if claim.image.local_settings.gateway.is_some_and(|gateway| {
                if claim.image.is_host_relay() {
                    !inspected.has_no_docker_publication()
                } else {
                    !inspected.matches_gateway(gateway)
                }
            }) {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::GatewayUnsupported,
                ));
            }
            if let Some(network) = &claim.image.network {
                self.verify_attachment(&claim.id, network, &inspected)
                    .await?;
            }
        }
        Ok(observation(inspected.state))
    }

    /// Private output. The caller must redact it before publishing or storing it.
    pub async fn logs(
        &self,
        claim: &ContainerClaim,
        tail: usize,
    ) -> Result<(Vec<u8>, Vec<u8>), LifecycleError> {
        if !(1..=200).contains(&tail) {
            return Err(LifecycleError::InvalidLogLimit);
        }
        self.inspect_claim(claim).await?;
        Ok(self
            .docker
            .run_capture_streams(&[
                "container",
                "logs",
                "--tail",
                &tail.to_string(),
                "--",
                &claim.id,
            ])
            .await?)
    }

    pub async fn cleanup_pending(
        &self,
        claim: &PendingContainerClaim,
    ) -> Result<(), LifecycleError> {
        self.stop(&claim.0).await
    }

    pub async fn stop(&self, claim: &ContainerClaim) -> Result<(), LifecycleError> {
        let initial = self.inspect_claim(claim).await?;
        let initial_mounts_match = mount_digest(&initial.mounts) == claim.mount_digest;
        let stopped = if initial.state.running {
            match self
                .docker
                .run(&["container", "stop", "--time", "3", "--", &claim.id])
                .await
            {
                Ok(_) => {
                    let stopped = self.inspect_claim(claim).await?;
                    if stopped.state.running {
                        return Err(LifecycleError::IdentityMismatch);
                    }
                    stopped
                }
                Err(DockerReadError::Timeout) => self.confirm_timed_out_stop(claim).await?,
                Err(error) => return Err(error.into()),
            }
        } else {
            initial
        };
        // Quiesce only the exact workload. If its mount set is uncertain,
        // retain the stopped container and its data associations for recovery.
        if !initial_mounts_match || mount_digest(&stopped.mounts) != claim.mount_digest {
            return Err(LifecycleError::LocalSettings(
                DockerSettingsError::UnapprovedMountsRetained,
            ));
        }
        self.docker
            .run(&["container", "rm", "--", &claim.id])
            .await?;
        Ok(())
    }

    async fn confirm_timed_out_stop(
        &self,
        claim: &ContainerClaim,
    ) -> Result<ContainerInfo, LifecycleError> {
        // The daemon may still complete the original stop after its CLI times
        // out. Ask for terminal evidence without sending another stop request.
        self.inspect_claim(claim).await?;
        let output = self
            .docker
            .run(&["container", "wait", "--", &claim.id])
            .await?;
        let exit_code = std::str::from_utf8(&output)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .filter(|code| *code >= 0)
            .ok_or(LifecycleError::IdentityMismatch)?;
        let observed = self.inspect_claim(claim).await?;
        if observed.state.running
            || !matches!(observed.state.status.as_deref(), Some("exited" | "dead"))
            || observed.state.exit_code != Some(exit_code)
        {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(observed)
    }

    /// Call under the application's scoped owner/admission guard. Unconfirmed
    /// effects block automatic rollback until the caller reconciles the attempt.
    pub async fn replace(
        &self,
        previous: ContainerClaim,
        inputs: ReplacementInputs<'_>,
    ) -> Result<ContainerClaim, ReplacementFailure> {
        let preparation = async {
            if previous.used_transient_inputs || previous.image.is_host_relay() {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::InvalidSettings,
                ));
            }
            if previous.generation != inputs.expected_generation {
                return Err(LifecycleError::StaleGeneration);
            }
            if !valid_launch_key(&previous.instance, inputs.next_generation)
                || !valid_launch_key(&previous.instance, inputs.rollback_generation)
                || inputs.next_generation == previous.generation
                || inputs.rollback_generation == previous.generation
                || inputs.rollback_generation == inputs.next_generation
            {
                return Err(LifecycleError::InvalidIdentity);
            }
            self.observe(&previous).await?;
            self.verify_claim_mounts(&previous).await?;
            self.check_image(&previous.image).await?;
            self.verify_image_mount_requirements(&previous.image, None)
                .await?;
            let mut selected = self
                .prepare(inputs.selection, inputs.cache, inputs.local_builds)
                .await?
                .with_limits(previous.image.limits)?;
            selected.compose = previous.image.compose.clone();
            selected.preserve_network_from(&previous.image)?;
            selected = selected.with_local_settings(previous.image.local_settings.clone())?;
            self.verify_image_mount_requirements(&selected, None)
                .await?;
            self.verify_local_settings(&selected, Some(&previous.id))
                .await?;
            self.verify_prepared_network(&selected).await?;
            self.require_limit_support(selected.limits).await?;
            Ok(selected)
        }
        .await;
        let replacement = match preparation {
            Ok(image) => image,
            Err(error) => return Err(ReplacementFailure::Preflight { error, previous }),
        };
        if let Err(error) = self.stop(&previous).await {
            return Err(ReplacementFailure::PreviousCleanup { error, previous });
        }
        match self
            .launch(&previous.instance, inputs.next_generation, replacement)
            .await
        {
            Ok(claim) => Ok(claim),
            Err(error @ LaunchFailure::Unconfirmed { .. }) => {
                Err(ReplacementFailure::ReplacementUnconfirmed(error))
            }
            Err(replacement) => match self
                .launch(
                    &previous.instance,
                    inputs.rollback_generation,
                    previous.image,
                )
                .await
            {
                Ok(restored) => Err(ReplacementFailure::Restored {
                    replacement,
                    restored,
                }),
                Err(restore) => Err(ReplacementFailure::RestoreFailed {
                    replacement,
                    restore,
                }),
            },
        }
    }

    pub(crate) async fn require_limit_support(
        &self,
        limits: DockerLimits,
    ) -> Result<(), LifecycleError> {
        if limits.is_empty() {
            return Ok(());
        }
        let output = self
            .docker
            .run(&["info", "--format", "{{json .}}"])
            .await
            .map_err(|_| LifecycleError::LimitsUnsupported)?;
        let info: LimitSupport =
            serde_json::from_slice(&output).map_err(|_| LifecycleError::LimitsUnsupported)?;
        if info.os_type == "linux"
            && (limits.cpu_millicores.is_none() || info.cpu_cfs_quota)
            && (limits.memory_bytes.is_none() || info.memory_limit)
        {
            Ok(())
        } else {
            Err(LifecycleError::LimitsUnsupported)
        }
    }

    pub(crate) async fn stats(&self, claim: &ContainerClaim) -> Result<Vec<u8>, LifecycleError> {
        if self.observe(claim).await? != DockerObservation::Running {
            return Err(LifecycleError::StaleGeneration);
        }
        let data = self
            .docker
            .run(&[
                "stats",
                "--no-stream",
                "--no-trunc",
                "--format",
                "{{json .}}",
                "--",
                &claim.id,
            ])
            .await?;
        if self.observe(claim).await? != DockerObservation::Running {
            return Err(LifecycleError::StaleGeneration);
        }
        Ok(data)
    }

    pub async fn verify_image_mount_requirements(
        &self,
        image: &PreparedImage,
        inputs: Option<&ResolvedLocalInputs>,
    ) -> Result<(), LifecycleError> {
        if image.backend_session_id != self.docker.session_id() {
            return Err(LifecycleError::IdentityMismatch);
        }
        let denied = || LifecycleError::LocalSettings(DockerSettingsError::UnexpectedMounts);
        // Read only the exact image's volume declarations. Inspecting the
        // whole Config would unnecessarily copy environment values.
        let output = self
            .docker
            .run(&[
                "image",
                "inspect",
                "--format",
                "{{json .Config.Volumes}}",
                "--",
                &image.id,
            ])
            .await
            .map_err(|_| denied())?;
        let declared: Option<std::collections::BTreeMap<String, serde_json::Value>> =
            serde_json::from_slice(&output).map_err(|_| denied())?;
        let resolved = inputs.map_or(&[][..], ResolvedLocalInputs::file_mounts);
        let approved = image
            .local_settings
            .targets()
            .chain(resolved.iter().map(|file| file.target.as_str()))
            .collect::<std::collections::BTreeSet<_>>();
        if declared.is_some_and(|targets| {
            targets
                .keys()
                .any(|target| !approved.contains(target.as_str()))
        }) {
            return Err(denied());
        }
        Ok(())
    }

    pub async fn verify_claim_mounts(&self, claim: &ContainerClaim) -> Result<(), LifecycleError> {
        let inspected = self.inspect_claim(claim).await?;
        claim.verify_inspected_mounts(&inspected)
    }

    pub async fn verify_local_settings(
        &self,
        image: &PreparedImage,
        previous_container_id: Option<&str>,
    ) -> Result<(), LifecycleError> {
        let settings = &image.local_settings;
        let files = settings.files.clone();
        if !files.is_empty() {
            tokio::task::spawn_blocking(move || {
                files.iter().try_for_each(|file| file.revalidate())
            })
            .await
            .map_err(|_| LifecycleError::LocalSettings(DockerSettingsError::FileChanged))?
            .map_err(LifecycleError::LocalSettings)?;
        }
        if image.is_host_relay() && settings.gateway.is_none() {
            return Err(LifecycleError::LocalSettings(
                DockerSettingsError::InvalidSettings,
            ));
        }
        if let Some(gateway) = settings.gateway.filter(|_| !image.is_host_relay()) {
            if image.network.is_none() {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::GatewayUnsupported,
                ));
            }
            supports_loopback_publish(self.docker)
                .await
                .map_err(LifecycleError::LocalSettings)?;
            if let Some(id) = previous_container_id {
                if !valid_container_id(id)
                    || !self.inspect_container(id).await?.matches_gateway(gateway)
                {
                    return Err(LifecycleError::LocalSettings(
                        DockerSettingsError::PortUnavailable,
                    ));
                }
                gateway
                    .verify_reachable()
                    .await
                    .map_err(LifecycleError::LocalSettings)?;
            } else {
                gateway
                    .check_available()
                    .map_err(LifecycleError::LocalSettings)?;
            }
        }
        if image.is_host_relay() {
            self.verify_prepared_network(image).await?;
            if image.network.is_none() {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::GatewayUnsupported,
                ));
            }
            if let Some(id) = previous_container_id {
                if !valid_container_id(id)
                    || !self
                        .inspect_container(id)
                        .await?
                        .has_no_docker_publication()
                {
                    return Err(LifecycleError::LocalSettings(
                        DockerSettingsError::GatewayUnsupported,
                    ));
                }
            }
        }
        for volume in &settings.volumes {
            verify_volume_writers(self.docker, &volume.claim, previous_container_id)
                .await
                .map_err(LifecycleError::LocalSettings)?;
        }
        Ok(())
    }

    async fn confirm_local_launch(
        &self,
        claim: &ContainerClaim,
        container: &ContainerInfo,
        mounts: &LaunchMounts,
    ) -> Result<(), LifecycleError> {
        if !mounts.matches(&container.mounts) {
            return Err(LifecycleError::LocalSettings(
                DockerSettingsError::UnexpectedMounts,
            ));
        }
        for volume in &claim.image.local_settings.volumes {
            verify_volume_writers(self.docker, &volume.claim, Some(&claim.id))
                .await
                .map_err(LifecycleError::LocalSettings)?;
        }
        if claim.image.is_host_relay() {
            self.host_relay_target_from(claim, container).await?;
        } else if let Some(gateway) = claim.image.local_settings.gateway {
            if !container.state.running || !container.matches_gateway(gateway) {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::GatewayUnsupported,
                ));
            }
            gateway
                .verify_reachable()
                .await
                .map_err(LifecycleError::LocalSettings)?;
            let after = self.inspect_claim(claim).await?;
            claim.verify_inspected_mounts(&after)?;
            if !after.state.running || !after.matches_gateway(gateway) {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::GatewayUnsupported,
                ));
            }
        }
        Ok(())
    }

    // The host relay must use only a running generation's sole verified
    // endpoint. A route or alias supplied by settings never grants authority.
    pub(crate) async fn host_relay_target(
        &self,
        claim: &ContainerClaim,
    ) -> Result<([u8; 4], String), LifecycleError> {
        let inspected = self.inspect_claim(claim).await?;
        claim.verify_inspected_mounts(&inspected)?;
        self.host_relay_target_from(claim, &inspected).await
    }

    async fn host_relay_target_from(
        &self,
        claim: &ContainerClaim,
        container: &ContainerInfo,
    ) -> Result<([u8; 4], String), LifecycleError> {
        let unavailable = || LifecycleError::LocalSettings(DockerSettingsError::GatewayUnsupported);
        let network = claim.image.network.as_ref().ok_or_else(unavailable)?;
        if !claim.image.is_host_relay()
            || claim.image.local_settings.gateway.is_none()
            || !container.state.running
            || !container.has_no_docker_publication()
        {
            return Err(unavailable());
        }
        let endpoint = container.attachment(network).ok_or_else(unavailable)?;
        let address = endpoint
            .ip_address
            .as_deref()
            .and_then(|address| address.parse::<std::net::Ipv4Addr>().ok())
            .filter(std::net::Ipv4Addr::is_private)
            .ok_or_else(unavailable)?;
        let endpoint_id = endpoint.endpoint_id.as_deref().ok_or_else(unavailable)?;
        verify_bridge_endpoint(self.docker, &network.claim, &claim.id, endpoint_id, address)
            .await
            .map_err(LifecycleError::Network)?;
        Ok((
            address.octets(),
            network.claim.identity().network_id.clone(),
        ))
    }

    pub(crate) async fn verify_prepared_network(
        &self,
        image: &PreparedImage,
    ) -> Result<(), LifecycleError> {
        if let Some(network) = &image.network {
            self.verify_network_claim(network).await?;
        } else if image
            .compose
            .as_ref()
            .is_some_and(|compose| compose.connected)
        {
            return Err(LifecycleError::Network(NetworkError::InvalidIdentity));
        }
        Ok(())
    }

    async fn verify_network_claim(
        &self,
        network: &ContainerNetwork,
    ) -> Result<Vec<String>, LifecycleError> {
        let (claim, members) = verify_bridge(self.docker, network.claim.identity())
            .await
            .map_err(LifecycleError::Network)?;
        if claim != network.claim {
            return Err(LifecycleError::Network(NetworkError::IdentityMismatch));
        }
        Ok(members)
    }

    async fn verify_alias_available(
        &self,
        network: &ContainerNetwork,
    ) -> Result<(), LifecycleError> {
        for id in self.verify_network_claim(network).await? {
            let container = self.inspect_container(&id).await?;
            let endpoint = container
                .network_settings
                .as_ref()
                .and_then(|settings| settings.networks.get(network.claim.name()))
                .filter(|endpoint| endpoint.network_id == network.claim.identity().network_id)
                .ok_or(LifecycleError::Network(NetworkError::IdentityMismatch))?;
            if container
                .name
                .as_deref()
                .is_some_and(|name| name.trim_start_matches('/') == network.alias)
                || endpoint
                    .aliases
                    .as_ref()
                    .is_some_and(|aliases| aliases.contains(&network.alias))
                || endpoint
                    .dns_names
                    .as_ref()
                    .is_some_and(|names| names.contains(&network.alias))
            {
                return Err(LifecycleError::Network(NetworkError::AliasInUse));
            }
        }
        Ok(())
    }

    async fn verify_attachment(
        &self,
        id: &str,
        network: &ContainerNetwork,
        container: &ContainerInfo,
    ) -> Result<(), LifecycleError> {
        if container.attachment(network).is_none()
            || !self
                .verify_network_claim(network)
                .await?
                .iter()
                .any(|member| member == id)
        {
            return Err(LifecycleError::Network(NetworkError::IdentityMismatch));
        }
        Ok(())
    }

    async fn check_image(&self, expected: &PreparedImage) -> Result<(), LifecycleError> {
        if expected.backend_session_id != self.docker.session_id() {
            return Err(LifecycleError::IdentityMismatch);
        }
        let observed = self.docker.inspect(&expected.id).await?;
        if observed.platform != expected.platform {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(())
    }

    async fn inspect_claim(&self, claim: &ContainerClaim) -> Result<ContainerInfo, LifecycleError> {
        if claim.image.backend_session_id != self.docker.session_id() {
            return Err(LifecycleError::IdentityMismatch);
        }
        let container = self.inspect_container(&claim.id).await?;
        if container.image != claim.image.id
            || container.config.labels.get(INSTANCE_LABEL) != Some(&claim.instance)
            || container.config.labels.get(GENERATION_LABEL) != Some(&claim.generation)
        {
            return Err(LifecycleError::IdentityMismatch);
        }
        if claim.image.compose.as_ref().is_some_and(|compose| {
            container.config.labels.get(COMPOSE_PROJECT_LABEL) != Some(&compose.project)
                || container.config.labels.get(COMPOSE_SERVICE_LABEL) != Some(&compose.service)
        }) {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(container)
    }

    async fn inspect_container(&self, id: &str) -> Result<ContainerInfo, LifecycleError> {
        let output = self
            .docker
            .run(&[
                "container",
                "inspect",
                "--format",
                INSPECT_EVIDENCE,
                "--",
                id,
            ])
            .await?;
        let container: ContainerInfo =
            serde_json::from_slice(&output).map_err(|_| LifecycleError::IdentityMismatch)?;
        if container.id != id {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(container)
    }
}

fn unconfirmed(
    error: LifecycleError,
    generation: &str,
    claim: Option<ContainerClaim>,
) -> LaunchFailure {
    LaunchFailure::Unconfirmed {
        error,
        generation: generation.into(),
        container_id: claim.as_ref().map(|claim| claim.id.clone()),
        pending: claim.map(PendingContainerClaim),
    }
}

fn valid_launch_key(instance: &str, generation: &str) -> bool {
    !instance.is_empty()
        && instance.len() <= 512
        && !instance.chars().any(char::is_control)
        && valid_generation(generation)
}

fn valid_generation(generation: &str) -> bool {
    if generation.len() == 32 {
        return lower_hex(generation);
    }
    generation.len() == 36
        && generation.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

fn valid_container_id(id: &str) -> bool {
    id.len() == 64 && lower_hex(id)
}

fn lower_hex(input: &str) -> bool {
    input
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

struct LaunchMounts {
    arguments: Vec<String>,
    expected: Vec<ContainerMountInfo>,
}

impl LaunchMounts {
    fn prepare(
        settings: &DockerLocalSettings,
        inputs: Option<&ResolvedLocalInputs>,
    ) -> Result<Self, LifecycleError> {
        let extra = inputs.map_or(&[][..], ResolvedLocalInputs::file_mounts);
        validate_targets(
            settings
                .targets()
                .chain(extra.iter().map(|file| file.target.as_str())),
        )
        .map_err(LifecycleError::LocalSettings)?;
        if let Some(inputs) = inputs {
            if inputs
                .environment_names()
                .any(|key| !valid_env_key(key) || settings.environment.contains_key(key))
            {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::InvalidSettings,
                ));
            }
        }
        let mut result = Self {
            arguments: Vec::new(),
            expected: Vec::new(),
        };
        for volume in &settings.volumes {
            let name = &volume.claim.identity().name;
            let target = &volume.target;
            result.arguments.push(format!(
                "type=volume,source={name},target={target},volume-nocopy"
            ));
            result.expected.push(ContainerMountInfo {
                kind: "volume".into(),
                source: String::new(),
                name: Some(name.clone()),
                destination: target.clone(),
                writable: true,
            });
        }
        for (source, target) in settings
            .files
            .iter()
            .map(|file| (file.source(), file.target()))
            .chain(
                extra
                    .iter()
                    .map(|file| (file.source.as_path(), file.target.as_str())),
            )
        {
            if !safe_mount_source(source)
                || !source.is_absolute()
                || !std::fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_file())
                || source.canonicalize().ok().as_deref() != Some(source)
            {
                return Err(LifecycleError::LocalSettings(
                    DockerSettingsError::FileChanged,
                ));
            }
            let source = source.to_str().ok_or(LifecycleError::LocalSettings(
                DockerSettingsError::FileChanged,
            ))?;
            result.arguments.push(format!(
                "type=bind,source={source},target={target},readonly"
            ));
            result.expected.push(ContainerMountInfo {
                kind: "bind".into(),
                source: source.into(),
                name: None,
                destination: target.into(),
                writable: false,
            });
        }
        Ok(result)
    }

    fn matches(&self, actual: &[ContainerMountInfo]) -> bool {
        self.expected.len() == actual.len()
            && self.expected.iter().all(|expected| {
                actual
                    .iter()
                    .filter(|candidate| {
                        expected.kind == candidate.kind
                            && expected.destination == candidate.destination
                            && expected.writable == candidate.writable
                            && if expected.kind == "volume" {
                                expected.name == candidate.name
                            } else {
                                expected.source == candidate.source
                            }
                    })
                    .count()
                    == 1
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerInfo {
    id: String,
    image: String,
    config: ContainerConfig,
    state: ContainerState,
    host_config: Option<ContainerHostConfig>,
    name: Option<String>,
    network_settings: Option<ContainerNetworkSettings>,
    #[serde(deserialize_with = "deserialize_mounts")]
    mounts: Vec<ContainerMountInfo>,
}

fn deserialize_mounts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ContainerMountInfo>, D::Error> {
    Option::<Vec<ContainerMountInfo>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

// Named volumes are identified by their name on the verified engine, not by
// Docker's private backing directory. Bind mounts include their exact source.
fn mount_digest(mounts: &[ContainerMountInfo]) -> String {
    let mut entries = mounts
        .iter()
        .map(|mount| {
            let identity = if mount.kind == "volume" {
                mount.name.as_deref().unwrap_or_default()
            } else {
                mount.source.as_str()
            };
            (
                mount.kind.as_str(),
                mount.destination.as_str(),
                identity,
                mount.writable,
            )
        })
        .collect::<Vec<_>>();
    entries.sort_unstable();
    let mut digest = Sha256::new();
    for (kind, target, identity, writable) in entries {
        for field in [kind, target, identity] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        digest.update([u8::from(writable)]);
    }
    format!("{:x}", digest.finalize())
}

#[derive(Deserialize)]
struct ContainerMountInfo {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Destination")]
    destination: String,
    #[serde(rename = "RW")]
    writable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HostPortBinding {
    #[serde(rename = "HostIp")]
    host_ip: String,
    host_port: String,
}

type ContainerPorts = HashMap<String, Option<Vec<HostPortBinding>>>;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerNetworkSettings {
    networks: HashMap<String, ContainerNetworkEndpoint>,
    ports: Option<ContainerPorts>,
}

#[derive(Deserialize)]
struct ContainerNetworkEndpoint {
    #[serde(rename = "NetworkID")]
    network_id: String,
    #[serde(rename = "Aliases")]
    aliases: Option<Vec<String>>,
    #[serde(rename = "DNSNames")]
    dns_names: Option<Vec<String>>,
    #[serde(rename = "IPAddress")]
    ip_address: Option<String>,
    #[serde(rename = "EndpointID")]
    endpoint_id: Option<String>,
}

impl ContainerInfo {
    fn attachment(&self, network: &ContainerNetwork) -> Option<&ContainerNetworkEndpoint> {
        let settings = self.network_settings.as_ref()?;
        if settings.networks.len() != 1 {
            return None;
        }
        settings
            .networks
            .get(network.claim.name())
            .filter(|endpoint| {
                endpoint.network_id == network.claim.identity().network_id
                    && endpoint
                        .aliases
                        .as_ref()
                        .is_some_and(|aliases| aliases.contains(&network.alias))
            })
    }

    fn has_no_docker_publication(&self) -> bool {
        let no_bindings = |ports: &ContainerPorts| {
            ports
                .values()
                .all(|bindings| bindings.as_ref().is_none_or(Vec::is_empty))
        };
        self.host_config.as_ref().is_some_and(|config| {
            config.publish_all_ports == Some(false)
                && config.port_bindings.as_ref().is_none_or(no_bindings)
        }) && self
            .network_settings
            .as_ref()
            .is_some_and(|settings| settings.ports.as_ref().is_none_or(no_bindings))
    }

    fn matches_gateway(&self, gateway: LoopbackGateway) -> bool {
        let target = gateway.binding_key();
        let port = gateway.host_port.to_string();
        let matches = |ports: &ContainerPorts| {
            let mut published = ports.iter().filter_map(|(target, bindings)| {
                bindings
                    .as_ref()
                    .filter(|bindings| !bindings.is_empty())
                    .map(|bindings| (target, bindings))
            });
            matches!(published.next(),
                Some((key, binding)) if key == &target && binding.len() == 1
                    && binding[0].host_ip == "127.0.0.1" && binding[0].host_port == port)
                && published.next().is_none()
        };
        self.host_config
            .as_ref()
            .and_then(|config| config.port_bindings.as_ref())
            .is_some_and(matches)
            && self
                .network_settings
                .as_ref()
                .and_then(|network| network.ports.as_ref())
                .is_some_and(matches)
    }

    fn has_limits(&self, limits: DockerLimits) -> bool {
        limits.is_empty()
            || self.host_config.as_ref().is_some_and(|config| {
                limits
                    .cpu_millicores
                    .is_none_or(|cpu| config.nano_cpus == Some(cpu * 1_000_000))
                    && limits
                        .memory_bytes
                        .is_none_or(|memory| config.memory == Some(memory))
            })
    }
}

#[derive(Deserialize)]
struct LimitSupport {
    #[serde(rename = "OSType")]
    os_type: String,
    #[serde(rename = "CpuCfsQuota", alias = "CPUCfsQuota", default)]
    cpu_cfs_quota: bool,
    #[serde(rename = "MemoryLimit", default)]
    memory_limit: bool,
}

#[derive(Deserialize)]
struct ContainerHostConfig {
    #[serde(rename = "NanoCpus")]
    nano_cpus: Option<u64>,
    #[serde(rename = "Memory")]
    memory: Option<u64>,
    #[serde(rename = "PortBindings")]
    port_bindings: Option<ContainerPorts>,
    #[serde(rename = "PublishAllPorts")]
    publish_all_ports: Option<bool>,
}

fn observation(state: ContainerState) -> DockerObservation {
    match (state.running, state.status.as_deref(), state.exit_code) {
        (true, _, _) => DockerObservation::Running,
        (false, Some("exited"), Some(code)) => DockerObservation::Exited(code),
        _ => DockerObservation::NotRunning,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerConfig {
    labels: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    running: bool,
    status: Option<String>,
    exit_code: Option<i32>,
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const OLD: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const NEW: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    const DIGEST: &str = "sha256:3333333333333333333333333333333333333333333333333333333333333333";
    const REPOSITORY: &str = "registry.example.test/handy/service";
    const PLATFORM: &str = "linux/amd64";
    const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ROLLBACK: &str = "cccccccccccccccccccccccccccccccc";

    struct Fixture(PathBuf);

    impl Fixture {
        async fn new(mode: &str) -> (Self, LocalDockerImages) {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "handy-life-fixture-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("mode"), mode).unwrap();
            let fixture = Self(root);
            let docker = fixture.open().await;
            (fixture, docker)
        }

        async fn open(&self) -> LocalDockerImages {
            let executable = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/execution_bindings/docker_lifecycle_fixture.py");
            LocalDockerImages::open(executable, self.0.clone(), "fixture")
                .await
                .unwrap()
        }

        fn calls(&self) -> Vec<Vec<String>> {
            std::fs::read_to_string(self.0.join("calls"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn local(image_id: &str) -> ImageSelection<'_> {
        ImageSelection::Local {
            image_id,
            platform: PLATFORM,
        }
    }

    fn published(pull_requested: bool) -> ImageSelection<'static> {
        ImageSelection::Published {
            repository: REPOSITORY,
            digest: DIGEST,
            platform: PLATFORM,
            pull_requested,
        }
    }

    async fn launch_first(
        lifecycle: &DockerLifecycle<'_>,
        docker: &LocalDockerImages,
    ) -> ContainerClaim {
        let images = [docker.inspect(OLD).await.unwrap()];
        let cache = SelectorCache::new(&images);
        let image = lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap();
        lifecycle.launch("fixture-api", FIRST, image).await.unwrap()
    }

    #[tokio::test]
    async fn one_shot_retains_exact_cleanup_authority_and_reports_verified_exit_code() {
        for (mode, code) in [("one_shot_success", 0), ("one_shot_failure", 7)] {
            let (fixture, docker) = Fixture::new(mode).await;
            let lifecycle = DockerLifecycle::new(&docker);
            let images = [docker.inspect(OLD).await.unwrap()];
            let cache = SelectorCache::new(&images);
            let image = lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap();
            let (claim, observation) = lifecycle
                .launch_one_shot("fixture-job", FIRST, image)
                .await
                .unwrap();
            assert_eq!(observation, DockerObservation::Exited(code));
            assert_eq!(lifecycle.observe(&claim).await.unwrap(), observation);
            assert!(!fixture
                .calls()
                .iter()
                .any(|args| args.starts_with(&["container".into(), "rm".into()])));
            lifecycle.stop(&claim).await.unwrap();
            assert!(fixture.calls().iter().any(|args| {
                args.starts_with(&["container".into(), "rm".into()])
                    && args.last().unwrap() == claim.runtime_id()
            }));
        }
    }

    #[tokio::test]
    async fn warm_run_and_stop_use_exact_verified_identity_only() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let claim = launch_first(&lifecycle, &docker).await;
        assert_eq!(claim.image_id(), OLD);
        assert!(lifecycle.is_running(&claim).await.unwrap());
        let (stdout, stderr) = lifecycle.logs(&claim, 20).await.unwrap();
        assert_eq!(stdout, b"fixture stdout\n");
        assert_eq!(stderr, b"fixture stderr\n");
        lifecycle.stop(&claim).await.unwrap();
        let calls = fixture.calls();
        assert!(calls
            .iter()
            .any(|call| call.starts_with(&["container".into(), "run".into()])
                && call.contains(&"--pull=never".into())
                && call.last().unwrap() == OLD));
        assert!(calls
            .iter()
            .any(|call| call == &["container", "stop", "--time", "3", "--", claim.runtime_id()]));
        assert!(calls
            .iter()
            .any(|call| call == &["container", "rm", "--", claim.runtime_id()]));
        assert!(!calls
            .iter()
            .flatten()
            .any(|arg| arg == "pull" || arg == "--volumes"));
    }

    #[tokio::test]
    async fn compose_starts_only_its_selected_service_with_a_private_claim() {
        use crate::execution_bindings::compose::{inspect_compose, ComposeInputs};
        let (fixture, docker) = Fixture::new("ok").await;
        std::fs::write(fixture.0.join("compose.yml"), "# fixture only").unwrap();
        let plan = inspect_compose(
            &docker,
            ComposeInputs {
                approved_root: &fixture.0,
                compose_path: std::path::Path::new("compose.yml"),
                project_name: "handy-fixture",
                service_id: "api",
                explicit_services: &["api"],
                selected_platform: PLATFORM,
            },
        )
        .await
        .unwrap();
        let lifecycle = DockerLifecycle::new(&docker);
        let images = [docker.inspect(OLD).await.unwrap()];
        let prepared = lifecycle
            .prepare_compose(&plan, false, &SelectorCache::new(&images))
            .await
            .unwrap()
            .with_limits(fixture_limits())
            .unwrap();
        let claim = lifecycle
            .launch("compose-api", FIRST, prepared)
            .await
            .unwrap();
        assert_eq!(claim.image_id(), OLD);
        assert!(fixture.calls().iter().any(|call| {
            call.starts_with(&["container".into(), "run".into()])
                && call.contains(&"io.handy.compose-project=handy-fixture".into())
                && call.contains(&"io.handy.compose-service=api".into())
                && includes_fixture_limits(call)
        }));
        lifecycle.stop(&claim).await.unwrap();
    }

    #[tokio::test]
    async fn exact_bridge_alias_switch_restore_keeps_peers_and_other_lab() {
        use crate::execution_bindings::docker_network::{
            create_bridge, observe_bridge, remove_empty_bridge, NetworkIntent,
        };
        use crate::instance::InstanceKey;

        let (fixture, docker) = Fixture::new("mixed_lab").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let lab = "a".repeat(32);
        let other_lab = "b".repeat(32);
        let first = NetworkIntent::new(&lab, "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
        let second =
            NetworkIntent::new(&other_lab, "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb").unwrap();
        let bridge = create_bridge(&docker, &first).await.unwrap();
        let other_bridge = create_bridge(&docker, &second).await.unwrap();
        let available = [
            docker.inspect(OLD).await.unwrap(),
            docker.inspect(NEW).await.unwrap(),
        ];
        let cache = SelectorCache::new(&available);
        let prepared = lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap();
        let generate = || uuid::Uuid::new_v4().to_string();
        let db = lifecycle
            .launch(
                &InstanceKey::new(&lab, "db").encoded(),
                &generate(),
                prepared
                    .clone()
                    .with_network(bridge.clone(), "db", vec![])
                    .unwrap(),
            )
            .await
            .unwrap();
        let neighbor = lifecycle
            .launch(
                &InstanceKey::new(&other_lab, "db").encoded(),
                &generate(),
                prepared
                    .clone()
                    .with_network(other_bridge.clone(), "db", vec![])
                    .unwrap(),
            )
            .await
            .unwrap();
        let api_instance = InstanceKey::new(&lab, "api").encoded();
        let api = lifecycle
            .launch(
                &api_instance,
                &generate(),
                prepared
                    .clone()
                    .with_network(
                        bridge.clone(),
                        "api",
                        vec![PeerSetting {
                            variable: "DB_HOST".into(),
                            alias: "db".into(),
                        }],
                    )
                    .unwrap(),
            )
            .await
            .unwrap();
        let api_id = api.runtime_id().to_owned();
        let collision = lifecycle
            .launch(
                &InstanceKey::new(&lab, "unrelated").encoded(),
                &generate(),
                prepared
                    .clone()
                    .with_network(bridge.clone(), "api", vec![])
                    .unwrap(),
            )
            .await;
        assert_eq!(
            collision,
            Err(LaunchFailure::Safe(LifecycleError::Network(
                NetworkError::AliasInUse
            )))
        );
        let cross_lab = lifecycle
            .launch(
                &InstanceKey::new(&other_lab, "unrelated").encoded(),
                &generate(),
                prepared
                    .with_network(bridge.clone(), "api", vec![])
                    .unwrap(),
            )
            .await;
        assert_eq!(
            cross_lab,
            Err(LaunchFailure::Safe(LifecycleError::Network(
                NetworkError::InvalidIdentity
            )))
        );
        assert_eq!(
            remove_empty_bridge(&docker, bridge.identity()).await,
            Err(NetworkError::Occupied)
        );

        let original_generation = api.generation().to_owned();
        let selected_generation = generate();
        let restored_generation = generate();
        let rollback = generate();
        let switched = lifecycle
            .replace(
                api,
                ReplacementInputs {
                    expected_generation: &original_generation,
                    next_generation: &selected_generation,
                    rollback_generation: &rollback,
                    selection: local(NEW),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(switched.image_id(), NEW);
        assert_ne!(switched.runtime_id(), api_id);
        assert!(lifecycle.is_running(&db).await.unwrap());
        assert!(lifecycle.is_running(&neighbor).await.unwrap());
        let restored = lifecycle
            .replace(
                switched,
                ReplacementInputs {
                    expected_generation: &selected_generation,
                    next_generation: &restored_generation,
                    rollback_generation: &rollback,
                    selection: local(OLD),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(restored.image_id(), OLD);
        assert!(lifecycle.is_running(&db).await.unwrap());
        assert!(lifecycle.is_running(&neighbor).await.unwrap());
        let calls = fixture.calls();
        let api_launches = calls
            .iter()
            .filter(|call| {
                call.windows(2)
                    .any(|pair| pair[0] == "--network-alias" && pair[1] == "api")
            })
            .collect::<Vec<_>>();
        assert_eq!(api_launches.len(), 3);
        assert!(api_launches.iter().all(|call| {
            call.windows(2)
                .any(|pair| pair[0] == "--network" && pair[1] == bridge.identity().network_id)
                && call
                    .windows(2)
                    .any(|pair| pair[0] == "--env" && pair[1] == "DB_HOST=db")
        }));
        let mut stale = bridge.identity().clone();
        stale.daemon_id = "unrelated-daemon".into();
        assert_eq!(
            observe_bridge(&docker, &stale).await,
            Err(NetworkError::IdentityMismatch)
        );

        lifecycle.stop(&restored).await.unwrap();
        lifecycle.stop(&db).await.unwrap();
        remove_empty_bridge(&docker, bridge.identity())
            .await
            .unwrap();
        assert_eq!(
            observe_bridge(&docker, bridge.identity()).await.unwrap(),
            None
        );
        assert!(lifecycle.is_running(&neighbor).await.unwrap());
    }

    #[tokio::test]
    async fn volume_and_readonly_file_survive_switch_and_reject_drift() {
        use crate::execution_bindings::docker_settings::{
            create_volume, verify_volume, ReadOnlyFile, VolumeIntent, VolumeMount,
        };
        use crate::instance::InstanceKey;

        let (fixture, docker) = Fixture::new("mixed_lab").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let lab = "a".repeat(32);
        let intent =
            VolumeIntent::new(&lab, "api", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
        let volume = create_volume(&docker, &intent).await.unwrap();
        assert_eq!(
            create_volume(&docker, &intent).await,
            Err(DockerSettingsError::VolumeUnverified)
        );
        let root = fixture.0.canonicalize().unwrap();
        let file = root.join("settings.txt");
        std::fs::write(&file, "approved").unwrap();
        let settings = DockerLocalSettings {
            volumes: vec![VolumeMount {
                claim: volume.clone(),
                target: "/data".into(),
            }],
            files: vec![ReadOnlyFile::approve(&root, &file, "/app/settings.txt").unwrap()],
            ..DockerLocalSettings::default()
        };
        let images = [
            docker.inspect(OLD).await.unwrap(),
            docker.inspect(NEW).await.unwrap(),
        ];
        let cache = SelectorCache::new(&images);
        let generation = uuid::Uuid::new_v4().to_string();
        let replacement = uuid::Uuid::new_v4().to_string();
        let rollback = uuid::Uuid::new_v4().to_string();
        let key = InstanceKey::new(&lab, "api").encoded();
        let prepared = lifecycle
            .prepare(local(OLD), &cache, &[])
            .await
            .unwrap()
            .with_local_settings(settings)
            .unwrap();
        let original = lifecycle
            .launch(&key, &generation, prepared.clone())
            .await
            .unwrap();
        assert_eq!(
            lifecycle.launch(&key, &replacement, prepared).await,
            Err(LaunchFailure::Safe(LifecycleError::LocalSettings(
                DockerSettingsError::VolumeOccupied
            )))
        );
        let inputs = || ReplacementInputs {
            expected_generation: &generation,
            next_generation: &replacement,
            rollback_generation: &rollback,
            selection: local(NEW),
            cache: &cache,
            local_builds: &[],
        };
        std::fs::write(&file, "modified").unwrap();
        let rejected = lifecycle.replace(original, inputs()).await;
        let Err(ReplacementFailure::Preflight { error, previous }) = rejected else {
            panic!("replacement must preserve the old generation")
        };
        assert_eq!(
            error,
            LifecycleError::LocalSettings(DockerSettingsError::FileChanged)
        );
        assert!(lifecycle.is_running(&previous).await.unwrap());
        std::fs::write(&file, "approved").unwrap();
        let modified = lifecycle.replace(previous, inputs()).await.unwrap();
        assert_eq!(modified.image_id(), NEW);
        assert!(fixture.calls().iter().any(|call| call
            .iter()
            .any(|arg| arg.ends_with("target=/app/settings.txt,readonly"))));
        assert_eq!(
            verify_volume(&docker, volume.identity()).await,
            Ok(volume.clone())
        );
        lifecycle.stop(&modified).await.unwrap();
        assert_eq!(verify_volume(&docker, volume.identity()).await, Ok(volume));
        assert!(!fixture
            .calls()
            .iter()
            .any(|call| call.starts_with(&["volume".into(), "rm".into()])));
    }

    #[tokio::test]
    async fn host_relay_only_exposes_exact_private_endpoint_without_docker_publication() {
        use crate::execution_bindings::docker_network::{create_bridge, NetworkIntent};
        use crate::instance::InstanceKey;

        for mode in [
            "ok",
            "relay_untrusted_address",
            "relay_unexpected_publish",
            "relay_publish_all",
            "relay_missing_publish_all",
            "relay_wrong_network_endpoint",
        ] {
            let (fixture, docker) = Fixture::new(mode).await;
            let lifecycle = DockerLifecycle::new(&docker);
            let key = InstanceKey::default_for("gateway").encoded();
            let intent =
                NetworkIntent::new("default", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
            let bridge = create_bridge(&docker, &intent).await.unwrap();
            let network_id = bridge.identity().network_id.clone();
            let images = [docker.inspect(OLD).await.unwrap()];
            let prepared = lifecycle
                .prepare(local(OLD), &SelectorCache::new(&images), &[])
                .await
                .unwrap()
                .with_network(bridge, "gateway", vec![])
                .unwrap()
                .with_local_settings(DockerLocalSettings {
                    gateway: Some(LoopbackGateway {
                        host_port: 44643,
                        container_port: 8080,
                    }),
                    ..DockerLocalSettings::default()
                })
                .unwrap()
                .with_host_relay(true);
            let launched = lifecycle.launch(&key, FIRST, prepared).await;
            if mode == "ok" {
                let claim = launched.unwrap();
                assert_eq!(
                    lifecycle.host_relay_target(&claim).await,
                    Ok(([172, 31, 240, 18], network_id))
                );
                let drift = fixture.0.join("unexpected-observed-volume");
                std::fs::write(&drift, "fixture").unwrap();
                assert_eq!(
                    lifecycle.host_relay_target(&claim).await,
                    Err(LifecycleError::LocalSettings(
                        DockerSettingsError::UnapprovedMountsRetained
                    ))
                );
                std::fs::remove_file(drift).unwrap();
                lifecycle.stop(&claim).await.unwrap();
                assert!(lifecycle.host_relay_target(&claim).await.is_err());
            } else if mode == "relay_wrong_network_endpoint" {
                assert_eq!(
                    launched,
                    Err(LaunchFailure::Safe(LifecycleError::Network(
                        NetworkError::IdentityMismatch
                    )))
                );
            } else {
                assert_eq!(
                    launched,
                    Err(LaunchFailure::Safe(LifecycleError::LocalSettings(
                        DockerSettingsError::GatewayUnsupported
                    )))
                );
            }
            assert!(!fixture
                .calls()
                .iter()
                .flatten()
                .any(|arg| arg == "--publish"));
        }
    }

    #[tokio::test]
    async fn loopback_gateway_requires_safe_engine_and_exact_effective_mapping() {
        use crate::execution_bindings::docker_network::{create_bridge, NetworkIntent};
        use crate::instance::InstanceKey;

        let (fixture, docker) = Fixture::new("unsafe_publish_version").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let key = InstanceKey::default_for("gateway").encoded();
        let intent = NetworkIntent::new("default", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
        let bridge = create_bridge(&docker, &intent).await.unwrap();
        let images = [docker.inspect(OLD).await.unwrap()];
        let cache = SelectorCache::new(&images);
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host_port = probe.local_addr().unwrap().port();
        drop(probe);
        let publication = LoopbackGateway {
            host_port,
            container_port: 8080,
        };
        let prepared = lifecycle
            .prepare(local(OLD), &cache, &[])
            .await
            .unwrap()
            .with_network(bridge, "gateway", vec![])
            .unwrap()
            .with_local_settings(DockerLocalSettings {
                gateway: Some(publication),
                ..DockerLocalSettings::default()
            })
            .unwrap();
        assert_eq!(
            lifecycle.launch(&key, FIRST, prepared.clone()).await,
            Err(LaunchFailure::Safe(LifecycleError::LocalSettings(
                DockerSettingsError::GatewayUnsupported
            )))
        );
        assert!(!fixture
            .calls()
            .iter()
            .any(|call| call.starts_with(&["container".into(), "run".into()])));

        std::fs::write(fixture.0.join("mode"), "ok").unwrap();
        // Fake Docker records its effective mapping, while a CI-only listener
        // simulates the post-launch reachability step separately from real-engine smoke.
        let state = fixture.0.join("state");
        let listener = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(6), async move {
                while !state.is_file() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                tokio::net::TcpListener::bind(("127.0.0.1", host_port))
                    .await
                    .unwrap()
                    .accept()
                    .await
                    .unwrap();
            })
            .await
            .unwrap();
        });
        let claim = lifecycle.launch(&key, FIRST, prepared).await.unwrap();
        listener.await.unwrap();
        assert!(lifecycle.is_running(&claim).await.unwrap());
        assert!(fixture.calls().iter().any(|call| call
            .iter()
            .any(|arg| arg == &publication.publish_argument())));
        lifecycle.stop(&claim).await.unwrap();
    }

    #[tokio::test]
    async fn pull_requires_explicit_consent_and_manifest_identity() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let empty = SelectorCache::new(&[]);
        assert_eq!(
            lifecycle.prepare(published(false), &empty, &[]).await,
            Err(LifecycleError::Source(SelectionError::RegistryPullRequired))
        );
        assert!(!fixture.calls().iter().flatten().any(|arg| arg == "pull"));
        assert_eq!(
            lifecycle
                .prepare(published(true), &empty, &[])
                .await
                .unwrap()
                .id,
            NEW
        );
        assert!(fixture.calls().iter().any(|call| call
            == &[
                "image",
                "pull",
                "--quiet",
                "--platform",
                PLATFORM,
                "--",
                &format!("{REPOSITORY}@{DIGEST}")
            ]));
        let (_fixture, docker) = Fixture::new("wrong_manifest").await;
        let lifecycle = DockerLifecycle::new(&docker);
        assert_eq!(
            lifecycle.prepare(published(true), &empty, &[]).await,
            Err(LifecycleError::IdentityMismatch)
        );
    }

    #[tokio::test]
    async fn switch_rolls_back_only_confirmed_failed_launch_and_only_exact_target() {
        let (fixture, docker) = Fixture::new("exits").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let original = [docker.inspect(OLD).await.unwrap()];
        let previous = lifecycle
            .launch(
                "service",
                FIRST,
                lifecycle
                    .prepare(local(OLD), &SelectorCache::new(&original), &[])
                    .await
                    .unwrap()
                    .with_limits(fixture_limits())
                    .unwrap(),
            )
            .await
            .unwrap();
        let old_id = previous.runtime_id().to_owned();
        let available = [docker.inspect(NEW).await.unwrap()];
        let cache = SelectorCache::new(&available);
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await;
        let Err(ReplacementFailure::Restored {
            replacement,
            restored,
        }) = result
        else {
            panic!("unexpected replacement outcome: {result:?}");
        };
        assert_eq!(
            replacement,
            LaunchFailure::Safe(LifecycleError::ExitedBeforeAcknowledgement)
        );
        assert_eq!(restored.generation(), ROLLBACK);
        assert_eq!(restored.image_id(), OLD);
        let calls = fixture.calls();
        let launches = calls
            .iter()
            .filter(|call| call.starts_with(&["container".into(), "run".into()]))
            .collect::<Vec<_>>();
        assert_eq!(launches.len(), 3);
        assert!(launches
            .into_iter()
            .all(|call| includes_fixture_limits(call)));
        let stopped = calls
            .iter()
            .filter(|call| call.starts_with(&["container".into(), "stop".into()]))
            .collect::<Vec<_>>();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].last(), Some(&old_id));
        let first_stop = calls
            .iter()
            .position(|call| call.starts_with(&["container".into(), "stop".into()]))
            .unwrap();
        assert!(calls[..first_stop]
            .iter()
            .any(|call| call == &["image", "inspect", "--", NEW]));
    }

    fn fixture_limits() -> DockerLimits {
        DockerLimits {
            cpu_millicores: Some(525),
            memory_bytes: Some(64 * 1024 * 1024),
        }
    }

    fn includes_fixture_limits(command: &[String]) -> bool {
        command
            .windows(2)
            .any(|args| args[0] == "--cpus" && args[1] == "0.525")
            && command
                .windows(2)
                .any(|args| args[0] == "--memory" && args[1] == "67108864")
    }

    #[tokio::test]
    async fn unsupported_or_unapplied_limits_leave_no_running_claim() {
        for mode in ["unsupported_limits", "unapplied_limits"] {
            let (fixture, docker) = Fixture::new(mode).await;
            let lifecycle = DockerLifecycle::new(&docker);
            let images = [docker.inspect(OLD).await.unwrap()];
            let selected = lifecycle
                .prepare(local(OLD), &SelectorCache::new(&images), &[])
                .await
                .unwrap()
                .with_limits(fixture_limits())
                .unwrap();
            let result = lifecycle.launch("limited", FIRST, selected).await;
            assert_eq!(
                result,
                Err(LaunchFailure::Safe(LifecycleError::LimitsUnsupported))
            );
            let calls = fixture.calls();
            assert_eq!(
                calls
                    .iter()
                    .any(|call| call.starts_with(&["container".into(), "run".into()])),
                mode == "unapplied_limits",
            );
            assert_eq!(
                calls
                    .iter()
                    .any(|call| call.starts_with(&["container".into(), "rm".into()])),
                mode == "unapplied_limits",
            );
        }
    }

    #[tokio::test]
    async fn one_shot_uses_the_selected_limits() {
        let (fixture, docker) = Fixture::new("one_shot_success").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let images = [docker.inspect(OLD).await.unwrap()];
        let selected = lifecycle
            .prepare(local(OLD), &SelectorCache::new(&images), &[])
            .await
            .unwrap()
            .with_limits(fixture_limits())
            .unwrap();
        let (_, observation) = lifecycle
            .launch_one_shot("limited", FIRST, selected)
            .await
            .unwrap();
        assert_eq!(observation, DockerObservation::Exited(0));
        assert!(fixture
            .calls()
            .iter()
            .any(|call| includes_fixture_limits(call)));
    }

    #[tokio::test]
    async fn successful_switch_and_explicit_restore_preserve_neighbor() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let original = launch_first(&lifecycle, &docker).await;
        let images = [
            docker.inspect(OLD).await.unwrap(),
            docker.inspect(NEW).await.unwrap(),
        ];
        let cache = SelectorCache::new(&images);
        let neighbor = lifecycle
            .launch(
                "neighbor",
                "dddddddddddddddddddddddddddddddd",
                lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap(),
            )
            .await
            .unwrap();
        let switched = lifecycle
            .replace(
                original,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(switched.image_id(), NEW);
        let restored = lifecycle
            .replace(
                switched,
                ReplacementInputs {
                    expected_generation: NEXT,
                    next_generation: ROLLBACK,
                    rollback_generation: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                    selection: local(OLD),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(restored.image_id(), OLD);
        assert!(
            lifecycle
                .inspect_claim(&neighbor)
                .await
                .unwrap()
                .state
                .running
        );
        assert!(!fixture.calls().iter().any(|call| {
            (call[1] == "stop" || call[1] == "rm") && call.last().unwrap() == neighbor.runtime_id()
        }));
    }

    #[tokio::test]
    async fn image_declared_volume_requires_exact_approved_target_before_container_run() {
        use crate::execution_bindings::docker_settings::{
            create_volume, VolumeIntent, VolumeMount,
        };
        use crate::instance::InstanceKey;

        let mut observed = Vec::new();
        for target in [
            None,
            Some("/data"),
            Some("/image-cache/sub"),
            Some("/image-cache"),
        ] {
            let (fixture, docker) = Fixture::new("ok").await;
            let lifecycle = DockerLifecycle::new(&docker);
            std::fs::write(fixture.0.join("unapproved-image-volume"), OLD).unwrap();
            let cache_images = [docker.inspect(OLD).await.unwrap()];
            let mut prepared = lifecycle
                .prepare(local(OLD), &SelectorCache::new(&cache_images), &[])
                .await
                .unwrap();
            if let Some(target) = target {
                let intent = VolumeIntent::new(
                    "default",
                    "fixture-api",
                    "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb",
                )
                .unwrap();
                let claim = create_volume(&docker, &intent).await.unwrap();
                prepared = prepared
                    .with_local_settings(DockerLocalSettings {
                        volumes: vec![VolumeMount {
                            claim,
                            target: target.into(),
                        }],
                        ..DockerLocalSettings::default()
                    })
                    .unwrap();
            }
            let result = lifecycle
                .launch(
                    &InstanceKey::default_for("fixture-api").encoded(),
                    FIRST,
                    prepared,
                )
                .await;
            let calls = fixture.calls();
            let ran = calls
                .iter()
                .any(|call| call.starts_with(&["container".into(), "run".into()]));
            observed.push((target, result.is_ok(), ran));
            if let Ok(claim) = result {
                lifecycle.stop(&claim).await.unwrap();
                if target == Some("/image-cache") {
                    assert!(fixture.0.join("volume-state").exists());
                }
            }
            assert!(!fixture
                .calls()
                .iter()
                .any(|call| call.starts_with(&["volume".into(), "rm".into()])));
        }
        assert_eq!(
            observed,
            [
                (None, false, false),
                (Some("/data"), false, false),
                (Some("/image-cache/sub"), false, false),
                (Some("/image-cache"), true, true),
            ],
        );
    }

    #[tokio::test]
    async fn unexpected_observed_volume_stops_exact_container_but_retains_it_and_its_volumes() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let claim = launch_first(&lifecycle, &docker).await;
        let durable = claim.durable_identity(docker.daemon_id().await.unwrap());
        std::fs::write(fixture.0.join("unexpected-observed-volume"), "fixture").unwrap();
        assert_eq!(
            lifecycle.observe(&claim).await,
            Err(LifecycleError::LocalSettings(
                DockerSettingsError::UnapprovedMountsRetained
            ))
        );
        assert!(lifecycle.stop(&claim).await.is_err());
        let calls = fixture.calls();
        assert!(calls
            .iter()
            .any(|call| call == &["container", "stop", "--time", "3", "--", claim.runtime_id()]));
        assert!(!calls
            .iter()
            .any(|call| call == &["container", "rm", "--", claim.runtime_id()]));
        assert!(!lifecycle.inspect_claim(&claim).await.unwrap().state.running);
        assert!(lifecycle
            .cleanup_durable(claim.runtime_id(), &durable)
            .await
            .is_err());
        assert!(!fixture
            .calls()
            .iter()
            .any(|call| call == &["container", "rm", "--", claim.runtime_id()]));
    }

    #[tokio::test]
    async fn late_native_gateway_mount_drift_retains_unconfirmed_container() {
        use crate::execution_bindings::docker_network::{create_bridge, NetworkIntent};
        use crate::instance::InstanceKey;

        let (fixture, docker) = Fixture::new("gateway_mount_drift").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let intent = NetworkIntent::new("default", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
        let bridge = create_bridge(&docker, &intent).await.unwrap();
        let images = [docker.inspect(OLD).await.unwrap()];
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host_port = socket.local_addr().unwrap().port();
        drop(socket);
        let prepared = lifecycle
            .prepare(local(OLD), &SelectorCache::new(&images), &[])
            .await
            .unwrap()
            .with_network(bridge, "gateway", vec![])
            .unwrap()
            .with_local_settings(DockerLocalSettings {
                gateway: Some(LoopbackGateway {
                    host_port,
                    container_port: 8080,
                }),
                ..DockerLocalSettings::default()
            })
            .unwrap();

        let state = fixture.0.join("state");
        let listener = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(6), async move {
                while !state.is_file() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                tokio::net::TcpListener::bind(("127.0.0.1", host_port))
                    .await
                    .unwrap()
                    .accept()
                    .await
                    .unwrap();
            })
            .await
            .unwrap();
        });
        let result = lifecycle
            .launch(
                &InstanceKey::default_for("gateway").encoded(),
                FIRST,
                prepared,
            )
            .await;
        listener.await.unwrap();
        assert!(
            matches!(
                &result,
                Err(LaunchFailure::Unconfirmed {
                    error: LifecycleError::LocalSettings(
                        DockerSettingsError::UnapprovedMountsRetained
                    ),
                    pending: Some(_),
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(!fixture
            .calls()
            .iter()
            .any(|call| call.starts_with(&["container".into(), "rm".into()])));
    }

    #[tokio::test]
    async fn timed_out_stop_requires_independent_exact_terminal_confirmation_before_removal() {
        for mode in [
            "stop_timeout_exit_confirmed",
            "stop_timeout_exit_unconfirmed",
        ] {
            let (fixture, _) = Fixture::new(mode).await;
            let executable = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/execution_bindings/docker_lifecycle_fixture.py");
            let docker = LocalDockerImages::open_with_deadline(
                executable,
                fixture.0.clone(),
                "fixture",
                Duration::from_millis(750),
            )
            .await
            .unwrap();
            let lifecycle = DockerLifecycle::new(&docker);
            let claim = launch_first(&lifecycle, &docker).await;
            let stopped = lifecycle.stop(&claim).await;
            let confirmed = mode == "stop_timeout_exit_confirmed";
            assert_eq!(stopped.is_ok(), confirmed, "{mode}: {stopped:?}");
            let calls = fixture.calls();
            let stopped_at = calls
                .iter()
                .position(|call| call.starts_with(&["container".into(), "stop".into()]))
                .unwrap();
            let waited_at = calls
                .iter()
                .position(|call| call == &["container", "wait", "--", claim.runtime_id()])
                .unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.starts_with(&["container".into(), "stop".into()]))
                    .count(),
                1
            );
            let exact_inspect = |call: &Vec<String>| {
                call.starts_with(&["container".into(), "inspect".into()])
                    && call.last().is_some_and(|id| id == claim.runtime_id())
            };
            assert!(calls[stopped_at + 1..waited_at].iter().any(&exact_inspect));
            let removed = calls
                .iter()
                .position(|call| call == &["container", "rm", "--", claim.runtime_id()]);
            assert_eq!(removed.is_some(), confirmed);
            let after = removed.unwrap_or(calls.len());
            assert!(calls[waited_at + 1..after].iter().any(exact_inspect));
        }
    }

    #[tokio::test]
    async fn stale_preview_and_changed_claim_cannot_stop_or_pull() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let previous = launch_first(&lifecycle, &docker).await;
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: ROLLBACK,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: published(true),
                    cache: &SelectorCache::new(&[]),
                    local_builds: &[],
                },
            )
            .await;
        let Err(ReplacementFailure::Preflight {
            error: LifecycleError::StaleGeneration,
            previous,
        }) = result
        else {
            panic!("unexpected replacement outcome: {result:?}");
        };
        std::fs::write(fixture.0.join("mode"), "changed_identity").unwrap();
        assert_eq!(
            lifecycle.stop(&previous).await,
            Err(LifecycleError::IdentityMismatch)
        );
        assert!(!fixture
            .calls()
            .iter()
            .flatten()
            .any(|arg| arg == "stop" || arg == "pull"));
    }

    #[tokio::test]
    async fn claim_is_bound_to_the_resolved_local_backend_session() {
        let (_first_fixture, first) = Fixture::new("ok").await;
        let (second_fixture, second) = Fixture::new("ok").await;
        let claim = launch_first(&DockerLifecycle::new(&first), &first).await;
        let second_lifecycle = DockerLifecycle::new(&second);
        assert_eq!(
            second_lifecycle.stop(&claim).await,
            Err(LifecycleError::IdentityMismatch)
        );
        assert_eq!(
            second_fixture.calls(),
            [vec!["context", "inspect", "--", "fixture"]]
        );
    }

    #[tokio::test]
    async fn durable_cleanup_revalidates_exact_id_labels_and_daemon() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let claim = launch_first(&lifecycle, &docker).await;
        let retained = claim.durable_identity(docker.daemon_id().await.unwrap());
        let id = claim.runtime_id().to_owned();
        let restarted = fixture.open().await;
        let cleanup = DockerLifecycle::new(&restarted);
        assert_eq!(
            cleanup.observe_durable(&id, &retained).await,
            DurableDockerObservation::ExactRunning
        );

        std::fs::write(fixture.0.join("mode"), "changed_engine").unwrap();
        assert!(cleanup.cleanup_durable(&id, &retained).await.is_err());
        std::fs::write(fixture.0.join("mode"), "changed_identity").unwrap();
        assert!(cleanup.cleanup_durable(&id, &retained).await.is_err());
        assert!(!fixture.calls().iter().any(|call| call
            .get(1)
            .is_some_and(|action| matches!(action.as_str(), "stop" | "rm"))));

        std::fs::write(fixture.0.join("mode"), "ok").unwrap();
        cleanup.cleanup_durable(&id, &retained).await.unwrap();
        assert_eq!(
            cleanup.observe_durable(&id, &retained).await,
            DurableDockerObservation::Missing
        );
        cleanup.cleanup_durable(&id, &retained).await.unwrap();
        assert_eq!(
            fixture
                .calls()
                .iter()
                .filter(|call| call.get(1).is_some_and(|action| action == "rm"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn unconfirmed_run_blocks_automatic_rollback() {
        let (fixture, docker) = Fixture::new("unconfirmed").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let previous = launch_first(&lifecycle, &docker).await;
        let available = [docker.inspect(NEW).await.unwrap()];
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &SelectorCache::new(&available),
                    local_builds: &[],
                },
            )
            .await;
        assert!(
            matches!(result, Err(ReplacementFailure::ReplacementUnconfirmed(LaunchFailure::Unconfirmed { generation, .. })) if generation == NEXT)
        );
        assert!(!fixture
            .calls()
            .iter()
            .flatten()
            .any(|arg| arg == &format!("handy-{ROLLBACK}")));
    }
}

/// Durable facts recorded only after the launched container was verified.
#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DurableDockerIdentity {
    pub daemon_id: String,
    pub instance_id: String,
    pub generation_id: String,
    pub image_id: String,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_digest: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DurableDockerObservation {
    ExactRunning,
    ExactStopped,
    Missing,
    Changed,
    MountsUnverified,
    Unavailable,
}

impl PreparedImage {
    pub(crate) fn is_compose(&self) -> bool {
        self.compose.is_some()
    }
}

impl ContainerClaim {
    fn verify_inspected_mounts(&self, inspected: &ContainerInfo) -> Result<(), LifecycleError> {
        if mount_digest(&inspected.mounts) != self.mount_digest {
            return Err(LifecycleError::LocalSettings(
                DockerSettingsError::UnapprovedMountsRetained,
            ));
        }
        Ok(())
    }

    pub(crate) fn durable_identity(&self, daemon_id: String) -> DurableDockerIdentity {
        DurableDockerIdentity {
            daemon_id,
            instance_id: self.instance.clone(),
            generation_id: self.generation.clone(),
            image_id: self.image.id.clone(),
            compose_project: self
                .image
                .compose
                .as_ref()
                .map(|compose| compose.project.clone()),
            compose_service: self
                .image
                .compose
                .as_ref()
                .map(|compose| compose.service.clone()),
            mount_digest: Some(self.mount_digest.clone()),
        }
    }
}

impl LocalDockerImages {
    pub(crate) async fn daemon_id(&self) -> Result<String, DockerReadError> {
        let output = self.run(&["info", "--format", "{{.ID}}"]).await?;
        let value = std::str::from_utf8(&output)
            .map_err(|_| DockerReadError::InvalidResponse)?
            .trim();
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
        {
            return Err(DockerReadError::InvalidResponse);
        }
        Ok(value.into())
    }
}

impl DockerLifecycle<'_> {
    pub(crate) async fn observe_durable(
        &self,
        id: &str,
        expected: &DurableDockerIdentity,
    ) -> DurableDockerObservation {
        use DurableDockerObservation::*;
        if !valid_container_id(id)
            || !valid_launch_key(&expected.instance_id, &expected.generation_id)
        {
            return Changed;
        }
        if !matches!(self.docker.daemon_id().await, Ok(id) if id == expected.daemon_id) {
            return Unavailable;
        }
        let output = match self
            .docker
            .run(&[
                "container",
                "inspect",
                "--format",
                INSPECT_EVIDENCE,
                "--",
                id,
            ])
            .await
        {
            Ok(output) => output,
            Err(_) => {
                let selector = format!("id={id}");
                return match self
                    .docker
                    .run(&[
                        "container",
                        "ls",
                        "--all",
                        "--no-trunc",
                        "--filter",
                        &selector,
                        "--format",
                        "{{.ID}}",
                    ])
                    .await
                {
                    Ok(output) if output.iter().all(u8::is_ascii_whitespace) => Missing,
                    _ => Unavailable,
                };
            }
        };
        let Ok(container) = serde_json::from_slice::<ContainerInfo>(&output) else {
            return Unavailable;
        };
        if container.id != id
            || container.image != expected.image_id
            || container.config.labels.get(INSTANCE_LABEL) != Some(&expected.instance_id)
            || container.config.labels.get(GENERATION_LABEL) != Some(&expected.generation_id)
            || container.config.labels.get(COMPOSE_PROJECT_LABEL)
                != expected.compose_project.as_ref()
            || container.config.labels.get(COMPOSE_SERVICE_LABEL)
                != expected.compose_service.as_ref()
        {
            return Changed;
        }
        let verified_mounts = expected.mount_digest.as_deref().map_or_else(
            || container.mounts.is_empty(),
            |digest| mount_digest(&container.mounts) == digest,
        );
        if !verified_mounts {
            return MountsUnverified;
        }
        if container.state.running {
            ExactRunning
        } else {
            ExactStopped
        }
    }

    /// Explicit cleanup for a reviewed durable identity. No name-based stop,
    /// Compose down, volume removal or recovery of runtime authority.
    pub(crate) async fn cleanup_durable(
        &self,
        id: &str,
        expected: &DurableDockerIdentity,
    ) -> Result<(), ()> {
        use DurableDockerObservation::*;
        match self.observe_durable(id, expected).await {
            Missing => return Ok(()),
            ExactRunning => {
                self.docker
                    .run(&["container", "stop", "--time", "3", "--", id])
                    .await
                    .map_err(|_| ())?;
                if self.observe_durable(id, expected).await != ExactStopped {
                    return Err(());
                }
            }
            ExactStopped => {}
            Changed | MountsUnverified | Unavailable => return Err(()),
        }
        self.docker
            .run(&["container", "rm", "--", id])
            .await
            .map_err(|_| ())?;
        if self.observe_durable(id, expected).await == Missing {
            Ok(())
        } else {
            Err(())
        }
    }
}
