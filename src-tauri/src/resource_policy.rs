use crate::application::AppError;
use crate::instance::InstanceKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

const VERSION: u32 = 1;
const MAX_POLICY_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_CHANGES: usize = 256;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceLimits {
    pub cpu_millis: Option<u64>,
    pub memory_bytes: Option<u64>,
}

impl ResourceLimits {
    pub(crate) fn configured(&self) -> bool {
        self.cpu_millis.is_some() || self.memory_bytes.is_some()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GpuRequest {
    pub device_id: String,
    pub vram_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceBudget {
    pub cpu_millis: u64,
    pub memory_bytes: u64,
    pub disk_bytes: Option<u64>,
    pub gpu: Option<GpuRequest>,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self {
            cpu_millis: 500,
            memory_bytes: 512 * 1024 * 1024,
            disk_bytes: None,
            gpu: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceReserve {
    pub cpu_percent: u8,
    pub memory_percent: u8,
    pub disk_bytes: u64,
}

impl Default for ResourceReserve {
    fn default() -> Self {
        Self {
            cpu_percent: 10,
            memory_percent: 15,
            disk_bytes: 0,
        }
    }
}

impl ResourceReserve {
    pub(crate) fn valid(self) -> bool {
        self.cpu_percent <= 100 && self.memory_percent <= 100
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceScope {
    Service,
    Lab,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePolicyChange {
    pub service_id: String,
    pub scope: ResourceScope,
    pub request: Option<ResourceBudget>,
    pub limits: Option<ResourceLimits>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePreviewRequest {
    pub lab_id: String,
    pub expected_config_revision: u64,
    pub expected_policy_revision: u64,
    pub changes: Vec<ResourcePolicyChange>,
    pub reserve: Option<ResourceReserve>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceApplyRequest {
    pub preview_id: String,
    pub expected_session_id: String,
    pub expected_config_revision: u64,
    pub expected_policy_revision: u64,
    pub request_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceSetting {
    pub request: ResourceBudget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ResourceLimits>,
}

impl ResourceSetting {
    fn valid(&self) -> bool {
        let request = &self.request;
        const MAX_BUDGET: u64 = i64::MAX as u64;
        const MAX_CPU_MILLIS: u64 = MAX_BUDGET / 1_000_000;
        request.cpu_millis <= MAX_CPU_MILLIS
            && request.memory_bytes <= MAX_BUDGET
            && request.disk_bytes.is_none_or(|bytes| bytes <= MAX_BUDGET)
            && request.gpu.as_ref().is_none_or(|gpu| {
                !gpu.device_id.is_empty()
                    && gpu.device_id.len() <= 128
                    && crate::security::safe_routing_id(&gpu.device_id)
                    && gpu.vram_bytes > 0
                    && gpu.vram_bytes <= MAX_BUDGET
            })
            && self.limits.as_ref().is_none_or(|limits| {
                limits.cpu_millis.is_none_or(|value| {
                    value >= 10 && value >= request.cpu_millis && value <= MAX_CPU_MILLIS
                }) && limits.memory_bytes.is_none_or(|value| {
                    value >= 6 * 1024 * 1024 && value >= request.memory_bytes && value <= MAX_BUDGET
                })
            })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcePolicyDiff {
    pub service_id: String,
    pub scope: ResourceScope,
    pub before: Option<ResourceSetting>,
    pub after: Option<ResourceSetting>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcePolicyPreview {
    pub preview_id: String,
    pub session_id: String,
    pub lab_id: String,
    pub config_revision: u64,
    pub policy_revision: u64,
    pub changes: Vec<ResourcePolicyDiff>,
    pub reserve_before: ResourceReserve,
    pub reserve_after: ResourceReserve,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcePolicyApplied {
    pub request_id: String,
    pub preview_id: String,
    pub session_id: String,
    pub lab_id: String,
    pub config_revision: u64,
    pub policy_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SavedApply {
    pub intent: ResourceApplyRequest,
    pub scope: String,
    pub result: ResourcePolicyApplied,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePolicy {
    version: u32,
    pub(crate) revision: u64,
    pub(crate) reserve: ResourceReserve,
    services: BTreeMap<String, ResourceSetting>,
    labs: BTreeMap<String, ResourceSetting>,
    pub(crate) receipts: BTreeMap<String, SavedApply>,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            version: VERSION,
            revision: 1,
            reserve: ResourceReserve::default(),
            services: BTreeMap::new(),
            labs: BTreeMap::new(),
            receipts: BTreeMap::new(),
        }
    }
}

impl ResourcePolicy {
    pub(crate) fn load(profile: &Path) -> Result<Self, String> {
        let file = match std::fs::File::open(profile.join("resources.v1.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(_) => return Err("Resource policy could not be opened".into()),
        };
        let mut payload = Vec::new();
        file.take(MAX_POLICY_BYTES + 1)
            .read_to_end(&mut payload)
            .map_err(|_| "Resource policy could not be read")?;
        if payload.len() as u64 > MAX_POLICY_BYTES {
            return Err("Resource policy exceeds its supported size".into());
        }
        let policy: Self =
            serde_json::from_slice(&payload).map_err(|_| "Resource policy is invalid")?;
        if policy.version != VERSION
            || policy.revision == 0
            || !policy.reserve.valid()
            || !policy
                .services
                .values()
                .chain(policy.labs.values())
                .all(ResourceSetting::valid)
        {
            return Err("Resource policy has unsupported values".into());
        }
        Ok(policy)
    }

    pub(crate) fn save(&self, profile: &Path) -> Result<(), crate::store::PrivateWriteError> {
        if serde_json::to_vec_pretty(self)
            .map_or(true, |payload| payload.len() as u64 > MAX_POLICY_BYTES)
        {
            return Err(crate::store::PrivateWriteError {
                message: "Resource policy exceeds its supported size".into(),
                replaced: false,
            });
        }
        crate::store::replace_private_json(&profile.join("resources.v1.json"), self)
    }

    pub(crate) fn has_limits(&self) -> bool {
        self.services
            .values()
            .chain(self.labs.values())
            .any(|setting| setting.limits.is_some())
    }

    pub(crate) fn effective(&self, key: &InstanceKey) -> (&'static str, ResourceSetting) {
        if let Some(value) = self.labs.get(&key.encoded()) {
            ("lab", value.clone())
        } else if let Some(value) = self.services.get(key.command_id()) {
            ("service", value.clone())
        } else {
            (
                "balanced",
                ResourceSetting {
                    request: ResourceBudget::default(),
                    limits: None,
                },
            )
        }
    }

    pub(crate) fn change(
        &mut self,
        lab: &str,
        change: &ResourcePolicyChange,
    ) -> Result<ResourcePolicyDiff, AppError> {
        let after = match (&change.request, &change.limits) {
            (None, Some(_)) => return Err(invalid("A limit requires an explicit request")),
            (None, None) => None,
            (Some(request), limits) => {
                let setting = ResourceSetting {
                    request: request.clone(),
                    limits: limits.clone().filter(ResourceLimits::configured),
                };
                if !setting.valid() {
                    return Err(invalid("Requests and limits must be in range and each limit must cover its request"));
                }
                Some(setting)
            }
        };
        let (table, id) = match change.scope {
            ResourceScope::Service => (&mut self.services, change.service_id.clone()),
            ResourceScope::Lab => (
                &mut self.labs,
                InstanceKey::new(lab, &change.service_id).encoded(),
            ),
        };
        let before = match &after {
            Some(setting) => table.insert(id, setting.clone()),
            None => table.remove(&id),
        };
        Ok(ResourcePolicyDiff {
            service_id: change.service_id.clone(),
            scope: change.scope,
            before,
            after,
        })
    }
}

pub(crate) fn invalid(message: &str) -> AppError {
    AppError::new("RESOURCE_POLICY_INVALID", message)
}
