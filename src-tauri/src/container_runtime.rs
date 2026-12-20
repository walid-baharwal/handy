use super::gateway_relay::LoopbackRelay;
use super::{
    InstanceKey, LogStream, ProcessStatus, ReleaseGuard, RuntimeManager, StartDisposition,
};
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::{
    ContainerClaim, DockerLifecycle, DockerLimits, DockerObservation, DurableDockerIdentity,
    LaunchFailure, LifecycleError, PendingContainerClaim, PreparedImage,
};
use crate::execution_bindings::docker_network::NetworkIdentity;
use crate::execution_bindings::docker_settings::DockerSettingsError;
use crate::lab_isolation::lab_records::{LabError, LabRecords, DEFAULT_LAB};
use crate::lab_isolation::lab_resources::{
    begin_creation, finish_creation, retain_mounts_unverified, retain_unconfirmed_creation,
    ExactResource, ResourceKind, ResourceLifetime, ResourceRecord, ResourceState,
};
use crate::lab_isolation::port_leases::PortLease;
use crate::local_service_inputs::ResolvedLocalInputs;
use crate::security::Environment;
use serde::Serialize;
use std::sync::{Arc, Mutex, Weak};
use tokio::time::{sleep, Duration};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct ContainerLaunchSettings {
    pub(crate) docker: Arc<LocalDockerImages>,
    pub(crate) prepared: PreparedImage,
    pub(crate) environment: Arc<Environment>,
    pub(crate) one_shot: bool,
    pub(crate) gateway_lease: Option<Arc<PortLease>>,
    pub(crate) resolved_inputs: Option<Arc<ResolvedLocalInputs>>,
    pub(crate) input_revision: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerEvidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    pub image_id: String,
    pub platform: String,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_port: Option<u16>,
}

#[derive(Clone)]
enum Authority {
    Verified(Arc<ContainerClaim>),
    Pending(Arc<PendingContainerClaim>),
    Unconfirmed,
}

#[derive(Clone)]
pub(super) struct ContainerRuntime {
    pub(super) generation: Uuid,
    settings: ContainerLaunchSettings,
    authority: Authority,
    verified: bool,
    manifest_resource: Option<String>,
    untracked_default_daemon: Option<String>,
    relay: Option<Arc<LoopbackRelay>>,
    #[cfg(test)]
    fixture_observation_paused: bool,
    tails: Arc<Mutex<ContainerTails>>,
}

#[derive(Default)]
struct ContainerTails {
    stdout: Vec<String>,
    stderr: Vec<String>,
}

impl ContainerRuntime {
    fn network_authority(
        &self,
        key: &InstanceKey,
        identity: &NetworkIdentity,
    ) -> Option<&Arc<ContainerClaim>> {
        let Authority::Verified(claim) = &self.authority else {
            return None;
        };
        (key.lab_id() == identity.lab_id
            && self.settings.prepared.network_identity() == Some(identity)
            && (!self.settings.prepared.is_host_relay()
                || self.relay.as_ref().is_some_and(|relay| relay.running())))
        .then_some(claim)
    }

    pub(super) fn applied_limits(&self) -> Option<DockerLimits> {
        let limits = self.settings.prepared.limits();
        (self.verified && !limits.is_empty()).then_some(limits)
    }

    pub(super) async fn sample_stats(&self) -> Option<(String, Vec<u8>)> {
        let Authority::Verified(claim) = &self.authority else {
            return None;
        };
        if !self.verified {
            return None;
        }
        let stats = DockerLifecycle::new(&self.settings.docker)
            .stats(claim)
            .await
            .ok()?;
        Some((claim.runtime_id().to_owned(), stats))
    }

    pub(super) fn evidence(&self) -> ContainerEvidence {
        let runtime_id = match &self.authority {
            Authority::Verified(claim) => Some(claim.runtime_id().to_owned()),
            Authority::Pending(claim) => Some(claim.runtime_id().to_owned()),
            Authority::Unconfirmed => None,
        };
        ContainerEvidence {
            runtime_id,
            image_id: self.settings.prepared.image_id().to_owned(),
            platform: self.settings.prepared.platform().to_owned(),
            verified: self.verified,
            gateway_port: (self.verified
                && (!self.settings.prepared.is_host_relay()
                    || self.relay.as_ref().is_some_and(|relay| relay.running())))
            .then(|| self.settings.prepared.local_settings().gateway)
            .flatten()
            .map(|gateway| gateway.host_port),
            network_alias: self
                .verified
                .then(|| self.settings.prepared.network_alias())
                .flatten()
                .map(str::to_owned),
        }
    }
}

