//! Read-only startup observations, never runtime authority. A launch is held
//! until reviewed cleanup confirms that the old claim was removed or is absent.
use super::*;
use crate::execution_bindings::docker_lifecycle::{DockerLifecycle, DurableDockerObservation};
use crate::lab_isolation::lab_resources::{
    container_slot, LabManifest, ResourceKind, ResourceState,
};
use lab_application::lab_error;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryReview {
    resource_id: String,
    service_id: Option<String>,
    observation: &'static str,
    next_step: &'static str,
}

#[derive(Default)]
pub(super) struct Recovery {
    // lab -> immutable resource ID -> latest startup finding.
    labs: BTreeMap<String, BTreeMap<String, RecoveryReview>>,
    announced: BTreeSet<String>,
}

impl Recovery {
    pub(super) fn startup_notice(&mut self, lab_id: &str) -> Option<String> {
        if self.labs.get(lab_id).is_none_or(BTreeMap::is_empty)
            || !self.announced.insert(lab_id.to_owned())
        {
            return None;
        }
        Some("An earlier run needs review. Open Run environments → Inspect resources before restarting affected services.".into())
    }

    pub(super) fn check_start(
        &self,
        records: &LabRecords,
        lab_id: &str,
        ids: &[String],
    ) -> Result<(), AppError> {
        if !self.labs.contains_key(lab_id) {
            return Ok(());
        }
        let manifest = records.manifest(lab_id).map_err(lab_error)?;
        if self.pending(&manifest).any(|row| {
            if let Some(id) = &row.service_id {
                return ids.contains(id);
            }
            // A deleted service can no longer be resolved against the startup
            // catalog. Its slot still identifies the same service if restored.
            // Legacy or malformed records without a scoped slot stay protected.
            let slot = manifest
                .resources
                .get(&row.resource_id)
                .and_then(|resource| resource.logical_slot.as_deref())
                .filter(|slot| {
                    slot.strip_prefix("container-").is_some_and(|digest| {
                        digest.len() == 64
                            && digest
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
                });
            slot.is_none_or(|slot| {
                ids.iter()
                    .any(|id| container_slot(&InstanceKey::new(lab_id, id)) == slot)
            })
        }) {
            return Err(AppError::new(
                "RECOVERY_REQUIRED",
                "An earlier run needs review. Open Run environments → Inspect resources or use handy labs inspect --lab LAB_ID --resources --json.",
            ));
        }
        Ok(())
    }

    fn pending<'a>(
        &'a self,
        manifest: &'a LabManifest,
    ) -> impl Iterator<Item = &'a RecoveryReview> {
        self.labs
            .get(&manifest.lab_id)
            .into_iter()
            .flat_map(|rows| rows.values())
            .filter(|finding| {
                finding.observation == "processUnknown"
                    || manifest
                        .resources
                        .get(&finding.resource_id)
                        .is_some_and(|row| row.state != ResourceState::Removed)
            })
    }
}

