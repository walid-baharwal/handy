//! Route explicit lab cleanup to the backend that can revalidate its exact ID.
use super::lab_resources::{CleanupBackend, ExactResource, Observation, ResourceKind};
use super::private_directories::PrivateDirectoryBackend;
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::{DockerLifecycle, DurableDockerObservation};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokio::runtime::Handle;

pub struct LabCleanupBackend<'a> {
    directories: PrivateDirectoryBackend<'a>,
    containers: BTreeMap<String, Arc<LocalDockerImages>>,
    runtime: Handle,
}

impl<'a> LabCleanupBackend<'a> {
    pub fn new(
        profile: &'a Path,
        containers: BTreeMap<String, Arc<LocalDockerImages>>,
        runtime: Handle,
    ) -> Self {
        Self {
            directories: PrivateDirectoryBackend::new(profile),
            containers,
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
        let identity = reviewed.docker.as_ref().ok_or(())?;
        let docker = self.containers.get(&identity.instance_id).ok_or(())?;
        self.runtime
            .block_on(DockerLifecycle::new(docker).cleanup_durable(&reviewed.backend_id, identity))
    }
}