impl RuntimeManager {
    #[cfg(test)]
    pub(crate) fn fixture_pause_container_observation(&self, key: &InstanceKey, pause: bool) {
        let mut state = self.state.lock().unwrap();
        let entry = state
            .containers
            .get_mut(key)
            .expect("managed fixture container");
        entry.fixture_observation_paused = pause;
        if pause {
            entry.verified = false;
            let generation = entry.generation;
            self.set_status(
                &mut state,
                key,
                Some(generation),
                ProcessStatus::Failed,
                None,
            );
        }
    }

    /// A cached observer outage does not erase a verified generation's cleanup
    /// claim. Recheck that exact claim before treating its endpoint as owned.
    pub(crate) async fn verify_network_members(
        &self,
        identity: &NetworkIdentity,
        members: &[String],
    ) -> Option<bool> {
        let claims = {
            let state = self.state.lock().unwrap();
            let mut known: std::collections::BTreeMap<_, _> = state
                .containers
                .iter()
                .filter(|(key, _)| !state.releasing.contains(*key))
                .filter_map(|(key, container)| {
                    let claim = container.network_authority(key, identity)?;
                    Some((
                        claim.runtime_id(),
                        (
                            key.clone(),
                            container.generation,
                            container.settings.docker.clone(),
                            claim.clone(),
                            container.verified,
                        ),
                    ))
                })
                .collect();
            members
                .iter()
                .map(|member| known.remove(member.as_str()))
                .collect::<Option<Vec<_>>>()?
        };
        let revalidated = claims.iter().any(|(_, _, _, _, cached)| !cached);
        if revalidated {
            tokio::time::timeout(Duration::from_secs(5), async {
                for (_, _, docker, claim, _) in claims.iter().filter(|(_, _, _, _, cached)| !cached)
                {
                    if !matches!(
                        DockerLifecycle::new(docker).observe(claim).await,
                        Ok(DockerObservation::Running)
                    ) {
                        return None;
                    }
                }
                Some(())
            })
            .await
            .ok()??;
        }
        let state = self.state.lock().unwrap();
        claims
            .iter()
            .all(|(key, generation, _, claim, _)| {
                !state.releasing.contains(key)
                    && state.containers.get(key).is_some_and(|current| {
                        current.generation == *generation
                            && current
                                .network_authority(key, identity)
                                .is_some_and(|owned| Arc::ptr_eq(owned, claim))
                    })
            })
            .then_some(revalidated)
    }

    pub(crate) async fn verify_current_container_mounts(
        &self,
        key: &InstanceKey,
        expected_generation: &str,
    ) -> Result<(), LifecycleError> {
        let (docker, claim) = {
            let state = self.state.lock().unwrap();
            let entry = state
                .containers
                .get(key)
                .filter(|entry| {
                    entry.verified
                        && !state.releasing.contains(key)
                        && entry.generation.to_string() == expected_generation
                })
                .ok_or(LifecycleError::StaleGeneration)?;
            let Authority::Verified(claim) = &entry.authority else {
                return Err(LifecycleError::StaleGeneration);
            };
            (entry.settings.docker.clone(), claim.clone())
        };
        DockerLifecycle::new(&docker)
            .verify_claim_mounts(&claim)
            .await
    }

    pub(crate) fn frozen_container(&self, key: &InstanceKey) -> Option<ContainerLaunchSettings> {
        self.state
            .lock()
            .unwrap()
            .containers
            .get(key)
            .and_then(|container| {
                if container.verified && matches!(container.authority, Authority::Verified(_)) {
                    Some(container.settings.clone())
                } else {
                    None
                }
            })
    }

    pub(crate) async fn launch_container(
        self: &Arc<Self>,
        key: &InstanceKey,
        docker: Arc<LocalDockerImages>,
        prepared: PreparedImage,
        environment: Arc<Environment>,
    ) -> Result<StartDisposition, String> {
        self.launch_container_with_mode(key, docker, prepared, environment, false)
            .await
    }

    pub(crate) async fn launch_container_with_mode(
        self: &Arc<Self>,
        key: &InstanceKey,
        docker: Arc<LocalDockerImages>,
        prepared: PreparedImage,
        environment: Arc<Environment>,
        one_shot: bool,
    ) -> Result<StartDisposition, String> {
        self.launch_container_with_settings(
            key,
            ContainerLaunchSettings {
                docker,
                prepared,
                environment,
                one_shot,
                gateway_lease: None,
                resolved_inputs: None,
                input_revision: None,
            },
        )
        .await
    }