impl HandyApplication {
    pub(super) fn startup_recovery(self: &Arc<Self>) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        let unavailable = |_| "Cannot read the lab recovery records".to_owned();
        let mut probes = Vec::new();
        for lab in data.lab_records.list().map_err(unavailable)? {
            let id = &lab.lab_id;
            let manifest = data.lab_records.manifest(id).map_err(unavailable)?;
            for (service, generation) in
                data.lab_records.process_intents(id).map_err(unavailable)?
            {
                let review = RecoveryReview {
                    service_id: Some(service),
                    resource_id: generation.clone(),
                    observation: "processUnknown",
                    next_step:
                        "Check the host. Confirm in Handy only after the process has stopped.",
                };
                data.recovery
                    .labs
                    .entry(id.clone())
                    .or_default()
                    .insert(generation, review);
            }
            for row in manifest.resources.values() {
                if !matches!(
                    row.kind,
                    ResourceKind::DockerContainer | ResourceKind::ComposeService
                ) || row.state == ResourceState::Removed
                {
                    continue;
                }
                let exact = match &row.state {
                    ResourceState::Owned { identity }
                    | ResourceState::Retained {
                        identity: Some(identity),
                        ..
                    } => Some(identity),
                    _ => None,
                };
                let docker = exact.and_then(|identity| identity.docker.as_ref());
                let service = docker
                    .and_then(|identity| parse_instance_id(&identity.instance_id).ok())
                    .filter(|key| key.lab_id() == id)
                    .map(|key| key.command_id().to_owned())
                    .or_else(|| {
                        row.logical_slot.as_ref().and_then(|slot| {
                            data.config
                                .commands
                                .values()
                                .find(|cmd| &container_slot(&InstanceKey::new(id, &cmd.id)) == slot)
                                .map(|cmd| cmd.id.clone())
                        })
                    });
                let binding = service
                    .as_ref()
                    .and_then(|service| data.definitions.local.containers.get(service));
                let (observation, next_step) = match (binding, exact, docker) {
                    (Some(binding), Some(target), Some(identity)) => {
                        probes.push((
                            id.clone(), row.id.clone(), binding.clone(),
                            target.backend_id.clone(), identity.clone(),
                        ));
                        ("checking", "Inspect again shortly.")
                    }
                    (_, _, Some(_)) => (
                        "unavailable",
                        "Restore the local Docker binding and reopen Handy.",
                    ),
                    _ => (
                        "unknownIdentity",
                        "Inspect Docker labels io.handy.instance and io.handy.generation. No confirmed ID. Use another lab to avoid a duplicate.",
                    ),
                };
                data.recovery.labs.entry(id.clone()).or_default().insert(
                    row.id.clone(),
                    RecoveryReview {
                        resource_id: row.id.clone(),
                        service_id: service,
                        observation,
                        next_step,
                    },
                );
            }
        }
        drop(data);
        if probes.is_empty() {
            return Ok(());
        }
        let owner = Arc::downgrade(self);
        tokio::spawn(async move {
            use DurableDockerObservation::*;
            for (lab, resource, binding, id, identity) in probes {
                let Some(app) = owner.upgrade() else { break };
                if app.data.lock().unwrap().closing {
                    break;
                }
                let observed = tokio::time::timeout(std::time::Duration::from_secs(12), async {
                    match app.local_container_engine(&binding).await {
                        Ok(engine) => {
                            DockerLifecycle::new(&engine)
                                .observe_durable(&id, &identity)
                                .await
                        }
                        Err(_) => Unavailable,
                    }
                })
                .await
                .unwrap_or(Unavailable);
                let mut data = app.data.lock().unwrap();
                let Some(review) = data
                    .recovery
                    .labs
                    .get_mut(&lab)
                    .and_then(|rows| rows.get_mut(&resource))
                else {
                    continue;
                };
                (review.observation, review.next_step) = match observed {
                    ExactRunning => (
                        "exactRunning",
                        "Still running. Preview cleanup to review stopping and removing it.",
                    ),
                    ExactStopped => (
                        "exactStopped",
                        "Stopped. Preview cleanup to review removal.",
                    ),
                    Missing => (
                        "missing",
                        "Absent. Preview cleanup to clear the old claim after verification.",
                    ),
                    Changed => (
                        "changed",
                        "Identity changed. Leave the container alone. Check the binding or use another lab.",
                    ),
                    MountsUnverified => (
                        "mountsUnverified",
                        "Mounts changed. Check the data in Docker before cleanup.",
                    ),
                    Unavailable => (
                        "unavailable",
                        "Check the local Docker connection and reopen Handy.",
                    ),
                };
                drop(data);
                app.changes.notify();
            }
        });
        Ok(())
    }

    pub(super) fn reviews(&self, data: &Data, manifest: &LabManifest) -> Vec<RecoveryReview> {
        data.recovery
            .pending(manifest)
            .cloned()
            .map(|mut review| {
                review.service_id = review.service_id.filter(|id| {
                    crate::security::safe_routing_id(id)
                        && self.runtime.environment.redact(id) == *id
                });
                review
            })
            .collect()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recovery_reviews(&self, manifest: &LabManifest) -> Vec<RecoveryReview> {
        self.reviews(&self.data.lock().unwrap(), manifest)
    }
}

impl HandyApplication {
    // Acknowledges an operator's independent verification. Never send a signal
    // or execute a stop command based on stale process data.
    pub(crate) fn confirm_process_stopped(
        &self,
        lab_id: &str,
        resource_id: &str,
        session: &str,
        revision: u64,
    ) -> Result<(), AppError> {
        if self.changes.session_id != session {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Refresh the recovery review.",
            ));
        }
        let mut data = self.data.lock().unwrap();
        let service = data
            .recovery
            .labs
            .get(lab_id)
            .and_then(|rows| rows.get(resource_id))
            .filter(|row| row.observation == "processUnknown")
            .and_then(|row| row.service_id.clone())
            .ok_or_else(|| {
                AppError::new("STALE_REVIEW", "This process review is no longer current.")
            })?;
        data.lab_records
            .end_process_reviewed(
                &InstanceKey::new(lab_id, &service),
                resource_id,
                Some(revision),
            )
            .map_err(lab_error)?;
        if let Some(rows) = data.recovery.labs.get_mut(lab_id) {
            rows.remove(resource_id);
        }
        self.changes.notify();
        Ok(())
    }
}
