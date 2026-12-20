//! Route explicit lab cleanup to the backend that can revalidate its exact ID.
use super::lab_resources::{CleanupBackend, ExactResource, Observation, ResourceKind};
use super::private_directories::PrivateDirectoryBackend;
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::{DockerLifecycle, DurableDockerObservation};
use crate::execution_bindings::docker_network::{
    observe_bridge, remove_empty_bridge, NetworkError,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokio::runtime::Handle;

pub struct LabCleanupBackend<'a> {
    directories: PrivateDirectoryBackend<'a>,
    containers: BTreeMap<String, Arc<LocalDockerImages>>,
    networks: BTreeMap<String, Arc<LocalDockerImages>>,
    runtime: Handle,
}

impl<'a> LabCleanupBackend<'a> {
    pub fn new(
        profile: &'a Path,
        containers: BTreeMap<String, Arc<LocalDockerImages>>,
        networks: BTreeMap<String, Arc<LocalDockerImages>>,
        runtime: Handle,
    ) -> Self {
        Self {
            directories: PrivateDirectoryBackend::new(profile),
            containers,
            networks,
            runtime,
        }
    }
}

impl CleanupBackend for LabCleanupBackend<'_> {
    fn inspect(&mut self, reviewed: &ExactResource) -> Observation {
        if matches!(
            reviewed.kind,
            ResourceKind::FixtureDirectory | ResourceKind::TemporaryDirectory
        ) {
            return self.directories.inspect(reviewed);
        }
        if let Some(identity) = &reviewed.network {
            let Some(docker) = self.networks.get(&identity.daemon_id) else {
                return Observation::Unavailable;
            };
            return match self.runtime.block_on(observe_bridge(docker, identity)) {
                Ok(None) => Observation::Missing,
                Ok(Some((_, members))) if members.is_empty() => {
                    Observation::Exact(reviewed.clone())
                }
                Ok(Some(_)) => Observation::Occupied,
                Err(NetworkError::IdentityMismatch | NetworkError::InvalidIdentity) => {
                    Observation::Changed
                }
                Err(_) => Observation::Unavailable,
            };
        }
        let Some(identity) = reviewed.docker.as_ref() else {
            return Observation::Unavailable;
        };
        let Some(docker) = self.containers.get(&identity.instance_id) else {
            return Observation::Unavailable;
        };
        match self
            .runtime
            .block_on(DockerLifecycle::new(docker).observe_durable(&reviewed.backend_id, identity))
        {
            DurableDockerObservation::ExactRunning | DurableDockerObservation::ExactStopped => {
                Observation::Exact(reviewed.clone())
            }
            DurableDockerObservation::Missing => Observation::Missing,
            DurableDockerObservation::Changed => Observation::Changed,
            DurableDockerObservation::MountsUnverified => Observation::MountsUnverified,
            DurableDockerObservation::Unavailable => Observation::Unavailable,
        }
    }

    fn remove_exact(&mut self, reviewed: &ExactResource) -> Result<(), ()> {
        if matches!(
            reviewed.kind,
            ResourceKind::FixtureDirectory | ResourceKind::TemporaryDirectory
        ) {
            return self.directories.remove_exact(reviewed);
        }
        if let Some(identity) = &reviewed.network {
            let docker = self.networks.get(&identity.daemon_id).ok_or(())?;
            return self
                .runtime
                .block_on(remove_empty_bridge(docker, identity))
                .map_err(|_| ());
        }
        let identity = reviewed.docker.as_ref().ok_or(())?;
        let docker = self.containers.get(&identity.instance_id).ok_or(())?;
        self.runtime
            .block_on(DockerLifecycle::new(docker).cleanup_durable(&reviewed.backend_id, identity))
    }
}