    pub(crate) async fn launch_container_with_settings(
        self: &Arc<Self>,
        key: &InstanceKey,
        settings: ContainerLaunchSettings,
    ) -> Result<StartDisposition, String> {
        let ContainerLaunchSettings {
            docker,
            prepared,
            environment,
            one_shot,
            gateway_lease,
            resolved_inputs,
            input_revision,
        } = settings;
        let generation = Uuid::new_v4();
        let existing = {
            let mut state = self.state.lock().unwrap();
            if state.releasing.contains(key) {
                return Err("INSTANCE_BUSY: another operation is changing this instance".into());
            }
            let existing = state.containers.get(key).cloned();
            if existing.is_none()
                && (state.launches.contains_key(key)
                    || state.controls.contains_key(key)
                    || state.cleanup.contains_key(key)
                    || state
                        .entries
                        .get(key)
                        .is_some_and(|entry| entry.status == ProcessStatus::Running))
            {
                return Err("INSTANCE_CONFLICT: the instance already uses another backend".into());
            }
            state.releasing.insert(key.clone());
            state.invalidate_probes(key);
            if existing.is_none() {
                self.set_status(
                    &mut state,
                    key,
                    Some(generation),
                    ProcessStatus::Starting,
                    None,
                );
            }
            existing
        };
        let _guard = ReleaseGuard { runtime: self, key };
        let lifecycle = DockerLifecycle::new(&docker);
        if let Some(existing) = existing {
            if !Arc::ptr_eq(&existing.settings.docker, &docker)
                || existing.settings.prepared != prepared
                || existing.settings.environment.values != environment.values
                || existing.settings.one_shot != one_shot
                || existing.settings.input_revision != input_revision
                || existing
                    .settings
                    .gateway_lease
                    .as_ref()
                    .map(|lease| lease.allocation())
                    != gateway_lease.as_ref().map(|lease| lease.allocation())
                || !match (&existing.settings.resolved_inputs, &resolved_inputs) {
                    (None, None) => true,
                    (Some(previous), Some(selected)) => Arc::ptr_eq(previous, selected),
                    _ => false,
                }
            {
                return Err(
                    "INSTANCE_CONFLICT: the running instance uses a different Docker selection"
                        .into(),
                );
            }
            let Authority::Verified(claim) = existing.authority else {
                return Err("CLEANUP_PENDING: Docker launch ownership is unresolved".into());
            };
            if prepared.is_host_relay()
                && !existing.relay.as_ref().is_some_and(|relay| relay.running())
            {
                return Err(
                    "LOCAL_GATEWAY_UNSUPPORTED: the frozen loopback gateway is no longer running"
                        .into(),
                );
            }
            return match lifecycle.observe(&claim).await {
                Ok(DockerObservation::Running) => Ok(StartDisposition::Managed),
                Ok(observed @ DockerObservation::Exited(_)) if one_shot => {
                    let (status, exit_code) = docker_status(observed, true);
                    self.set_status(
                        &mut self.state.lock().unwrap(),
                        key,
                        Some(existing.generation),
                        status,
                        exit_code,
                    );
                    Ok(StartDisposition::Managed)
                }
                Ok(_) => Err(
                    "CLEANUP_PENDING: release the stopped container before starting it again"
                        .into(),
                ),
                Err(_) => Err(
                    "DOCKER_IDENTITY_UNVERIFIED: the existing claim could not be revalidated"
                        .into(),
                ),
            };
        }

        if let Some(lease) = &gateway_lease {
            if lease.reclaim_tcp().is_err() {
                self.set_status(
                    &mut self.state.lock().unwrap(),
                    key,
                    None,
                    ProcessStatus::Failed,
                    None,
                );
                return Err("LOCAL_GATEWAY_PORT_UNAVAILABLE: the approved loopback port could not be reclaimed".into());
            }
        }
        let uses_private_inputs = resolved_inputs.is_some();
        let mut manifest = match self
            .begin_docker_resource(key, &docker, &prepared, generation, uses_private_inputs)
            .await
        {
            Ok(record) => record,
            Err(error) => {
                self.set_status(
                    &mut self.state.lock().unwrap(),
                    key,
                    None,
                    ProcessStatus::Failed,
                    None,
                );
                return Err(error);
            }
        };
        // Ordinary Default-lab launches did not create a manifest row. Keep
        // that behavior, but establish the daemon identity needed to checkpoint
        // any acknowledged instance that cannot be safely removed.
        let untracked_default_daemon = if manifest.is_none()
            && key.lab_id() == DEFAULT_LAB
            && self.lab_records.get().is_some()
        {
            match docker.daemon_id().await {
                Ok(daemon) => Some(daemon),
                Err(_) => {
                    self.set_status(
                        &mut self.state.lock().unwrap(),
                        key,
                        None,
                        ProcessStatus::Failed,
                        None,
                    );
                    return Err("DOCKER_IDENTITY_UNVERIFIED: the local Docker daemon has no verified identity".into());
                }
            }
        } else {
            None
        };
        if let Some(lease) = gateway_lease.as_ref().filter(|_| !prepared.is_host_relay()) {
            lease.handoff();
        }
        let mut launch = lifecycle
            .launch_with_inputs(
                &key.encoded(),
                &generation.to_string(),
                prepared.clone(),
                resolved_inputs.as_deref(),
                one_shot,
            )
            .await
            .map(|(claim, observation)| (Arc::new(claim), observation));
        if let (
            Some(daemon),
            Some(records),
            Err(LaunchFailure::Unconfirmed {
                pending: Some(_), ..
            }),
        ) = (
            untracked_default_daemon.as_ref(),
            self.lab_records.get(),
            &launch,
        ) {
            match record_docker_creation(records, key, &prepared, generation) {
                Ok(resource) => manifest = Some((daemon.clone(), resource)),
                Err(_) => self.push_log(
                    key,
                    Some(generation),
                    LogStream::System,
                    "The exact pending Docker container is retained, but its resource checkpoint could not be recorded".into(),
                ),
            }
        }
        let manifest_resource = manifest.as_ref().map(|(_, pending)| pending.id.clone());
        let mut durable = true;
        if let Some((daemon_id, pending)) = manifest {
            let Some(records) = self.lab_records.get() else {
                unreachable!("manifest resources require the profile lab store");
            };
            let exact = |id, docker| exact_docker_resource(key, &pending, id, docker);
            durable = match &launch {
                Ok((claim, _)) => {
                    let identity = (docker.daemon_id().await.as_deref() == Ok(daemon_id.as_str()))
                        .then(|| exact(claim.runtime_id(), claim.durable_identity(daemon_id)));
                    let confirmed = identity.is_some();
                    retry_manifest(records, key.lab_id(), |revision| {
                        finish_creation(
                            records,
                            key.lab_id(),
                            revision,
                            &pending.id,
                            identity.clone(),
                        )
                    })
                    .is_ok()
                        && confirmed
                }
                Err(LaunchFailure::Safe(_)) => {
                    mark_docker_resource_removed(records, key.lab_id(), &pending.id).is_ok()
                }
                Err(LaunchFailure::Unconfirmed { pending: claim, .. }) => {
                    let identity = match claim {
                        Some(claim)
                            if docker.daemon_id().await.as_deref() == Ok(daemon_id.as_str()) =>
                        {
                            Some(exact(claim.runtime_id(), claim.durable_identity(daemon_id)))
                        }
                        _ => None,
                    };
                    let _ = retry_manifest(records, key.lab_id(), |revision| {
                        retain_unconfirmed_creation(
                            records,
                            key.lab_id(),
                            revision,
                            &pending.id,
                            identity.clone(),
                        )
                    });
                    false
                }
            };
        }
        let untracked_default_daemon =
            untracked_default_daemon.filter(|_| manifest_resource.is_none());
        let mut relay = None;
        let mut relay_cleanup_pending = false;
        if let Ok((claim, observation)) = &launch {
            if prepared.is_host_relay() {
                let started = if durable && *observation == DockerObservation::Running {
                    if let (Some(gateway), Some(lease)) =
                        (prepared.local_settings().gateway, gateway_lease.as_ref())
                    {
                        let runtime = Arc::downgrade(self);
                        let instance = key.clone();
                        LoopbackRelay::start(
                            Arc::clone(&docker),
                            Arc::clone(claim),
                            gateway,
                            lease,
                            move || {
                                runtime.upgrade().is_some_and(|runtime| {
                                    let state = runtime.state.lock().unwrap();
                                    !state.releasing.contains(&instance)
                                        && state.containers.get(&instance).is_some_and(|entry| {
                                            entry.generation == generation && entry.verified
                                        })
                                        && state.entries.get(&instance).is_some_and(|entry| {
                                            entry.status == ProcessStatus::Running
                                        })
                                })
                            },
                        )
                        .await
                    } else {
                        Err(DockerSettingsError::GatewayUnsupported)
                    }
                } else {
                    Err(DockerSettingsError::GatewayUnsupported)
                };
                match started {
                    Ok(started) => relay = Some(Arc::new(started)),
                    Err(error) => {
                        if lifecycle.stop(claim).await.is_ok() {
                            if let (Some(records), Some(resource)) =
                                (self.lab_records.get(), manifest_resource.as_ref())
                            {
                                let _ =
                                    mark_docker_resource_removed(records, key.lab_id(), resource);
                            }
                            launch = Err(LaunchFailure::Safe(LifecycleError::LocalSettings(error)));
                        } else {
                            relay_cleanup_pending = true;
                        }
                    }
                }
            }
        }
        let settings = ContainerLaunchSettings {
            docker,
            prepared,
            environment,
            one_shot,
            gateway_lease,
            resolved_inputs,
            input_revision,
        };
        let mut state = self.state.lock().unwrap();
        match launch {
            Ok((claim, observation)) => {
                state.containers.insert(
                    key.clone(),
                    ContainerRuntime {
                        generation,
                        settings,
                        authority: Authority::Verified(claim),
                        verified: !relay_cleanup_pending,
                        manifest_resource: manifest_resource.clone(),
                        untracked_default_daemon,
                        relay,
                        #[cfg(test)]
                        fixture_observation_paused: false,
                        tails: Arc::new(Mutex::new(ContainerTails::default())),
                    },
                );
                if relay_cleanup_pending {
                    self.set_status(
                        &mut state,
                        key,
                        Some(generation),
                        ProcessStatus::Failed,
                        None,
                    );
                    return Err("DOCKER_CLEANUP_PENDING: Gateway launch could not be verified and the exact container is retained".into());
                }
                let (status, exit_code) = docker_status(observation, one_shot);
                self.set_status(&mut state, key, Some(generation), status, exit_code);
                self.push_log(
                    key,
                    Some(generation),
                    LogStream::System,
                    "Started a verified Docker container".into(),
                );
                drop(state);
                drop(_guard);
                tokio::spawn(watch_container(
                    Arc::downgrade(self),
                    key.clone(),
                    generation,
                ));
                if durable {
                    Ok(StartDisposition::Managed)
                } else {
                    Err("DOCKER_RESOURCE_UNCONFIRMED: the live container claim could not be checkpointed durably".into())
                }
            }
            Err(LaunchFailure::Safe(error)) => {
                self.set_status(&mut state, key, None, ProcessStatus::Failed, None);
                let message = match error {
                    LifecycleError::LimitsUnsupported =>
                        "RESOURCE_LIMIT_UNSUPPORTED: Docker could not apply and verify the requested hard limits",
                    LifecycleError::Network(crate::execution_bindings::docker_network::NetworkError::AliasInUse) =>
                        "LAB_ALIAS_CONFLICT: the approved lab alias is already in use",
                    LifecycleError::Network(_) =>
                        "LAB_NETWORK_UNAVAILABLE: the approved lab network or attachment could not be verified",
                    LifecycleError::LocalSettings(crate::execution_bindings::docker_settings::DockerSettingsError::PortUnavailable) =>
                        "LOCAL_GATEWAY_PORT_UNAVAILABLE: the approved loopback port is unavailable",
                    LifecycleError::LocalSettings(crate::execution_bindings::docker_settings::DockerSettingsError::GatewayUnsupported
                        | crate::execution_bindings::docker_settings::DockerSettingsError::GatewayUnreachable) =>
                        "LOCAL_GATEWAY_UNSUPPORTED: the approved loopback gateway could not be verified",
                    LifecycleError::LocalSettings(crate::execution_bindings::docker_settings::DockerSettingsError::VolumeOccupied) =>
                        "LOCAL_VOLUME_OCCUPIED: another container holds the approved data volume",
                    LifecycleError::LocalSettings(crate::execution_bindings::docker_settings::DockerSettingsError::VolumeUnverified) =>
                        "LOCAL_VOLUME_UNVERIFIED: the approved data volume could not be verified",
                    LifecycleError::LocalSettings(DockerSettingsError::UnexpectedMounts) =>
                        "IMAGE_MOUNTS_UNAPPROVED: review the exact image volume targets and approve matching local mounts before starting",
                    LifecycleError::LocalSettings(DockerSettingsError::UnapprovedMountsRetained) =>
                        "IMAGE_MOUNTS_RETAINED: the exact container and its unapproved mounts were retained for review",
                    LifecycleError::LocalSettings(_) =>
                        "LOCAL_INPUT_UNAVAILABLE: the approved local inputs could not be verified",
                    _ => "DOCKER_START_FAILED: the verified container could not be started",
                };
                Err(message.into())
            }
            Err(LaunchFailure::Unconfirmed { pending, error, .. }) => {
                let authority = pending.map_or(Authority::Unconfirmed, |claim| {
                    Authority::Pending(Arc::new(claim))
                });
                state.containers.insert(
                    key.clone(),
                    ContainerRuntime {
                        generation,
                        settings,
                        authority,
                        verified: false,
                        manifest_resource,
                        untracked_default_daemon,
                        relay: None,
                        #[cfg(test)]
                        fixture_observation_paused: false,
                        tails: Arc::new(Mutex::new(ContainerTails::default())),
                    },
                );
                self.set_status(
                    &mut state,
                    key,
                    Some(generation),
                    ProcessStatus::Failed,
                    None,
                );
                if error
                    == LifecycleError::LocalSettings(DockerSettingsError::UnapprovedMountsRetained)
                {
                    Err("IMAGE_MOUNTS_RETAINED: the exact container and its unapproved mounts were retained for review".into())
                } else {
                    Err("DOCKER_CLEANUP_PENDING: the launch outcome could not be confirmed".into())
                }
            }
        }
    }

