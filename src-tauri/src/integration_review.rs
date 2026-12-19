use crate::application::AppError;
use crate::dependency_graph::{ExecutionGraph, PortClaim};
use crate::lab_isolation::lab_resources::{LabManifest, ResourceLifetime, ResourceState};
use crate::model::TargetRef;
use crate::runtime::{ProcessStatus, RuntimeEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ITEMS: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ComponentRole {
    Ui,
    Api,
    Worker,
    Gateway,
    Identity,
    Store,
}

const FULL_STACK: [ComponentRole; 6] = [
    ComponentRole::Ui,
    ComponentRole::Api,
    ComponentRole::Worker,
    ComponentRole::Gateway,
    ComponentRole::Identity,
    ComponentRole::Store,
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ArtifactVersion {
    Worktree { revision: String },
    Image { id: String },
}

impl ArtifactVersion {
    fn valid(&self) -> bool {
        let (digest, lengths): (&str, &[usize]) = match self {
            Self::Worktree { revision } => (revision, &[40, 64]),
            Self::Image { id } => (id.strip_prefix("sha256:").unwrap_or_default(), &[64]),
        };
        lengths.contains(&digest.len())
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceDimension {
    CpuMillis,
    MemoryBytes,
    SwapBytes,
    Pids,
}

const DIMENSIONS: [ResourceDimension; 4] = [
    ResourceDimension::CpuMillis,
    ResourceDimension::MemoryBytes,
    ResourceDimension::SwapBytes,
    ResourceDimension::Pids,
];

pub type ResourceBudget = BTreeMap<ResourceDimension, u64>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Capacity {
    Sufficient,
    Insufficient,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Claim {
    pub service_id: String,
    pub role: ComponentRole,
    pub version: ArtifactVersion,
    pub declared_contract: String,
    #[serde(default)]
    pub needs: BTreeMap<String, BTreeSet<String>>,
    pub demand: ResourceBudget,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AuxiliaryRole {
    Helper,
    Build,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Auxiliary {
    pub name: String,
    pub role: AuxiliaryRole,
    pub demand: ResourceBudget,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DatasetMode {
    Fresh {
        schema_revision: String,
    },
    Migrated {
        previous_resource_id: String,
        previous_schema_revision: String,
        migrated_schema_revision: String,
        previous_version: ArtifactVersion,
        rollback_receipt_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Dataset {
    pub resource_id: String,
    pub store_service_id: String,
    pub mode: DatasetMode,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sample {
    pub gateway_service_id: String,
    pub endpoint_id: String,
    pub test_identity: String,
    pub expected_effect: String,
    pub expected_refusal: u16,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamplePurpose {
    Baseline,
    Migrated,
    Rollback,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntegrationRequest {
    pub purpose: SamplePurpose,
    pub lab_id: String,
    pub target: TargetRef,
    pub components: Vec<Claim>,
    #[serde(default)]
    pub auxiliary: Vec<Auxiliary>,
    pub observed_headroom: ResourceBudget,
    pub datasets: Vec<Dataset>,
    #[serde(default)]
    pub networks: BTreeSet<String>,
    pub sample: Sample,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentEvidence {
    pub service_id: String,
    pub role: ComponentRole,
    pub expected: ArtifactVersion,
    pub declared_contract: String,
    pub instance_id: String,
    pub actual: Option<ArtifactVersion>,
    pub generation_id: Option<String>,
    pub status: ProcessStatus,
    pub health: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Blocker {
    MissingRole {
        role: ComponentRole,
    },
    MissingComponent {
        service_id: String,
    },
    VersionUnknown {
        service_id: String,
    },
    VersionMismatch {
        service_id: String,
    },
    NotRunning {
        service_id: String,
    },
    ContractMismatch {
        service_id: String,
        provider_service_id: String,
    },
    ResourceUnavailable {
        resource_id: String,
    },
    EndpointUnavailable {
        endpoint_id: String,
    },
    RollbackUnverified {
        receipt_id: String,
    },
    CapacityUnknown,
    CapacityInsufficient,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationReview {
    pub scenario: IntegrationRequest,
    pub inventory: Vec<ComponentEvidence>,
    pub ports: BTreeMap<String, Vec<PortClaim>>,
    pub total_demand: ResourceBudget,
    pub capacity: Capacity,
    pub blockers: Vec<Blocker>,
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn demand_valid(demand: &ResourceBudget) -> bool {
    DIMENSIONS.iter().all(|dimension| {
        demand
            .get(dimension)
            .is_some_and(|value| *value > 0 || *dimension == ResourceDimension::SwapBytes)
    })
}

fn invalid(message: &str) -> AppError {
    AppError::new("INVALID_INTEGRATION_SCENARIO", message)
}

impl IntegrationRequest {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        if serde_json::to_vec(self).map_or(true, |scenario| scenario.len() > 128 * 1024) {
            return Err(invalid("The scenario exceeds 128 KiB"));
        }
        let components: BTreeMap<_, _> = self
            .components
            .iter()
            .map(|component| (component.service_id.as_str(), component))
            .collect();
        let datasets: BTreeSet<_> = self
            .datasets
            .iter()
            .map(|dataset| dataset.resource_id.as_str())
            .collect();
        if components.is_empty()
            || components.len() != self.components.len()
            || components.len() > MAX_ITEMS
            || datasets.is_empty()
            || datasets.len() != self.datasets.len()
            || datasets.len() > MAX_ITEMS
            || self.auxiliary.len() > MAX_ITEMS
            || self.networks.len() > MAX_ITEMS
        {
            return Err(invalid(
                "Declare bounded and distinct components, datasets, networks and auxiliaries",
            ));
        }
        if self.components.iter().any(|item| {
            !label(&item.service_id)
                || !label(&item.declared_contract)
                || !item.version.valid()
                || !demand_valid(&item.demand)
                || item.needs.len() > MAX_ITEMS
                || item.needs.iter().any(|(provider, accepted)| {
                    provider == &item.service_id
                        || !components.contains_key(provider.as_str())
                        || accepted.is_empty()
                        || accepted.len() > 16
                        || accepted.iter().any(|value| !label(value))
                })
        }) || self
            .auxiliary
            .iter()
            .any(|item| !label(&item.name) || !demand_valid(&item.demand))
            || self.networks.iter().any(|name| !label(name))
        {
            return Err(invalid(
                "Each component and auxiliary needs exact declarations and a resource budget",
            ));
        }
        for dataset in &self.datasets {
            let valid_mode = match &dataset.mode {
                DatasetMode::Fresh { schema_revision } => label(schema_revision),
                DatasetMode::Migrated {
                    previous_resource_id,
                    previous_schema_revision,
                    migrated_schema_revision,
                    previous_version,
                    rollback_receipt_id,
                } => {
                    label(previous_resource_id)
                        && !datasets.contains(previous_resource_id.as_str())
                        && label(previous_schema_revision)
                        && label(migrated_schema_revision)
                        && previous_schema_revision != migrated_schema_revision
                        && previous_version.valid()
                        && uuid::Uuid::parse_str(rollback_receipt_id).is_ok()
                }
            };
            if !label(&dataset.resource_id)
                || !valid_mode
                || !components
                    .get(dataset.store_service_id.as_str())
                    .is_some_and(|item| item.role == ComponentRole::Store)
            {
                return Err(invalid("A dataset needs a declared store and a distinct retained predecessor if migrated"));
            }
        }
        if self.purpose == SamplePurpose::Migrated
            && !self
                .datasets
                .iter()
                .any(|dataset| matches!(dataset.mode, DatasetMode::Migrated { .. }))
        {
            return Err(invalid("A migrated check requires a migrated dataset"));
        }
        if !components
            .get(self.sample.gateway_service_id.as_str())
            .is_some_and(|item| item.role == ComponentRole::Gateway)
            || !label(&self.sample.test_identity)
            || !label(&self.sample.expected_effect)
            || uuid::Uuid::parse_str(&self.sample.endpoint_id).is_err()
            || !matches!(self.sample.expected_refusal, 401 | 403)
        {
            return Err(invalid("Choose a gateway, approved endpoint, test identity, expected effect and refusal status"));
        }
        Ok(())
    }
}

pub(crate) fn review(
    scenario: IntegrationRequest,
    graph: &ExecutionGraph,
    runtime: &[RuntimeEntry],
    manifest: &LabManifest,
    endpoint_available: bool,
    verified_rollbacks: &BTreeSet<String>,
) -> Result<IntegrationReview, AppError> {
    if runtime.len() != graph.nodes.len() || manifest.lab_id != scenario.lab_id {
        return Err(invalid(
            "Evidence does not describe this exact lab and graph",
        ));
    }
    let declarations: BTreeMap<_, _> = scenario
        .components
        .iter()
        .map(|item| (item.service_id.as_str(), item))
        .collect();
    if declarations.keys().any(|id| !graph.nodes.contains_key(*id)) {
        return Err(invalid(
            "A scenario component is outside the selected graph",
        ));
    }
    let roles: BTreeSet<_> = scenario.components.iter().map(|item| item.role).collect();
    let mut blockers: Vec<_> = FULL_STACK
        .into_iter()
        .filter(|role| !roles.contains(role))
        .map(|role| Blocker::MissingRole { role })
        .collect();
    let mut inventory = Vec::new();
    let mut ports = BTreeMap::new();
    for entry in runtime {
        let node = graph
            .nodes
            .get(&entry.command_id)
            .filter(|node| node.instance_id == entry.instance_id)
            .ok_or_else(|| invalid("Evidence includes an unrelated instance"))?;
        if !node.policy.ports.is_empty() {
            ports.insert(entry.command_id.clone(), node.policy.ports.clone());
        }
        let service_id = &entry.command_id;
        let Some(declared) = declarations.get(service_id.as_str()) else {
            blockers.push(Blocker::MissingComponent {
                service_id: service_id.clone(),
            });
            continue;
        };
        let actual = actual_version(entry);
        match actual.as_ref() {
            None => blockers.push(Blocker::VersionUnknown {
                service_id: service_id.clone(),
            }),
            Some(value) if value != &declared.version => {
                blockers.push(Blocker::VersionMismatch {
                    service_id: service_id.clone(),
                });
            }
            Some(_) => {}
        }
        if !entry.managed || entry.status != ProcessStatus::Running || entry.generation_id.is_none()
        {
            blockers.push(Blocker::NotRunning {
                service_id: service_id.clone(),
            });
        }
        for (provider, accepted) in &declared.needs {
            if !accepted.contains(&declarations[provider.as_str()].declared_contract) {
                blockers.push(Blocker::ContractMismatch {
                    service_id: service_id.clone(),
                    provider_service_id: provider.clone(),
                });
            }
        }
        inventory.push(ComponentEvidence {
            service_id: service_id.clone(),
            role: declared.role,
            expected: declared.version.clone(),
            declared_contract: declared.declared_contract.clone(),
            instance_id: entry.instance_id.clone(),
            generation_id: entry.generation_id.clone(),
            status: entry.status,
            health: entry.health.clone(),
            actual,
        });
    }
    let total_demand = aggregate(
        scenario
            .components
            .iter()
            .map(|item| &item.demand)
            .chain(scenario.auxiliary.iter().map(|item| &item.demand)),
    )?;
    let capacity = compare_capacity(&scenario.observed_headroom, &total_demand);
    match capacity {
        Capacity::Unknown => blockers.push(Blocker::CapacityUnknown),
        Capacity::Insufficient => blockers.push(Blocker::CapacityInsufficient),
        Capacity::Sufficient => {}
    }
    for dataset in &scenario.datasets {
        if !owned(manifest, &dataset.resource_id)
            .is_some_and(|lifetime| lifetime == ResourceLifetime::Disposable)
        {
            blockers.push(Blocker::ResourceUnavailable {
                resource_id: dataset.resource_id.clone(),
            });
        }
        if let DatasetMode::Migrated {
            previous_resource_id,
            rollback_receipt_id,
            ..
        } = &dataset.mode
        {
            if owned(manifest, previous_resource_id).is_none() {
                blockers.push(Blocker::ResourceUnavailable {
                    resource_id: previous_resource_id.clone(),
                });
            }
            if !verified_rollbacks.contains(rollback_receipt_id) {
                blockers.push(Blocker::RollbackUnverified {
                    receipt_id: rollback_receipt_id.clone(),
                });
            }
        }
    }
    if !endpoint_available {
        blockers.push(Blocker::EndpointUnavailable {
            endpoint_id: scenario.sample.endpoint_id.clone(),
        });
    }
    Ok(IntegrationReview {
        scenario,
        inventory,
        ports,
        total_demand,
        capacity,
        blockers,
    })
}

fn actual_version(entry: &RuntimeEntry) -> Option<ArtifactVersion> {
    if let Some(worktree) = entry.worktree.as_ref().filter(|worktree| !worktree.dirty) {
        let version = ArtifactVersion::Worktree {
            revision: worktree.revision.clone(),
        };
        return version.valid().then_some(version);
    }
    if let Some(container) = entry
        .container
        .as_ref()
        .filter(|container| container.verified)
    {
        let version = ArtifactVersion::Image {
            id: container.image_id.clone(),
        };
        return version.valid().then_some(version);
    }
    None
}

fn owned(manifest: &LabManifest, id: &str) -> Option<ResourceLifetime> {
    manifest.resources.get(id).filter(|resource| {
        matches!(&resource.state, ResourceState::Owned { identity } if identity.lab_id == manifest.lab_id)
    }).map(|resource| resource.lifetime)
}

fn aggregate<'a>(
    budgets: impl Iterator<Item = &'a ResourceBudget>,
) -> Result<ResourceBudget, AppError> {
    let mut total: ResourceBudget = DIMENSIONS
        .into_iter()
        .map(|dimension| (dimension, 0))
        .collect();
    for budget in budgets {
        for (dimension, amount) in budget {
            total.insert(
                *dimension,
                total[dimension]
                    .checked_add(*amount)
                    .ok_or_else(|| invalid("Resource estimates overflow their supported range"))?,
            );
        }
    }
    Ok(total)
}

fn compare_capacity(available: &ResourceBudget, requested: &ResourceBudget) -> Capacity {
    if requested
        .iter()
        .any(|(key, demand)| available.get(key).is_some_and(|actual| actual < demand))
    {
        Capacity::Insufficient
    } else if requested
        .iter()
        .any(|(key, demand)| *demand > 0 && !available.contains_key(key))
    {
        Capacity::Unknown
    } else {
        Capacity::Sufficient
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_include_helpers_and_distinguish_missing_host_observations() {
        use ResourceDimension::*;
        let service = BTreeMap::from([(CpuMillis, 400), (MemoryBytes, 500), (Pids, 3)]);
        let helper = BTreeMap::from([(CpuMillis, 700), (MemoryBytes, 200), (Pids, 2)]);
        let total = aggregate([&service, &helper].into_iter()).unwrap();
        assert_eq!(total[&CpuMillis], 1100);
        assert_eq!(
            compare_capacity(&BTreeMap::from([(CpuMillis, 1000)]), &total),
            Capacity::Insufficient
        );
        assert_eq!(
            compare_capacity(&BTreeMap::from([(CpuMillis, 1500)]), &total),
            Capacity::Unknown
        );
        assert_eq!(
            compare_capacity(
                &BTreeMap::from([(CpuMillis, 1500), (MemoryBytes, 700), (Pids, 5)]),
                &total
            ),
            Capacity::Sufficient
        );
    }
}
