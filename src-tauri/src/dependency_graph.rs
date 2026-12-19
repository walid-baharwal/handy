use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DependencyCondition {
    Started,
    Ready,
    Completed,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyEdge {
    pub service_id: String,
    pub condition: DependencyCondition,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ReadinessProbe {
    Tcp { host: IpAddr, port: u16 },
    Http { endpoint_id: String },
    Command,
    Remote { endpoint_id: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Tcp,
    Udp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortClaim {
    pub address: IpAddr,
    pub port: u16,
    pub transport: Transport,
}

impl PortClaim {
    fn overlaps(self, other: Self) -> bool {
        self.port == other.port
            && self.transport == other.transport
            && (self.address == other.address
                || self.address.is_unspecified()
                    && (self.address.is_ipv6() || other.address.is_ipv4())
                || other.address.is_unspecified()
                    && (other.address.is_ipv6() || self.address.is_ipv4()))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadinessTiming {
    pub deadline_ms: u64,
    pub attempt_ms: u64,
    pub interval_ms: u64,
}

impl Default for ReadinessTiming {
    fn default() -> Self {
        Self {
            deadline_ms: 30_000,
            attempt_ms: 2_000,
            interval_ms: 1_000,
        }
    }
}

impl ReadinessTiming {
    fn is_valid(self) -> bool {
        (1..=300_000).contains(&self.deadline_ms)
            && (1..=self.deadline_ms).contains(&self.attempt_ms)
            && (1..=self.deadline_ms).contains(&self.interval_ms)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadinessPolicy {
    pub dependencies: Vec<DependencyEdge>,
    pub one_shot: bool,
    pub probe: Option<ReadinessProbe>,
    pub ports: Vec<PortClaim>,
    pub timing: ReadinessTiming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Process,
    Container,
    Remote,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreflightFailure {
    ExecutionUnapproved,
    BindingMissing,
    BindingConflict,
    EndpointUnapproved,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub service_id: String,
    pub instance_id: String,
    pub kind: NodeKind,
    pub policy: ReadinessPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by_configuration: Option<PreflightFailure>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllocatedPort {
    pub instance_id: String,
    pub claim: PortClaim,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GraphIssue {
    EmptyTarget,
    MissingService {
        service_id: String,
        dependent: Option<String>,
    },
    InvalidInstance {
        service_id: String,
    },
    DuplicateEdge {
        service_id: String,
        prerequisite: String,
    },
    Cycle {
        path: Vec<String>,
    },
    InvalidTiming {
        service_id: String,
    },
    InvalidCompletion {
        service_id: String,
        prerequisite: String,
    },
    UndefinedReadiness {
        service_id: String,
        prerequisite: String,
    },
    InvalidRemoteEdge {
        service_id: String,
        prerequisite: String,
    },
    InvalidProbe {
        service_id: String,
    },
    InvalidPort {
        service_id: String,
    },
    PortConflict {
        service_id: String,
        conflicting_instance: String,
        port: u16,
    },
    Preflight {
        service_id: String,
        failure: PreflightFailure,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedEdge {
    pub service_id: String,
    pub prerequisite: String,
    pub condition: DependencyCondition,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionGraph {
    pub nodes: BTreeMap<String, GraphNode>,
    pub edges: Vec<PlannedEdge>,
    pub start_order: Vec<String>,
    pub release_order: Vec<String>,
}

/// The caller expands groups/projects before calling this function. Only the
/// requested transitive closure is validated; unrelated nodes aren't launched.
pub fn plan_graph(
    requested: impl IntoIterator<Item = String>,
    inventory: &BTreeMap<String, GraphNode>,
    occupied: &[AllocatedPort],
) -> Result<ExecutionGraph, GraphIssue> {
    plan_graph_with_pending_probes(requested, inventory, occupied, &BTreeSet::new())
}

/// A desktop settings preview can validate graph shape while the recipient
/// selects imported probe bindings. Launch planning always validates every probe.
pub(crate) fn plan_graph_with_pending_probes(
    requested: impl IntoIterator<Item = String>,
    inventory: &BTreeMap<String, GraphNode>,
    occupied: &[AllocatedPort],
    pending_probes: &BTreeSet<String>,
) -> Result<ExecutionGraph, GraphIssue> {
    let mut pending: BTreeSet<_> = requested.into_iter().collect();
    if pending.is_empty() {
        return Err(GraphIssue::EmptyTarget);
    }
    let mut nodes = BTreeMap::new();
    let mut instances = BTreeSet::new();
    let mut edges = Vec::new();
    let mut ports: Vec<_> = occupied
        .iter()
        .map(|port| (&port.instance_id, port.claim))
        .collect();
    while let Some(id) = pending.pop_first() {
        if nodes.contains_key(&id) {
            continue;
        }
        let node = inventory
            .get(&id)
            .ok_or_else(|| GraphIssue::MissingService {
                service_id: id.clone(),
                dependent: None,
            })?;
        if node.service_id != id
            || node.instance_id.is_empty()
            || !instances.insert(&node.instance_id)
        {
            return Err(GraphIssue::InvalidInstance { service_id: id });
        }
        if let Some(failure) = node.blocked_by_configuration {
            return Err(GraphIssue::Preflight {
                service_id: id,
                failure,
            });
        }
        validate_policy(node)?;
        let mut prerequisites = BTreeSet::new();
        for edge in &node.policy.dependencies {
            if !prerequisites.insert(&edge.service_id) {
                return Err(GraphIssue::DuplicateEdge {
                    service_id: id,
                    prerequisite: edge.service_id.clone(),
                });
            }
            let prerequisite =
                inventory
                    .get(&edge.service_id)
                    .ok_or_else(|| GraphIssue::MissingService {
                        service_id: edge.service_id.clone(),
                        dependent: Some(id.clone()),
                    })?;
            validate_edge(
                &id,
                edge,
                prerequisite,
                pending_probes.contains(&edge.service_id),
            )?;
            pending.insert(edge.service_id.clone());
            edges.push(PlannedEdge {
                service_id: id.clone(),
                prerequisite: edge.service_id.clone(),
                condition: edge.condition,
            });
        }
        let mut own_ports = Vec::new();
        for claim in &node.policy.ports {
            if claim.port == 0 || own_ports.iter().any(|prior| claim.overlaps(*prior)) {
                return Err(GraphIssue::InvalidPort { service_id: id });
            }
            if let Some((conflict, _)) = ports
                .iter()
                .find(|(owner, prior)| **owner != node.instance_id && claim.overlaps(*prior))
            {
                return Err(GraphIssue::PortConflict {
                    service_id: id,
                    conflicting_instance: (*conflict).clone(),
                    port: claim.port,
                });
            }
            ports.push((&node.instance_id, *claim));
            own_ports.push(*claim);
        }
        nodes.insert(id, node.clone());
    }
    edges.sort_by(|left, right| {
        (&left.service_id, &left.prerequisite).cmp(&(&right.service_id, &right.prerequisite))
    });
    let start_order = stable_order(&nodes, &edges)?;
    let release_order = start_order.iter().rev().cloned().collect();
    Ok(ExecutionGraph {
        nodes,
        edges,
        start_order,
        release_order,
    })
}

fn validate_policy(node: &GraphNode) -> Result<(), GraphIssue> {
    if !node.policy.timing.is_valid() {
        return Err(GraphIssue::InvalidTiming {
            service_id: node.service_id.clone(),
        });
    }
    let valid = match (node.kind, &node.policy.probe) {
        (NodeKind::Remote, Some(ReadinessProbe::Remote { endpoint_id })) => {
            !endpoint_id.is_empty() && !node.policy.one_shot && node.policy.ports.is_empty()
        }
        (NodeKind::Remote, _) | (_, Some(ReadinessProbe::Remote { .. })) => false,
        (_, Some(ReadinessProbe::Tcp { host, port })) => host.is_loopback() && *port != 0,
        (_, Some(ReadinessProbe::Http { endpoint_id })) => !endpoint_id.is_empty(),
        (_, Some(ReadinessProbe::Command)) => node.kind == NodeKind::Process,
        (_, None) => true,
    };
    if !valid || (node.kind == NodeKind::Container && node.policy.one_shot) {
        return Err(GraphIssue::InvalidProbe {
            service_id: node.service_id.clone(),
        });
    }
    Ok(())
}

fn validate_edge(
    service_id: &str,
    edge: &DependencyEdge,
    prerequisite: &GraphNode,
    pending_probe: bool,
) -> Result<(), GraphIssue> {
    let dependent = || (service_id.to_owned(), prerequisite.service_id.clone());
    if prerequisite.kind == NodeKind::Remote && edge.condition != DependencyCondition::Ready {
        let (service_id, prerequisite) = dependent();
        return Err(GraphIssue::InvalidRemoteEdge {
            service_id,
            prerequisite,
        });
    }
    if edge.condition == DependencyCondition::Ready
        && prerequisite.policy.probe.is_none()
        && !pending_probe
    {
        let (service_id, prerequisite) = dependent();
        return Err(GraphIssue::UndefinedReadiness {
            service_id,
            prerequisite,
        });
    }
    if edge.condition == DependencyCondition::Completed && !prerequisite.policy.one_shot {
        let (service_id, prerequisite) = dependent();
        return Err(GraphIssue::InvalidCompletion {
            service_id,
            prerequisite,
        });
    }
    Ok(())
}

fn stable_order(
    nodes: &BTreeMap<String, GraphNode>,
    edges: &[PlannedEdge],
) -> Result<Vec<String>, GraphIssue> {
    let mut incoming: BTreeMap<_, usize> = nodes.keys().map(|id| (id.as_str(), 0)).collect();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut parents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges {
        *incoming.get_mut(edge.service_id.as_str()).unwrap() += 1;
        children
            .entry(&edge.prerequisite)
            .or_default()
            .push(&edge.service_id);
        parents
            .entry(&edge.service_id)
            .or_default()
            .push(&edge.prerequisite);
    }
    let mut ready: BTreeSet<_> = incoming
        .iter()
        .filter_map(|(id, count)| (*count == 0).then_some(*id))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(id) = ready.pop_first() {
        order.push(id.to_owned());
        for dependent in children.get(id).into_iter().flatten() {
            let count = incoming.get_mut(dependent).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.insert(dependent);
            }
        }
    }
    if order.len() == nodes.len() {
        return Ok(order);
    }

    // Every remaining node has a remaining prerequisite. Follow a deterministic
    // chain in that subgraph until the same node is encountered again.
    let mut current = *incoming.iter().find(|(_, count)| **count != 0).unwrap().0;
    let mut first_seen = BTreeMap::new();
    let mut chain = Vec::new();
    loop {
        if let Some(&index) = first_seen.get(current) {
            let path = chain[index..]
                .iter()
                .copied()
                .chain([current])
                .map(str::to_owned)
                .collect();
            return Err(GraphIssue::Cycle { path });
        }
        first_seen.insert(current, chain.len());
        chain.push(current);
        current = *parents[current]
            .iter()
            .find(|id| incoming[*id] != 0)
            .unwrap();
    }
}

impl ExecutionGraph {
    /// After cleanup failures, retain the still-required prerequisite closure.
    /// Call this with acquired claims only; preview nodes confer no authority.
    pub fn protected_prerequisites(&self, failed: &BTreeSet<String>) -> BTreeSet<String> {
        let mut pending = failed.clone();
        let mut protected = BTreeSet::new();
        while let Some(service) = pending.pop_first() {
            if protected.insert(service.clone()) {
                pending.extend(
                    self.edges
                        .iter()
                        .filter(|edge| edge.service_id == service)
                        .map(|edge| edge.prerequisite.clone()),
                );
            }
        }
        protected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, dependencies: &[(&str, DependencyCondition)]) -> GraphNode {
        GraphNode {
            service_id: id.into(),
            instance_id: format!("7:default{id}"),
            kind: NodeKind::Process,
            policy: ReadinessPolicy {
                dependencies: dependencies
                    .iter()
                    .map(|(service_id, condition)| DependencyEdge {
                        service_id: (*service_id).into(),
                        condition: *condition,
                    })
                    .collect(),
                ..Default::default()
            },
            blocked_by_configuration: None,
        }
    }

    #[test]
    fn diamond_deduplicates_its_database_and_preserves_reverse_dependencies() {
        let mut inventory = BTreeMap::from([
            (
                "api".into(),
                node("api", &[("db", DependencyCondition::Ready)]),
            ),
            ("db".into(), node("db", &[])),
            (
                "web".into(),
                node(
                    "web",
                    &[
                        ("api", DependencyCondition::Started),
                        ("worker", DependencyCondition::Started),
                    ],
                ),
            ),
            (
                "worker".into(),
                node("worker", &[("db", DependencyCondition::Ready)]),
            ),
        ]);
        inventory.get_mut("db").unwrap().policy.probe = Some(ReadinessProbe::Tcp {
            host: "127.0.0.1".parse().unwrap(),
            port: 5432,
        });
        let plan = plan_graph(["web".into(), "db".into()], &inventory, &[]).unwrap();
        assert_eq!(plan.start_order, ["db", "api", "worker", "web"]);
        assert_eq!(plan.release_order, ["web", "worker", "api", "db"]);
        assert_eq!(
            plan.protected_prerequisites(&BTreeSet::from(["api".into()])),
            BTreeSet::from(["api".into(), "db".into()])
        );
    }

    #[test]
    fn reports_cycle_path_before_any_launch_possible() {
        let inventory = BTreeMap::from([
            (
                "a".into(),
                node("a", &[("b", DependencyCondition::Started)]),
            ),
            (
                "b".into(),
                node("b", &[("a", DependencyCondition::Started)]),
            ),
        ]);
        assert_eq!(
            plan_graph(["a".into()], &inventory, &[]).unwrap_err(),
            GraphIssue::Cycle {
                path: vec!["a".into(), "b".into(), "a".into()]
            },
        );
    }

    #[test]
    fn required_readiness_cannot_be_inferred_from_launch_acknowledgement() {
        let inventory = BTreeMap::from([
            (
                "app".into(),
                node("app", &[("db", DependencyCondition::Ready)]),
            ),
            ("db".into(), node("db", &[])),
        ]);
        assert_eq!(
            plan_graph(["app".into()], &inventory, &[]).unwrap_err(),
            GraphIssue::UndefinedReadiness {
                service_id: "app".into(),
                prerequisite: "db".into()
            }
        );
    }

    #[test]
    fn preview_refuses_ports_reserved_by_another_instance() {
        let mut service = node("app", &[]);
        service.policy.ports.push(PortClaim {
            address: "127.0.0.1".parse().unwrap(),
            port: 8080,
            transport: Transport::Tcp,
        });
        let inventory = BTreeMap::from([("app".into(), service)]);
        let existing = AllocatedPort {
            instance_id: "7:anotherapp".into(),
            claim: PortClaim {
                address: "::".parse().unwrap(),
                port: 8080,
                transport: Transport::Tcp,
            },
        };
        assert!(matches!(
            plan_graph(["app".into()], &inventory, &[existing]),
            Err(GraphIssue::PortConflict { port: 8080, .. })
        ));
    }
}