    async fn begin_docker_resource(
        &self,
        key: &InstanceKey,
        docker: &LocalDockerImages,
        prepared: &PreparedImage,
        generation: Uuid,
        uses_private_inputs: bool,
    ) -> Result<Option<(String, ResourceRecord)>, String> {
        let Some(records) = self.lab_records.get().filter(|_| {
            key.lab_id() != DEFAULT_LAB
                || prepared.network_identity().is_some()
                || uses_private_inputs
                || !prepared.local_settings().volumes.is_empty()
        }) else {
            return Ok(None);
        };
        match records.inspect(key.lab_id()) {
            Ok(_) => {}
            // Earlier core fixtures create in-memory lab aliases only.
            #[cfg(test)]
            Err(LabError::UnknownLab | LabError::InvalidId) => return Ok(None),
            Err(error) => return Err(format!("LAB_RESOURCE_CONFLICT: {error:?}")),
        }
        let daemon_id = docker.daemon_id().await.map_err(|_| {
            "DOCKER_IDENTITY_UNVERIFIED: the local Docker daemon has no verified identity"
                .to_string()
        })?;
        let resource = record_docker_creation(records, key, prepared, generation)
            .map_err(|error| format!("LAB_RESOURCE_CONFLICT: {error:?}"))?;
        Ok(Some((daemon_id, resource)))
    }

