use super::*;
use crate::resource_policy::{
    self, GpuRequest, ResourceApplyRequest, ResourceBudget, ResourceLimits, ResourcePolicy,
    ResourcePolicyApplied, ResourcePolicyPreview, ResourcePreviewRequest, ResourceReserve,
    SavedApply, MAX_CHANGES,
};
use crate::resource_telemetry::HostSample;
use serde::Serialize;

pub(super) struct PendingResourcePolicy {
    preview: ResourcePolicyPreview,
    actor: String,
    expires: Instant,
    next: ResourcePolicy,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceServicePolicy {
    service_id: String,
    source: &'static str,
    request: ResourceBudget,
    limits: Option<ResourceLimits>,
    applied_limits: Option<ResourceLimits>,
    limit_state: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcePolicyView {
    session_id: String,
    lab_id: String,
    config_revision: u64,
    policy_revision: u64,
    reserve: ResourceReserve,
    services: Vec<ResourceServicePolicy>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceStatus {
    session_id: String,
    lab_id: String,
    policy_revision: u64,
    reserve: ResourceReserve,
    host: HostSample,
    dimensions: Vec<ResourceDimension>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDimension {
    dimension: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    total: Option<u64>,
    available: Option<u64>,
    reserve: Option<u64>,
    usable: Option<u64>,
    additional: Option<u64>,
    remaining: Option<u64>,
    shortfall: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceContributor {
    service_id: String,
    instance_id: String,
    action: &'static str,
    request: ResourceBudget,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceUsageView {
    session_id: String,
    lab_id: String,
    entries: Vec<crate::runtime::ManagedUsage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcePlan {
    session_id: String,
    lab_id: String,
    target: TargetRef,
    config_revision: u64,
    runtime_revision: u64,
    policy_revision: u64,
    sampled_at: u64,
    status: &'static str,
    dimensions: Vec<ResourceDimension>,
    contributors: Vec<ResourceContributor>,
    unresolved_service_ids: Vec<String>,
    optional_unknowns: Vec<String>,
    blocker: Option<AppError>,
}

impl HandyApplication {
    pub(super) fn reconcile_resource_policy(&self, data: &mut Data) -> Result<(), AppError> {
        if data.unconfirmed_resource_policy.is_some() {
            crate::store::sync_parent(&self.profile_directory.join("resources.v1.json"))
                .map_err(|_| durability_uncertain())?;
            data.resource_policy = data.unconfirmed_resource_policy.take().unwrap();
            self.changes.notify();
        }
        Ok(())
    }

    pub fn resource_policy(&self, lab_id: &str) -> Result<ResourcePolicyView, AppError> {
        let mut data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        self.reconcile_resource_policy(&mut data)?;
        let mut ids: Vec<_> = data.config.commands.keys().collect();
        ids.sort_unstable();
        let services = ids
            .into_iter()
            .map(|id| {
                let key = InstanceKey::new(lab_id, id);
                let (source, setting) = data.resource_policy.effective(&key);
                let entry = self.runtime.entry_instance(&key);
                let applied_limits = entry
                    .applied_limits
                    .map(|limits| ResourceLimits {
                        cpu_millis: limits.cpu_millicores,
                        memory_bytes: limits.memory_bytes,
                    })
                    .filter(ResourceLimits::configured);
                let supported = supports_limits(&data, id);
                let limit_state = if setting.limits.is_some() && !supported {
                    "unsupported"
                } else if entry.managed && supported && setting.limits != applied_limits {
                    "restartRequired"
                } else if applied_limits.is_some() {
                    "applied"
                } else if setting.limits.is_some() {
                    "requested"
                } else {
                    "advisory"
                };
                ResourceServicePolicy {
                    service_id: id.clone(),
                    source,
                    request: setting.request,
                    limits: setting.limits,
                    applied_limits,
                    limit_state,
                }
            })
            .collect();
        Ok(ResourcePolicyView {
            session_id: self.changes.session_id.clone(),
            lab_id: lab_id.into(),
            config_revision: data.config_revision,
            policy_revision: data.resource_policy.revision,
            reserve: data.resource_policy.reserve,
            services,
        })
    }

    pub fn preview_resource_policy(
        &self,
        request: ResourcePreviewRequest,
        actor: Actor,
    ) -> Result<ResourcePolicyPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        data.require_known_lab(&request.lab_id)?;
        self.reconcile_definition_commit(&mut data)?;
        self.reconcile_resource_policy(&mut data)?;
        check_revisions(
            &data,
            request.expected_config_revision,
            request.expected_policy_revision,
        )?;
        if request.changes.len() > MAX_CHANGES
            || (request.changes.is_empty() && request.reserve.is_none())
        {
            return Err(resource_policy::invalid(
                "Submit a reserve or a batch of up to 256 settings",
            ));
        }
        let mut next = data.resource_policy.clone();
        let before = next.reserve;
        if let Some(reserve) = request.reserve {
            if !reserve.valid() {
                return Err(resource_policy::invalid(
                    "CPU and memory reserves must be between zero and 100 percent",
                ));
            }
            next.reserve = reserve;
        }
        let mut seen = BTreeSet::new();
        let mut changes = Vec::with_capacity(request.changes.len());
        for change in &request.changes {
            if !seen.insert((&change.service_id, change.scope)) {
                return Err(resource_policy::invalid(
                    "A service and scope can appear only once in a batch",
                ));
            }
            if !data.config.commands.contains_key(&change.service_id) {
                return Err(AppError::new(
                    "TARGET_NOT_FOUND",
                    "Unknown service definition",
                ));
            }
            if change
                .limits
                .as_ref()
                .is_some_and(ResourceLimits::configured)
                && !supports_limits(&data, &change.service_id)
            {
                return Err(limits_unsupported());
            }
            changes.push(next.change(&request.lab_id, change)?);
        }
        let now = Instant::now();
        data.resource_previews
            .retain(|_, preview| preview.expires > now);
        if data.resource_previews.len() >= 32 {
            return Err(AppError::new(
                "PREVIEW_CAPACITY",
                "Too many resource policy previews are open",
            ));
        }
        let preview = ResourcePolicyPreview {
            preview_id: Uuid::new_v4().to_string(),
            session_id: self.changes.session_id.clone(),
            lab_id: request.lab_id,
            config_revision: data.config_revision,
            policy_revision: data.resource_policy.revision,
            changes,
            reserve_before: before,
            reserve_after: next.reserve,
        };
        data.resource_previews.insert(
            preview.preview_id.clone(),
            PendingResourcePolicy {
                preview: preview.clone(),
                actor: actor.kind,
                expires: now + std::time::Duration::from_secs(300),
                next,
            },
        );
        Ok(preview)
    }

    pub fn apply_resource_policy(
        &self,
        mut request: ResourceApplyRequest,
        actor: Actor,
    ) -> Result<ResourcePolicyApplied, AppError> {
        request.preview_id = normalize_uuid(
            &request.preview_id,
            "INVALID_PREVIEW_ID",
            "previewId must be a UUID",
        )?;
        request.request_id = normalize_uuid(
            &request.request_id,
            "INVALID_REQUEST_ID",
            "requestId must be a UUID",
        )?;
        request.expected_session_id = normalize_uuid(
            &request.expected_session_id,
            "INVALID_SESSION_ID",
            "expectedSessionId must be a UUID",
        )?;
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.reconcile_resource_policy(&mut data)?;
        if let Some(previous) = data.resource_policy.receipts.get(&request.request_id) {
            if previous.intent == request && previous.scope == actor.kind {
                return Ok(previous.result.clone());
            }
            return Err(AppError::new(
                "IDEMPOTENCY_CONFLICT",
                "This request key already identifies a resource policy change",
            ));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Review the resource policy in the current session",
            ));
        }
        check_revisions(
            &data,
            request.expected_config_revision,
            request.expected_policy_revision,
        )?;
        if data.closing || data.operations.values().any(Data::active_operation) {
            return Err(AppError::new(
                "OPERATION_IN_PROGRESS",
                "Wait for pending operations before changing resource policy",
            ));
        }
        let preview = data
            .resource_previews
            .get(&request.preview_id)
            .filter(|item| item.expires > Instant::now() && item.actor == actor.kind)
            .ok_or_else(|| AppError::new("PREVIEW_EXPIRED", "Review the resource policy again"))?;
        check_revisions(
            &data,
            preview.preview.config_revision,
            preview.preview.policy_revision,
        )?;
        data.require_known_lab(&preview.preview.lab_id)?;
        let mut next = preview.next.clone();
        next.revision = next
            .revision
            .checked_add(1)
            .ok_or_else(|| resource_policy::invalid("The policy revision is exhausted"))?;
        let result = ResourcePolicyApplied {
            request_id: request.request_id.clone(),
            preview_id: request.preview_id.clone(),
            session_id: self.changes.session_id.clone(),
            lab_id: preview.preview.lab_id.clone(),
            config_revision: data.config_revision,
            policy_revision: next.revision,
        };
        next.receipts.insert(
            request.request_id.clone(),
            SavedApply {
                intent: request,
                scope: actor.kind,
                result: result.clone(),
            },
        );
        match next.save(&self.profile_directory) {
            Ok(()) => data.resource_policy = next,
            Err(error) if error.replaced => {
                data.unconfirmed_resource_policy = Some(next);
                return Err(durability_uncertain());
            }
            Err(_) => {
                return Err(AppError::new(
                    "RESOURCE_POLICY_WRITE_FAILED",
                    "The resource policy could not be saved",
                ))
            }
        }
        data.resource_previews.remove(&result.preview_id);
        self.changes.notify();
        Ok(result)
    }

    pub(super) fn resource_launch_limits(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<Option<ResourceLimits>, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_resource_policy(&mut data)?;
        let limits = data
            .resource_policy
            .effective(&InstanceKey::new(lab_id, service_id))
            .1
            .limits;
        if limits.is_some() && !supports_limits(&data, service_id) {
            return Err(limits_unsupported());
        }
        Ok(limits)
    }

    pub async fn resource_status(&self, lab_id: &str) -> Result<ResourceStatus, AppError> {
        let host = self.resource_sampler.sample().await;
        let (policy_revision, reserve) = {
            let mut data = self.data.lock().unwrap();
            data.require_known_lab(lab_id)?;
            self.reconcile_resource_policy(&mut data)?;
            (data.resource_policy.revision, data.resource_policy.reserve)
        };
        let mut dimensions = host_dimensions(&host, reserve, Some(0), Some(0), Some(0));
        dimensions.push(dimension(
            "swap",
            None,
            host.swap_total.value,
            host.swap_available.value,
            Some(0),
            Some(0),
        ));
        for gpu in &host.gpus {
            dimensions.push(dimension(
                "vram",
                Some(gpu.device_id.clone()),
                None,
                gpu.vram_available.value,
                Some(0),
                Some(0),
            ));
        }
        Ok(ResourceStatus {
            session_id: self.changes.session_id.clone(),
            lab_id: lab_id.into(),
            policy_revision,
            reserve,
            host,
            dimensions,
        })
    }

    pub async fn resource_usage(&self, lab_id: &str) -> Result<ResourceUsageView, AppError> {
        self.data.lock().unwrap().require_known_lab(lab_id)?;
        Ok(ResourceUsageView {
            session_id: self.changes.session_id.clone(),
            lab_id: lab_id.into(),
            entries: self.runtime.sample_usage(lab_id).await,
        })
    }

    pub async fn resource_storage(
        &self,
        lab_id: &str,
        engine_service_id: Option<&str>,
    ) -> Result<crate::resource_storage::StorageInventory, AppError> {
        let binding = {
            let data = self.data.lock().unwrap();
            data.require_known_lab(lab_id)?;
            engine_service_id
                .map(|service| {
                    data.definitions
                        .local
                        .containers
                        .get(service)
                        .cloned()
                        .ok_or_else(|| {
                            AppError::new(
                                "TARGET_NOT_FOUND",
                                "Choose a service with an approved local Docker engine",
                            )
                        })
                })
                .transpose()?
        };
        let directory = self.profile_directory.clone();
        let mut inventory =
            tokio::task::spawn_blocking(move || crate::resource_storage::inventory(&directory))
                .await
                .map_err(|_| {
                    AppError::new(
                        "RESOURCE_STORAGE_UNAVAILABLE",
                        "Storage inventory could not be read",
                    )
                })?;
        if let Some(binding) = binding {
            match self.local_container_engine(&binding).await {
                Ok(engine) => inventory.inspect_engine(&engine).await,
                Err(_) => inventory.engine_scope = Some("approvedLocalDaemon"),
            }
        }
        Ok(inventory)
    }

    pub async fn resource_plan(
        &self,
        lab_id: &str,
        target: &TargetRef,
    ) -> Result<ResourcePlan, AppError> {
        use super::readiness_application::AcquisitionAction;
        let host = self.resource_sampler.sample().await;
        let mut data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        self.reconcile_resource_policy(&mut data)?;
        let mut result = ResourcePlan {
            session_id: self.changes.session_id.clone(),
            lab_id: lab_id.into(),
            target: target.clone(),
            config_revision: data.config_revision,
            runtime_revision: self.changes.current().revision,
            policy_revision: data.resource_policy.revision,
            sampled_at: host.sampled_at,
            status: "unknown",
            dimensions: Vec::new(),
            contributors: Vec::new(),
            unresolved_service_ids: Vec::new(),
            optional_unknowns: Vec::new(),
            blocker: None,
        };
        let reserve = data.resource_policy.reserve;
        let plan = match self.launch_plan_details(&data, target, lab_id) {
            Ok(plan) => plan,
            Err(mut error) => {
                if error.code == "DEPENDENCY_GRAPH_INVALID" {
                    error.message =
                        "The nominated resource plan did not pass dependency preflight".into();
                }
                result.blocker = Some(error);
                result.dimensions = host_dimensions(&host, reserve, None, None, None);
                return Ok(result);
            }
        };
        result.runtime_revision = plan.runtime_revision;
        let mut cpu = 0u64;
        let mut memory = 0u64;
        let mut disk = 0u64;
        let mut gpu = BTreeMap::<String, u64>::new();
        let mut disk_unknown = false;
        for item in plan.acquisitions {
            let key = InstanceKey::new(lab_id, &item.service_id);
            let (_, setting) = data.resource_policy.effective(&key);
            let request = match item.action {
                AcquisitionAction::ObserveRemote => zero_budget(),
                _ => setting.request,
            };
            let action = match item.action {
                AcquisitionAction::Launch => {
                    cpu = add(cpu, request.cpu_millis)?;
                    memory = add(memory, request.memory_bytes)?;
                    if let Some(bytes) = request.disk_bytes {
                        disk = add(disk, bytes)?;
                    } else {
                        disk_unknown = true;
                    }
                    if let Some(GpuRequest {
                        device_id,
                        vram_bytes,
                    }) = &request.gpu
                    {
                        let demand = gpu.entry(device_id.clone()).or_default();
                        *demand = add(*demand, *vram_bytes)?;
                    }
                    "launch"
                }
                AcquisitionAction::CheckExisting if item.current.is_some() => "existing",
                AcquisitionAction::CheckExisting
                | AcquisitionAction::CheckStatus
                | AcquisitionAction::WaitForAdmission
                | AcquisitionAction::CleanupRequired => {
                    result.unresolved_service_ids.push(item.service_id.clone());
                    "unresolved"
                }
                AcquisitionAction::ObserveRemote => "observeRemote",
            };
            result.contributors.push(ResourceContributor {
                service_id: item.service_id,
                instance_id: item.instance_id,
                action,
                request,
            });
        }
        if disk_unknown {
            result.optional_unknowns.push("additionalDisk".into());
        }
        result.dimensions = host_dimensions(&host, reserve, Some(cpu), Some(memory), Some(disk));
        for (id, additional) in gpu {
            let available = host
                .gpus
                .iter()
                .find(|device| device.device_id == id)
                .and_then(|device| device.vram_available.value);
            result.dimensions.push(dimension(
                "vram",
                Some(id),
                None,
                available,
                Some(0),
                Some(additional),
            ));
        }
        result.contributors.sort_by(|left, right| {
            (right.action == "launch")
                .cmp(&(left.action == "launch"))
                .then_with(|| right.request.memory_bytes.cmp(&left.request.memory_bytes))
                .then_with(|| left.service_id.cmp(&right.service_id))
        });
        let insufficient = result
            .dimensions
            .iter()
            .any(|item| item.shortfall.is_some_and(|value| value > 0));
        let unknown = !result.unresolved_service_ids.is_empty()
            || result.dimensions.iter().any(|item| {
                item.additional.is_some_and(|value| value > 0) && item.usable.is_none()
            });
        result.status = if insufficient {
            "insufficient"
        } else if unknown {
            "unknown"
        } else {
            "fits"
        };
        Ok(result)
    }
}

pub(super) fn validate_launch_limits(
    data: &Data,
    lab: &str,
    service: &str,
) -> Result<(), AppError> {
    let (_, settings) = data
        .resource_policy
        .effective(&InstanceKey::new(lab, service));
    if settings.limits.is_some() && !supports_limits(data, service) {
        return Err(limits_unsupported());
    }
    Ok(())
}

fn supports_limits(data: &Data, service: &str) -> bool {
    data.definitions.local.containers.contains_key(service)
        && !data
            .definitions
            .definitions
            .readiness
            .get(service)
            .is_some_and(|policy| {
                matches!(
                    &policy.probe,
                    Some(crate::dependency_graph::ReadinessProbe::Remote { .. })
                )
            })
}

fn limits_unsupported() -> AppError {
    AppError::new(
        "RESOURCE_LIMIT_UNSUPPORTED",
        "Explicit CPU and memory limits require a managed Docker service",
    )
}

fn durability_uncertain() -> AppError {
    AppError::new(
        "RESOURCE_POLICY_DURABILITY_UNCERTAIN",
        "Could not confirm the resource policy on disk. Retry with the same request ID.",
    )
}

fn check_revisions(data: &Data, config: u64, policy: u64) -> Result<(), AppError> {
    if data.config_revision != config {
        return Err(AppError::new(
            "CONFIG_CONFLICT",
            "Definitions changed. Refresh the resource policy preview.",
        ));
    }
    if data.resource_policy.revision != policy {
        return Err(AppError::new(
            "RESOURCE_POLICY_CONFLICT",
            "Resource policy changed. Create a fresh preview.",
        ));
    }
    Ok(())
}

fn add(current: u64, additional: u64) -> Result<u64, AppError> {
    current
        .checked_add(additional)
        .ok_or_else(|| resource_policy::invalid("The combined resource request is too large"))
}

fn zero_budget() -> ResourceBudget {
    ResourceBudget {
        cpu_millis: 0,
        memory_bytes: 0,
        disk_bytes: Some(0),
        gpu: None,
    }
}

fn percent(total: Option<u64>, percent: u8) -> Option<u64> {
    if percent == 0 {
        return Some(0);
    }
    total.map(|value| ((u128::from(value) * u128::from(percent)) / 100) as u64)
}

fn dimension(
    name: &'static str,
    device_id: Option<String>,
    total: Option<u64>,
    available: Option<u64>,
    reserve: Option<u64>,
    additional: Option<u64>,
) -> ResourceDimension {
    let usable = available
        .zip(reserve)
        .map(|(available, reserve)| available.saturating_sub(reserve));
    let remaining = usable
        .zip(additional)
        .and_then(|(usable, requested)| usable.checked_sub(requested));
    let shortfall = usable
        .zip(additional)
        .and_then(|(usable, requested)| requested.checked_sub(usable))
        .filter(|bytes| *bytes != 0);
    ResourceDimension {
        dimension: name,
        device_id,
        total,
        available,
        reserve,
        usable,
        additional,
        remaining,
        shortfall,
    }
}

fn host_dimensions(
    host: &HostSample,
    reserve: ResourceReserve,
    cpu: Option<u64>,
    memory: Option<u64>,
    disk: Option<u64>,
) -> Vec<ResourceDimension> {
    vec![
        dimension(
            "cpu",
            None,
            host.cpu_total.value,
            host.cpu_available.value,
            percent(host.cpu_total.value, reserve.cpu_percent),
            cpu,
        ),
        dimension(
            "memory",
            None,
            host.memory_total.value,
            host.memory_available.value,
            percent(host.memory_total.value, reserve.memory_percent),
            memory,
        ),
        dimension(
            "disk",
            None,
            host.disk_total.value,
            host.disk_available.value,
            Some(reserve.disk_bytes),
            disk,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_policy_preview_cannot_overwrite_and_exact_apply_survives_reopen() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let config_revision = app.snapshot().config_revision;
        let preview = |percent| {
            app.preview_resource_policy(
                ResourcePreviewRequest {
                    lab_id: DEFAULT_LAB_ID.into(),
                    expected_config_revision: config_revision,
                    expected_policy_revision: 1,
                    changes: Vec::new(),
                    reserve: Some(ResourceReserve {
                        cpu_percent: percent,
                        ..ResourceReserve::default()
                    }),
                },
                Actor::desktop(),
            )
            .unwrap()
        };
        let first = preview(20);
        let stale = preview(30);
        let request_for = |preview: ResourcePolicyPreview| ResourceApplyRequest {
            preview_id: preview.preview_id,
            expected_session_id: preview.session_id,
            expected_config_revision: preview.config_revision,
            expected_policy_revision: preview.policy_revision,
            request_id: Uuid::new_v4().to_string(),
        };
        let request = request_for(first);
        let applied = app
            .apply_resource_policy(request.clone(), Actor::desktop())
            .unwrap();
        let rejected = app
            .apply_resource_policy(request_for(stale), Actor::desktop())
            .unwrap_err();
        assert_eq!(rejected.code, "RESOURCE_POLICY_CONFLICT");
        assert_eq!(
            app.resource_policy(DEFAULT_LAB_ID)
                .unwrap()
                .reserve
                .cpu_percent,
            20
        );
        app.shutdown().await;
        drop(app);
        let reopened = HandyApplication::open(directory.clone()).unwrap();
        assert_eq!(
            reopened
                .apply_resource_policy(request, Actor::desktop())
                .unwrap(),
            applied
        );
        crate::core_tests::close_profile(reopened, &directory).await;
    }

    #[test]
    fn reserve_and_estimate_keep_zero_unknown_and_shortfall_distinct() {
        let gib = 1024 * 1024 * 1024;
        let estimate = dimension(
            "memory",
            None,
            Some(16 * gib),
            Some(6 * gib),
            Some(2 * gib),
            Some(3 * gib / 2),
        );
        assert_eq!(estimate.remaining, Some(5 * gib / 2));
        let shortage = dimension(
            "memory",
            None,
            Some(16 * gib),
            Some(0),
            Some(2 * gib),
            Some(gib),
        );
        assert_eq!(shortage.usable, Some(0));
        assert_eq!(shortage.shortfall, Some(gib));
        let unknown = dimension(
            "memory",
            None,
            Some(16 * gib),
            None,
            Some(2 * gib),
            Some(gib),
        );
        assert_eq!(unknown.usable, None);
        assert_eq!(unknown.shortfall, None);
    }
}