    pub(super) async fn release_container(&self, key: &InstanceKey) -> Result<bool, String> {
        let container = {
            let mut state = self.state.lock().unwrap();
            if state.releasing.contains(key) {
                return Err("INSTANCE_BUSY: another operation is changing this instance".into());
            }
            let Some(container) = state.containers.get(key).cloned() else {
                return Ok(false);
            };
            state.releasing.insert(key.clone());
            self.set_status(
                &mut state,
                key,
                Some(container.generation),
                ProcessStatus::Stopping,
                None,
            );
            container
        };
        let _guard = ReleaseGuard { runtime: self, key };
        if let Some(relay) = &container.relay {
            relay.stop().await;
        }
        let lifecycle = DockerLifecycle::new(&container.settings.docker);
        let stopped = match &container.authority {
            Authority::Verified(claim) => {
                if let Ok((out, err)) = lifecycle.logs(claim, 200).await {
                    self.publish_container_logs(key, &container, &out, &err);
                }
                lifecycle.stop(claim).await
            }
            Authority::Pending(claim) => lifecycle.cleanup_pending(claim).await,
            Authority::Unconfirmed => {
                let mut state = self.state.lock().unwrap();
                self.set_status(
                    &mut state,
                    key,
                    Some(container.generation),
                    ProcessStatus::Failed,
                    None,
                );
                return Err("DOCKER_CLEANUP_UNCONFIRMED: Docker did not provide a container ID; inspect the local engine".into());
            }
        };
        let retained_resource = if matches!(
            stopped,
            Err(LifecycleError::LocalSettings(
                DockerSettingsError::UnapprovedMountsRetained
            ))
        ) && container.manifest_resource.is_none()
        {
            self.checkpoint_retained_default_mounts(key, &container)
                .await
        } else {
            None
        };
        let mut state = self.state.lock().unwrap();
        if let Err(error) = stopped {
            if let (Some(resource), Some(current)) =
                (retained_resource, state.containers.get_mut(key))
            {
                current.manifest_resource = Some(resource);
            }
            self.set_status(
                &mut state,
                key,
                Some(container.generation),
                ProcessStatus::Failed,
                None,
            );
            return Err(match error {
                LifecycleError::LocalSettings(DockerSettingsError::UnapprovedMountsRetained) =>
                    "IMAGE_MOUNTS_RETAINED: the exact container and its unapproved mounts were retained for review",
                _ => "DOCKER_CLEANUP_PENDING: the exact container could not be verified and removed",
            }.into());
        }
        if let (Some(records), Some(resource)) =
            (self.lab_records.get(), &container.manifest_resource)
        {
            if mark_docker_resource_removed(records, key.lab_id(), resource).is_err() {
                self.push_log(
                    key,
                    Some(container.generation),
                    LogStream::System,
                    "Container stopped, but its lab resource checkpoint was unconfirmed".into(),
                );
            }
        }
        state.containers.remove(key);
        self.set_status(
            &mut state,
            key,
            Some(container.generation),
            ProcessStatus::Stopped,
            None,
        );
        self.push_log(
            key,
            Some(container.generation),
            LogStream::System,
            "Removed the claimed Docker container".into(),
        );
        Ok(true)
    }
    async fn checkpoint_retained_default_mounts(
        &self,
        key: &InstanceKey,
        container: &ContainerRuntime,
    ) -> Option<String> {
        let daemon = container.untracked_default_daemon.as_ref()?;
        let records = self.lab_records.get()?;
        let (id, identity) = match &container.authority {
            Authority::Verified(claim) => {
                (claim.runtime_id(), claim.durable_identity(daemon.clone()))
            }
            Authority::Pending(claim) => {
                (claim.runtime_id(), claim.durable_identity(daemon.clone()))
            }
            Authority::Unconfirmed => return None,
        };
        let retained = async {
            if container.settings.docker.daemon_id().await.as_deref() != Ok(daemon.as_str()) {
                return None;
            }
            let resource = record_docker_creation(
                records,
                key,
                &container.settings.prepared,
                container.generation,
            )
            .ok()?;
            let exact = exact_docker_resource(key, &resource, id, identity);
            retry_manifest(records, key.lab_id(), |revision| {
                retain_mounts_unverified(
                    records,
                    key.lab_id(),
                    revision,
                    &resource.id,
                    exact.clone(),
                )
            })
            .ok()?;
            Some(resource.id)
        }
        .await;
        if retained.is_none() {
            self.push_log(
                key,
                Some(container.generation),
                LogStream::System,
                "The exact Docker container and its unapproved mounts were retained, but its resource checkpoint could not be confirmed".into(),
            );
        }
        retained
    }

    fn publish_container_logs(
        &self,
        key: &InstanceKey,
        container: &ContainerRuntime,
        out: &[u8],
        err: &[u8],
    ) {
        let mut tails = container.tails.lock().unwrap();
        let environment = &container.settings.environment;
        publish_tail(
            self,
            key,
            container.generation,
            environment,
            LogStream::Stdout,
            &mut tails.stdout,
            out,
        );
        publish_tail(
            self,
            key,
            container.generation,
            environment,
            LogStream::Stderr,
            &mut tails.stderr,
            err,
        );
    }
}

fn exact_docker_resource(
    key: &InstanceKey,
    record: &ResourceRecord,
    backend_id: &str,
    docker: DurableDockerIdentity,
) -> ExactResource {
    ExactResource {
        backend_id: backend_id.into(),
        docker: Some(docker),
        network: None,
        volume: None,
        namespace: format!("handy-{}", key.lab_id()),
        lab_id: key.lab_id().into(),
        name: record.intended_name.clone(),
        kind: record.kind,
    }
}

fn record_docker_creation(
    records: &LabRecords,
    key: &InstanceKey,
    prepared: &PreparedImage,
    generation: Uuid,
) -> Result<ResourceRecord, LabError> {
    let kind = if prepared.is_compose() {
        ResourceKind::ComposeService
    } else {
        ResourceKind::DockerContainer
    };
    retry_manifest(records, key.lab_id(), |revision| {
        begin_creation(
            records,
            key.lab_id(),
            revision,
            kind,
            ResourceLifetime::Disposable,
            &generation.to_string(),
            None,
        )
    })
}

fn retry_manifest<T>(
    records: &LabRecords,
    lab_id: &str,
    mut edit: impl FnMut(u64) -> Result<T, LabError>,
) -> Result<T, LabError> {
    for _ in 0..4 {
        let revision = records.manifest(lab_id)?.revision;
        match edit(revision) {
            Err(LabError::ManifestConflict) => continue,
            result => return result,
        }
    }
    Err(LabError::ManifestConflict)
}

fn mark_docker_resource_removed(
    records: &LabRecords,
    lab_id: &str,
    id: &str,
) -> Result<(), LabError> {
    retry_manifest(records, lab_id, |revision| {
        records.mutate_manifest(lab_id, revision, |rows| {
            let row = rows.get_mut(id).ok_or(LabError::ManifestConflict)?;
            row.state = ResourceState::Removed;
            Ok(())
        })
    })
}

async fn watch_container(runtime: Weak<RuntimeManager>, key: InstanceKey, generation: Uuid) {
    loop {
        let Some(runtime) = runtime.upgrade() else {
            break;
        };
        let poll = {
            let state = runtime.state.lock().unwrap();
            let Some(container) = state
                .containers
                .get(&key)
                .filter(|container| container.generation == generation)
            else {
                break;
            };
            let Authority::Verified(claim) = &container.authority else {
                break;
            };
            #[cfg(test)]
            let paused = container.fixture_observation_paused;
            #[cfg(not(test))]
            let paused = false;
            (!paused && !state.releasing.contains(&key))
                .then(|| (container.settings.docker.clone(), claim.clone()))
        };
        if let Some((docker, claim)) = poll {
            let lifecycle = DockerLifecycle::new(&docker);
            let status = lifecycle.observe(&claim).await;
            let logs = if status.is_ok() {
                lifecycle.logs(&claim, 200).await.ok()
            } else {
                None
            };
            let disconnected_relay = {
                let mut state = runtime.state.lock().unwrap();
                if state.releasing.contains(&key) {
                    None
                } else {
                    let old = state
                        .entries
                        .get(&key)
                        .map(|entry| (entry.status, entry.exit_code));
                    let Some(container) = state
                        .containers
                        .get_mut(&key)
                        .filter(|container| container.generation == generation)
                    else {
                        break;
                    };
                    #[cfg(test)]
                    if container.fixture_observation_paused {
                        continue;
                    }
                    let relay_healthy = !container.settings.prepared.is_host_relay()
                        || container
                            .relay
                            .as_ref()
                            .is_some_and(|relay| relay.running());
                    let status = if relay_healthy {
                        status
                    } else {
                        Err(LifecycleError::LocalSettings(
                            DockerSettingsError::GatewayUnreachable,
                        ))
                    };
                    let relay = if matches!(status, Ok(DockerObservation::Running)) {
                        None
                    } else {
                        container.relay.clone()
                    };
                    container.verified = status.is_ok();
                    if let Some((out, err)) = logs {
                        runtime.publish_container_logs(&key, container, &out, &err);
                    }
                    let unverified = status.is_err();
                    let (observed, exit_code) = status
                        .map_or((ProcessStatus::Failed, None), |observation| {
                            docker_status(observation, container.settings.one_shot)
                        });
                    if old != Some((observed, exit_code)) {
                        runtime.set_status(&mut state, &key, Some(generation), observed, exit_code);
                        if unverified {
                            runtime.push_log(
                                &key,
                                Some(generation),
                                LogStream::System,
                                "Docker identity could not be verified; cleanup is retained".into(),
                            );
                        }
                    }
                    relay
                }
            };
            if let Some(relay) = disconnected_relay {
                relay.stop().await;
            }
        }
        drop(runtime);
        sleep(Duration::from_secs(1)).await;
    }
}

fn docker_status(observation: DockerObservation, one_shot: bool) -> (ProcessStatus, Option<i32>) {
    match observation {
        DockerObservation::Running => (ProcessStatus::Running, None),
        DockerObservation::Exited(0) => (ProcessStatus::Completed, Some(0)),
        DockerObservation::Exited(code) => (ProcessStatus::Failed, Some(code)),
        DockerObservation::NotRunning if one_shot => (ProcessStatus::Failed, None),
        DockerObservation::NotRunning => (ProcessStatus::Completed, None),
    }
}

fn publish_tail(
    runtime: &RuntimeManager,
    key: &InstanceKey,
    generation: Uuid,
    environment: &Environment,
    stream: LogStream,
    previous: &mut Vec<String>,
    bytes: &[u8],
) {
    // Only process complete Docker records. Redact before retaining the previous tail.
    let next: Vec<_> = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
        .map(|line| {
            if line.len() <= super::LINE_LIMIT_BYTES {
                environment.redact(String::from_utf8_lossy(line).trim_end_matches(['\r', '\n']))
            } else {
                "[oversized log line omitted]".into()
            }
        })
        .collect();
    let overlap = (0..=previous.len().min(next.len()))
        .rev()
        .find(|count| previous[previous.len() - *count..] == next[..*count])
        .unwrap_or(0);
    for line in &next[overlap..] {
        runtime.push_log(key, Some(generation), stream, line.clone());
    }
    *previous = next;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Changes;
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    #[test]
    fn overlapping_docker_tails_publish_only_new_redacted_complete_records() {
        let secret = OsString::from("fixture-private-value");
        let environment = Arc::new(
            Environment::from_values(BTreeMap::new())
                .with_additional_secrets(std::iter::once(&secret)),
        );
        let runtime = RuntimeManager::new(Arc::new(Changes::new()), environment.clone());
        let key = InstanceKey::default_for("docker-fixture");
        let generation = Uuid::new_v4();
        let mut previous = Vec::new();
        publish_tail(
            &runtime,
            &key,
            generation,
            &environment,
            LogStream::Stdout,
            &mut previous,
            b"2026-12-20T11:14:00Z fixture-private-value\n2026-12-20T11:14:01Z repeated\n",
        );
        publish_tail(
            &runtime,
            &key,
            generation,
            &environment,
            LogStream::Stdout,
            &mut previous,
            b"2026-12-20T11:14:01Z repeated\n2026-12-20T11:14:02Z repeated\nfixture-private-val",
        );
        let logs = runtime.log_snapshot();
        assert_eq!(logs.len(), 3);
        assert!(logs[0].text.ends_with("[redacted]"));
        assert!(logs[2].text.starts_with("2026-12-20T11:14:02Z"));
        let expected_generation = generation.to_string();
        assert!(logs
            .iter()
            .all(|log| log.generation_id.as_deref() == Some(expected_generation.as_str())));
        assert!(!logs
            .iter()
            .any(|log| log.text.contains("fixture-private-val")));
    }
}
