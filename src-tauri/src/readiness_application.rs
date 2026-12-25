use super::*;
use crate::dependency_graph::{self, GraphNode, NodeKind, PreflightFailure, ReadinessProbe};
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::PreparedImage;
use crate::execution_bindings::image_catalog_app::ImageArtifactRef;
use crate::readiness_scheduler::{
    self, LaunchAcknowledgement, LaunchEvidence, LaunchFailure, LifecycleObservation, NodeFailure,
    NodePhase, ReadinessBackend, ReadinessTask,
};
use tokio::time::Instant as TokioInstant;

pub(super) type ProbeWatch = tokio::sync::watch::Receiver<Option<(u64, bool)>>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ProbeState {
    Active(u64),
    Paused,
    Ended,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchPlanView {
    #[serde(flatten)]
    pub graph: ExecutionGraph,
    pub config_revision: u64,
    pub runtime_revision: u64,
    pub acquisitions: Vec<PlannedAcquisition>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedAcquisition {
    pub service_id: String,
    pub instance_id: String,
    pub action: AcquisitionAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<LaunchEvidence>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AcquisitionAction {
    Launch,
    CheckExisting,
    CheckStatus,
    WaitForAdmission,
    ObserveRemote,
    CleanupRequired,
}

impl HandyApplication {
    pub fn readiness_settings(&self, service_id: &str) -> Result<(ReadinessPolicy, u64), AppError> {
        let data = self.data.lock().unwrap();
        if !data.config.commands.contains_key(service_id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "Unknown service definition",
            ));
        }
        Ok((
            data.definitions
                .definitions
                .readiness
                .get(service_id)
                .cloned()
                .unwrap_or_default(),
            data.config_revision,
        ))
    }

    pub fn preview_readiness_settings(
        &self,
        service_id: &str,
        policy: ReadinessPolicy,
        expected_config_revision: u64,
    ) -> Result<DefinitionPreview, AppError> {
        self.preview_readiness_settings_as(
            service_id,
            policy,
            expected_config_revision,
            &Actor::desktop(),
        )
    }

    pub(crate) fn preview_readiness_settings_as(
        &self,
        service_id: &str,
        policy: ReadinessPolicy,
        expected_config_revision: u64,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        if !data.config.commands.contains_key(service_id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "Unknown service definition",
            ));
        }
        let mut next = data.definitions.clone();
        next.revision += 1;
        let previous = next
            .definitions
            .readiness
            .insert(service_id.into(), policy.clone())
            .unwrap_or_default();
        for id in next.definitions.readiness.keys() {
            let target = TargetRef {
                kind: TargetKind::Command,
                id: id.clone(),
            };
            self.plan_graph_inner(&data, &next, &target, DEFAULT_LAB_ID, false)?;
        }
        let target = DefinitionRef {
            kind: DefinitionKind::Service,
            id: service_id.into(),
        };
        let mut preview = self.create_definition_preview(&mut data, next, vec![target], actor)?;
        if previous != policy {
            preview.validation.diff.push(DefinitionDiff {
                field: format!("{service_id}.readiness"),
                before: json!(previous),
                after: json!(policy),
            });
            data.previews.get_mut(&preview.preview_id).unwrap().response = preview.clone();
        }
        Ok(preview)
    }

    pub fn preview_launch_plan(
        &self,
        target: &TargetRef,
        lab_id: &str,
    ) -> Result<ExecutionGraph, AppError> {
        self.preview_launch_plan_details(target, lab_id)
            .map(|view| view.graph)
    }

    pub fn preview_launch_plan_details(
        &self,
        target: &TargetRef,
        lab_id: &str,
    ) -> Result<LaunchPlanView, AppError> {
        validate_lab(lab_id)?;
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        self.launch_plan_details(&data, target, lab_id)
    }

    pub(super) fn launch_plan_details(
        &self,
        data: &Data,
        target: &TargetRef,
        lab_id: &str,
    ) -> Result<LaunchPlanView, AppError> {
        let graph = self.plan_graph_inner(data, &data.definitions, target, lab_id, true)?;
        let (runtime, change) = self.runtime.view_lab(lab_id, graph.start_order.iter());
        let acquisitions = runtime
            .into_iter()
            .map(|entry| {
                let node = &graph.nodes[&entry.command_id];
                let action = if node.kind == NodeKind::Remote {
                    AcquisitionAction::ObserveRemote
                } else if entry.status_unknown {
                    AcquisitionAction::CheckStatus
                } else if entry.cleanup_pending
                    && entry.status == ProcessStatus::Failed
                    && !node.policy.one_shot
                {
                    AcquisitionAction::CleanupRequired
                } else if entry.managed || entry.status == ProcessStatus::Running {
                    AcquisitionAction::CheckExisting
                } else if data
                    .readiness_turns
                    .contains_key(&InstanceKey::new(lab_id, &entry.command_id))
                {
                    AcquisitionAction::WaitForAdmission
                } else {
                    AcquisitionAction::Launch
                };
                let current = entry
                    .generation_id
                    .filter(|_| entry.managed)
                    .map(|generation_id| LaunchEvidence {
                        generation_id,
                        worktree_revision: entry.worktree.map(|worktree| worktree.revision),
                        image_id: entry.container.map(|container| container.image_id),
                    });
                PlannedAcquisition {
                    service_id: entry.command_id,
                    instance_id: entry.instance_id,
                    action,
                    current,
                }
            })
            .collect();
        Ok(LaunchPlanView {
            graph,
            config_revision: data.config_revision,
            runtime_revision: change.revision,
            acquisitions,
        })
    }

    pub fn activation_readiness(
        &self,
        activation_id: &str,
        lab_id: &str,
    ) -> Result<Value, AppError> {
        let activation_id = normalize_uuid(
            activation_id,
            "INVALID_ACTIVATION_ID",
            "activationId must be a UUID",
        )?;
        validate_lab(lab_id)?;
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        let activation = match data.activations.get(&activation_id) {
            Some(activation) => activation.clone(),
            None => data
                .receipts
                .activation(&activation_id)
                .map_err(receipt_read_error)?
                .ok_or_else(activation_not_found)?,
        };
        if activation.lab_id != lab_id {
            return Err(activation_not_found());
        }
        if activation.state == "interrupted" {
            return Err(AppError::new(
                "ACTIVATION_INACTIVE",
                "The activation no longer has a usable startup",
            ));
        }
        let graph = activation
            .readiness_graph
            .as_ref()
            .ok_or_else(readiness_undefined)?;
        if graph
            .nodes
            .values()
            .any(|node| !node.policy.one_shot && node.policy.probe.is_none())
        {
            return Err(readiness_undefined());
        }
        let mut operation = data
            .operations
            .values()
            .find(|operation| {
                operation.action == Action::Start
                    && operation.activation_id.as_deref() == Some(activation_id.as_str())
            })
            .map(|operation| data.project_progress(operation));
        if operation.is_none() {
            if let Some(id) = &activation.start_operation_id {
                operation = data.receipts.operation(id).map_err(receipt_read_error)?;
            }
        }
        if operation
            .as_ref()
            .is_some_and(|operation| operation.runtime_session_id != self.changes.session_id)
        {
            return Err(AppError::new(
                "ACTIVATION_INACTIVE",
                "This activation predates the current Handy runtime",
            ));
        }
        let mut readiness = operation
            .as_ref()
            .map_or_else(Vec::new, |operation| operation.readiness.clone());
        let mut pending_replacement = false;
        if activation.state != "starting" {
            for node in graph
                .nodes
                .values()
                .filter(|node| node.kind != NodeKind::Remote)
            {
                let entry = self
                    .runtime
                    .entry_instance(&InstanceKey::new(lab_id, &node.service_id));
                let Some(generation_id) = entry.generation_id.as_ref().filter(|generation| {
                    activation.acquired_generations.get(&node.service_id) == Some(*generation)
                }) else {
                    continue;
                };
                let Some(observed) = readiness
                    .iter_mut()
                    .find(|item| item.service_id == node.service_id)
                else {
                    continue;
                };
                if observed
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| &evidence.generation_id == generation_id)
                {
                    continue;
                }
                observed.evidence = Some(LaunchEvidence {
                    generation_id: generation_id.clone(),
                    worktree_revision: entry.worktree.map(|worktree| worktree.revision),
                    image_id: entry.container.map(|container| container.image_id),
                });
                observed.elapsed_ms = 0;
                observed.cause = None;
                observed.phase = match entry.status {
                    ProcessStatus::Completed if node.policy.one_shot => NodePhase::Completed,
                    ProcessStatus::Running
                        if entry.health == "healthy" && !node.policy.one_shot =>
                    {
                        NodePhase::Ready
                    }
                    ProcessStatus::Running if entry.health != "unhealthy" => {
                        pending_replacement = true;
                        NodePhase::Started
                    }
                    _ => {
                        observed.cause = Some(failure("REPLACEMENT_NOT_READY"));
                        NodePhase::Failed
                    }
                };
            }
        }
        let mut result = json!({
            "activationId": activation_id,
            "state": "waiting",
            "readiness": readiness,
            "labId": lab_id,
        });
        if let Some(operation) = &operation {
            result["operationId"] = json!(operation.id);
            result["operationState"] = json!(operation.state);
        }
        if let Some(failure) = readiness.iter().find(|item| {
            matches!(
                item.phase,
                NodePhase::Failed | NodePhase::Blocked | NodePhase::Cancelled
            )
        }) {
            result["state"] = json!("failed");
            result["error"] = json!(AppError::new(
                failure
                    .cause
                    .as_ref()
                    .map_or("READINESS_FAILED", |cause| cause.code.as_str()),
                "A required service did not become usable",
            ));
        } else if let Some(operation) = &operation {
            if !Data::active_operation(operation)
                && operation.state != "succeeded"
                && readiness.len() < graph.nodes.len()
            {
                result["state"] = json!("failed");
                result["error"] = json!(operation.error.clone().unwrap_or_else(|| AppError::new(
                    "READINESS_FAILED",
                    "Startup did not complete"
                )));
            }
        }
        if result["state"] == "waiting" {
            let ready = graph.nodes.values().all(|node| {
                let observed = readiness
                    .iter()
                    .find(|item| item.service_id == node.service_id);
                if node.policy.one_shot {
                    return observed.is_some_and(|item| item.phase == NodePhase::Completed);
                }
                if node.kind == NodeKind::Remote {
                    return observed.is_some_and(|item| item.phase == NodePhase::Ready);
                }
                let runtime = self
                    .runtime
                    .entry_instance(&InstanceKey::new(lab_id, &node.service_id));
                let current = runtime.generation_id.as_ref();
                observed.is_some_and(|item| {
                    item.phase == NodePhase::Ready
                        && item
                            .evidence
                            .as_ref()
                            .map(|evidence| &evidence.generation_id)
                            == current
                }) && activation.acquired_generations.get(&node.service_id) == current
                    && runtime.status == ProcessStatus::Running
                    && runtime.health == "healthy"
            });
            if ready {
                result["state"] = json!("ready");
            } else if activation.state != "starting" && !pending_replacement {
                result["state"] = json!("failed");
                result["error"] = json!(AppError::new(
                    "READINESS_FAILED",
                    "A required service generation is no longer ready"
                ));
            }
        }
        Ok(json!({"sessionId": self.changes.session_id, "data": result}))
    }

    pub(super) fn plan_readiness(
        &self,
        data: &Data,
        definitions: &DefinitionDocument,
        target: &TargetRef,
        lab_id: &str,
        strict: bool,
    ) -> Result<Option<ExecutionGraph>, AppError> {
        let isolated = data.is_isolated_lab(lab_id);
        if definitions.definitions.readiness.is_empty()
            && !isolated
            && !data.resource_policy.has_limits()
        {
            return Ok(None);
        }
        let graph = self.plan_graph_inner(data, definitions, target, lab_id, strict)?;
        Ok((isolated
            || graph.nodes.values().any(|node| {
                data.resource_policy
                    .effective(&InstanceKey::new(lab_id, &node.service_id))
                    .1
                    .limits
                    .is_some()
                    || node.policy != ReadinessPolicy::default()
                    || data
                        .readiness_turns
                        .contains_key(&InstanceKey::new(lab_id, &node.service_id))
            }))
        .then_some(graph))
    }

    pub(super) fn plan_graph_inner(
        &self,
        data: &Data,
        definitions: &DefinitionDocument,
        target: &TargetRef,
        lab_id: &str,
        strict: bool,
    ) -> Result<ExecutionGraph, AppError> {
        let requested = resolve_operation_target(&data.config, target)?;
        if requested.is_empty() {
            return Err(AppError::new(
                "EMPTY_TARGET",
                "The target contains no services",
            ));
        }
        let desired_selections = if strict {
            data.lab_start_selections(lab_id)?
        } else {
            BTreeMap::new()
        };
        let mut pending_probes = BTreeSet::new();
        let inventory = definitions
            .definitions
            .services
            .iter()
            .map(|(id, service)| {
                let mut policy = definitions
                    .definitions
                    .readiness
                    .get(id)
                    .cloned()
                    .unwrap_or_default();
                let imported = definitions.local.portable_services.get(id);
                if !strict
                    && policy.probe.is_none()
                    && imported.is_some_and(|service| service.probe.is_some())
                {
                    pending_probes.insert(id.clone());
                }
                let kind = if matches!(&policy.probe, Some(ReadinessProbe::Remote { .. })) {
                    NodeKind::Remote
                } else if definitions.local.containers.contains_key(id) {
                    NodeKind::Container
                } else {
                    NodeKind::Process
                };
                let isolation = if strict && kind == NodeKind::Process {
                    data.isolated_process_binding(lab_id, id)
                } else {
                    Ok(None)
                };
                if let Ok(Some(configured)) = &isolation {
                    policy.ports = configured
                        .ports
                        .iter()
                        .filter(|port| port.request.port != 0)
                        .map(|port| dependency_graph::PortClaim {
                            address: port.request.address,
                            port: port.request.port,
                            transport: match port.request.transport {
                                crate::lab_isolation::port_leases::Transport::Tcp => {
                                    dependency_graph::Transport::Tcp
                                }
                                crate::lab_isolation::port_leases::Transport::Udp => {
                                    dependency_graph::Transport::Udp
                                }
                            },
                        })
                        .collect();
                }
                let record = &definitions.local.execution[id];
                let endpoint = match &policy.probe {
                    Some(
                        ReadinessProbe::Http { endpoint_id }
                        | ReadinessProbe::Remote { endpoint_id },
                    ) => Some(endpoint_id),
                    _ => None,
                };
                let key = InstanceKey::new(lab_id, id);
                let selected_worktree = data
                    .selected_standard_worktree(
                        definitions,
                        Some(target),
                        &key,
                        desired_selections.get(id),
                    )
                    .map(|(binding, _)| binding);
                let isolated = isolation.as_ref().ok().and_then(Option::as_ref);
                let active = isolated.and_then(|_| {
                    let entry = self.runtime.entry_instance(&key);
                    entry.worktree.filter(|_| entry.managed)
                });
                let selected_worktree = isolated.map_or(selected_worktree, |binding| {
                    active
                        .as_ref()
                        .map(|worktree| worktree.binding_id.as_str())
                        .or_else(|| data.binding_overrides.get(&key).map(String::as_str))
                        .or_else(|| match desired_selections.get(id) {
                            Some(
                                crate::lab_isolation::lab_snapshots::VersionReference::Worktree {
                                    binding_id,
                                    ..
                                },
                            ) => Some(binding_id.as_str()),
                            _ => None,
                        })
                        .or(Some(binding.worktree_binding_id.as_str()))
                });
                let missing_portable = strict
                    && !definitions.portable_launch_bindings_ready(
                        id,
                        lab_id,
                        selected_worktree,
                        isolated,
                    );
                let scoped = strict && data.is_isolated_lab(lab_id);
                let needs_listener_proof = matches!(
                    &policy.probe,
                    Some(ReadinessProbe::Tcp { .. } | ReadinessProbe::Http { .. })
                ) || isolated
                    .is_some_and(|binding| !binding.dependency_ports.is_empty());
                let scoped_tcp_mismatch = scoped
                    && match &policy.probe {
                        Some(ReadinessProbe::Tcp { host, port }) => {
                            isolated.is_none_or(|binding| {
                                crate::lab_isolation::dependency_ports::tcp_probe_port(
                                    binding.ports.iter().map(|port| &port.request),
                                    *host,
                                    *port,
                                )
                                .is_none()
                            })
                        }
                        _ => false,
                    };
                let scoped_http_mismatch = scoped
                    && match &policy.probe {
                        Some(ReadinessProbe::Http { endpoint_id }) => definitions
                            .local
                            .approved_endpoints
                            .get(endpoint_id)
                            .is_some_and(|approval| {
                                let endpoint = approval.view(endpoint_id, true);
                                isolated.is_none()
                                    || !endpoint.host.parse::<std::net::IpAddr>().is_ok_and(
                                        |host| {
                                            host.is_loopback()
                                                && policy.ports.iter().any(|port| {
                                                    port.address == host
                                                        && port.port == endpoint.port
                                                        && port.transport
                                                            == dependency_graph::Transport::Tcp
                                                })
                                        },
                                    )
                            }),
                        _ => false,
                    };
                let unbound_dependency_port = isolation
                    .as_ref()
                    .ok()
                    .and_then(|binding| binding.as_ref())
                    .is_some_and(|binding| {
                        binding.dependency_ports.iter().any(|mapping| {
                            !policy
                                .dependencies
                                .iter()
                                .any(|dependency| dependency.service_id == mapping.service_id)
                        })
                    });
                let blocker = if scoped
                    && needs_listener_proof
                    && !crate::runtime::LISTENER_PROOF_SUPPORTED
                {
                    Some(PreflightFailure::ScopedPortProofUnsupported)
                } else if scoped_tcp_mismatch && isolation.is_ok() {
                    Some(PreflightFailure::ScopedTcpPortUnbound)
                } else if isolation.is_err() || unbound_dependency_port || scoped_http_mismatch {
                    Some(PreflightFailure::BindingMissing)
                } else if endpoint
                    .is_some_and(|id| !definitions.local.approved_endpoints.contains_key(id))
                {
                    Some(PreflightFailure::EndpointUnapproved)
                } else if missing_portable {
                    Some(PreflightFailure::BindingMissing)
                } else if strict
                    && kind != NodeKind::Remote
                    && !record.approved()
                    && !definitions.portable_launch_approved(id)
                {
                    Some(PreflightFailure::ExecutionUnapproved)
                } else if strict
                    && imported.is_none()
                    && kind != NodeKind::Remote
                    && !definitions.missing_bindings(service).is_empty()
                {
                    Some(PreflightFailure::BindingMissing)
                } else if matches!(&policy.probe, Some(ReadinessProbe::Command))
                    && !has_status_command(record)
                {
                    Some(PreflightFailure::ExecutionUnapproved)
                } else {
                    None
                };
                (
                    id.clone(),
                    GraphNode {
                        service_id: id.clone(),
                        instance_id: InstanceKey::new(lab_id, id).encoded(),
                        kind,
                        policy,
                        blocked_by_configuration: blocker,
                    },
                )
            })
            .collect();
        // Compare against runtime-owned port claims. A listener alone confers no ownership.
        let mut occupied = Vec::new();
        if strict {
            for activation in data
                .activations
                .values()
                .filter(|activation| activation.state == "starting" || activation.owns())
            {
                if let Some(graph) = &activation.readiness_graph {
                    let claims = if activation.state == "starting" {
                        &graph.start_order
                    } else {
                        &activation.service_ids
                    };
                    for id in claims {
                        if let Some(node) = graph.nodes.get(id) {
                            occupied.extend(node.policy.ports.iter().map(|claim| {
                                dependency_graph::AllocatedPort {
                                    instance_id: node.instance_id.clone(),
                                    claim: *claim,
                                }
                            }));
                        }
                    }
                }
            }
        }
        let planned = if strict {
            dependency_graph::plan_graph(requested, &inventory, &occupied)
        } else {
            dependency_graph::plan_graph_with_pending_probes(
                requested,
                &inventory,
                &occupied,
                &pending_probes,
            )
        };
        planned.map_err(|issue| {
            if let dependency_graph::GraphIssue::Cycle { path } = &issue {
                if path.iter().all(|id| crate::security::safe_routing_id(id)) {
                    return AppError::new(
                        "DEPENDENCY_CYCLE",
                        format!("Dependency cycle through {}", path.join(" → ")),
                    );
                }
            }
            let code = match &issue {
                dependency_graph::GraphIssue::Preflight {
                    failure: PreflightFailure::ScopedPortProofUnsupported,
                    ..
                } => return AppError::new("LAB_PORT_PROOF_UNSUPPORTED", crate::runtime::LISTENER_PROOF_UNSUPPORTED_MESSAGE),
                dependency_graph::GraphIssue::Preflight {
                    failure: PreflightFailure::ScopedTcpPortUnbound,
                    ..
                } => return AppError::new("LAB_TCP_PROBE_UNBOUND", "Match the loopback address and port to a scoped TCP binding. A service with a single dynamic TCP port can use that port."),
                dependency_graph::GraphIssue::UndefinedReadiness { .. } => "READINESS_UNDEFINED",
                dependency_graph::GraphIssue::Preflight {
                    failure: PreflightFailure::ExecutionUnapproved,
                    ..
                } => "EXECUTION_UNAPPROVED",
                dependency_graph::GraphIssue::Preflight {
                    failure: PreflightFailure::BindingMissing,
                    ..
                } => "BINDING_UNRESOLVED",
                _ => "DEPENDENCY_GRAPH_INVALID",
            };
            AppError::new(code, format!("Dependency preflight failed: {issue:?}"))
        })
    }

    pub(super) fn graph_for_start(&self, operation: &Operation) -> Option<ExecutionGraph> {
        if operation.action != Action::Start {
            return None;
        }
        let data = self.data.lock().unwrap();
        operation
            .activation_id
            .as_ref()
            .and_then(|id| data.activations.get(id))
            .and_then(|activation| activation.readiness_graph.clone())
    }

    pub(super) fn instance_lifecycle_lock(&self, key: &InstanceKey) -> Arc<AsyncMutex<()>> {
        let mut data = self.data.lock().unwrap();
        data.readiness_locks
            .retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = data
            .readiness_locks
            .get(key)
            .and_then(std::sync::Weak::upgrade)
        {
            return lock;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        data.readiness_locks
            .insert(key.clone(), Arc::downgrade(&lock));
        lock
    }

    async fn wait_for_launch_turn<'a>(
        &'a self,
        key: &InstanceKey,
        activation: &'a str,
        deadline: TokioInstant,
    ) -> Result<LaunchTurn<'a>, LaunchFailure> {
        let mut changes = self.changes.subscribe();
        loop {
            let at_front = {
                let data = self.data.lock().unwrap();
                let turn = data
                    .readiness_turns
                    .get(key)
                    .filter(|turn| !data.closing && turn.iter().any(|id| id == activation))
                    .ok_or_else(|| failed_launch("READINESS_CANCELLED"))?;
                turn.front().is_some_and(|id| id == activation)
            };
            if at_front {
                return Ok(LaunchTurn {
                    app: self,
                    key: key.clone(),
                    activation,
                });
            }
            match tokio::time::timeout_at(deadline, changes.recv()).await {
                Ok(Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    return Err(failed_launch("READINESS_CANCELLED"))
                }
                Err(_) => return Err(failed_launch("OPERATION_DEADLINE")),
            }
        }
    }

    pub(super) fn monitor_replacement(self: &Arc<Self>, key: &InstanceKey) {
        let entry = self.runtime.entry_instance(key);
        if !entry.managed || entry.status != ProcessStatus::Running {
            return;
        }
        let Some(generation) = entry.generation_id.as_deref() else {
            return;
        };
        let policy = Self::replacement_policy(&self.data.lock().unwrap(), key);
        if let Some((probe, timing)) = policy {
            drop(self.generation_probe(key, generation, &probe, timing));
        }
    }

    pub(super) fn replacement_policy(
        data: &Data,
        key: &InstanceKey,
    ) -> Option<(ReadinessProbe, dependency_graph::ReadinessTiming)> {
        let policy = data
            .definitions
            .definitions
            .readiness
            .get(key.command_id())?;
        policy
            .probe
            .clone()
            .filter(|probe| !matches!(probe, ReadinessProbe::Remote { .. }))
            .map(|probe| (probe, policy.timing))
    }

    // Let other lifecycle work proceed, including an explicit release or restore.
    // A monitor for a subsequent generation must never complete this receipt.
    pub(super) fn wait_for_image_readiness(
        self: &Arc<Self>,
        key: InstanceKey,
        generation: String,
        mut operation: Operation,
        started: std::time::Instant,
        (probe, timing): (ReadinessProbe, dependency_graph::ReadinessTiming),
    ) {
        let mut samples = self.generation_probe(&key, &generation, &probe, timing);
        let owner = Arc::downgrade(self);
        tokio::spawn(async move {
            let deadline = std::time::Duration::from_millis(timing.deadline_ms);
            let epoch = tokio::time::timeout(
                deadline,
                samples.wait_for(|sample| sample.is_some_and(|(_, healthy)| healthy)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|sample| sample.map(|(epoch, _)| epoch));
            let Some(app) = owner.upgrade() else { return };
            let mut data = app.data.lock().unwrap();
            if !data
                .operations
                .get(&operation.request_id)
                .is_some_and(Data::active_operation)
            {
                return;
            }
            let node = &mut operation.readiness[0];
            node.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let state = app.probe_state(&data, &key, &generation);
            if epoch.is_some_and(|epoch| state == ProbeState::Active(epoch)) {
                operation.state = "succeeded".into();
                node.phase = NodePhase::Ready;
            } else {
                let (code, message) = if state == ProbeState::Paused {
                    ("REPLACEMENT_INTERRUPTED", "Handy shut down before readiness could be confirmed. Inspect the service before retrying.")
                } else if state == ProbeState::Ended {
                    ("REPLACEMENT_ENDED", "The replacement ended or changed before readiness was confirmed. Review the current service before retrying.")
                } else {
                    app.runtime.mark_first_probe_failure(&key, &generation);
                    ("REPLACEMENT_NOT_READY", "The image launched but did not become ready in time. Check logs or preview a restore in Versions. Restoring an image does not restore database contents.")
                };
                node.phase = NodePhase::Failed;
                node.cause = Some(failure(code));
                operation.state = "failed".into();
                operation.results[0].message = Some(message.into());
                operation.error = Some(AppError::new(code, message));
            }
            app.checkpoint(&mut data, &operation);
        });
    }

    fn generation_probe(
        self: &Arc<Self>,
        key: &InstanceKey,
        generation: &str,
        probe: &ReadinessProbe,
        timing: dependency_graph::ReadinessTiming,
    ) -> ProbeWatch {
        let monitor_key = (key.clone(), generation.to_owned());
        let mut data = self.data.lock().unwrap();
        if let Some(receiver) = data.readiness_monitors.get(&monitor_key) {
            return receiver.clone();
        }
        let (sender, receiver) = tokio::sync::watch::channel(None);
        data.readiness_monitors
            .insert(monitor_key.clone(), receiver.clone());
        let owner = Arc::downgrade(self);
        let changes = self.changes.subscribe();
        let slots = Arc::clone(&data.readiness_probe_slots);
        let probe = probe.clone();
        tokio::spawn(monitor_generation(
            owner,
            monitor_key,
            probe,
            timing,
            slots,
            changes,
            sender,
        ));
        receiver
    }

    fn probe_state(&self, data: &Data, key: &InstanceKey, generation: &str) -> ProbeState {
        let held = data.activations.values().any(|activation| {
            activation.lab_id == key.lab_id()
                && activation.owns()
                && activation
                    .acquired_generations
                    .get(key.command_id())
                    .is_some_and(|held| held == generation)
        });
        let runtime = self.runtime.entry_instance(key);
        if !held
            || !runtime.managed
            || runtime.generation_id.as_deref() != Some(generation)
            || runtime.status != ProcessStatus::Running
        {
            ProbeState::Ended
        } else if data.closing {
            ProbeState::Paused
        } else {
            ProbeState::Active(data.readiness_probe_epoch)
        }
    }

    pub(super) async fn execute_readiness(
        self: Arc<Self>,
        mut operation: Operation,
        graph: ExecutionGraph,
    ) {
        let activation_id = operation.activation_id.clone().unwrap();
        let cancelled = {
            let mut data = self.data.lock().unwrap();
            if data
                .shutdown_cancelled_operations
                .remove(&operation.request_id)
                || data.closing
            {
                operation.state = "interrupted".into();
                operation.error = Some(AppError::new(
                    "SHUTTING_DOWN",
                    "Queued operation was not executed",
                ));
                if let Some(activation) = data.activations.get_mut(&activation_id) {
                    activation.state = "interrupted".into();
                }
                data.finish_readiness_turns(&activation_id);
                self.checkpoint(&mut data, &operation);
                return;
            }
            let sender = data
                .readiness_cancellations
                .entry(activation_id.clone())
                .or_insert_with(|| tokio::sync::watch::channel(false).0);
            let receiver = sender.subscribe();
            operation.state = "running".into();
            self.checkpoint(&mut data, &operation);
            receiver
        };
        let budget = TokioInstant::now() + std::time::Duration::from_secs(300);
        let prepared = {
            let mut cancellation = cancelled.clone();
            tokio::select! {
                biased;
                _ = cancellation.wait_for(|released| *released) => Err(AppError::new(
                    "READINESS_CANCELLED", "The activation was released before launch",
                )),
                result = tokio::time::timeout_at(
                    budget, self.prepare_readiness_backend(&operation, &graph, cancelled.clone()),
                ) => result.unwrap_or_else(|_| Err(AppError::new(
                    "OPERATION_DEADLINE", "Dependency preflight exceeded its deadline",
                ))),
            }
        };
        let result = match prepared {
            Ok(backend) => Ok(readiness_scheduler::execute(
                &graph,
                Arc::new(backend),
                cancelled,
                budget,
                |result| {
                    if result.phase == NodePhase::Failed {
                        if let Some(evidence) = &result.evidence {
                            self.runtime.mark_first_probe_failure(
                                &InstanceKey::new(&operation.lab_id, &result.service_id),
                                &evidence.generation_id,
                            );
                        }
                    }
                    if let Some(previous) = operation
                        .readiness
                        .iter_mut()
                        .find(|item| item.service_id == result.service_id)
                    {
                        *previous = result.clone();
                    } else {
                        operation.readiness.push(result.clone());
                    }
                    self.checkpoint(&mut self.data.lock().unwrap(), &operation);
                },
            )
            .await),
            Err(error) => Err(error),
        };
        let mut data = self.data.lock().unwrap();
        data.finish_readiness_turns(&activation_id);
        let released = data
            .readiness_cancellations
            .remove(&activation_id)
            .is_some_and(|sender| *sender.borrow());
        match result {
            Err(error) => {
                operation.state = if error.code == "READINESS_CANCELLED" {
                    "interrupted"
                } else {
                    "failed"
                }
                .into();
                operation.error = Some(error);
            }
            Ok(run) => {
                operation.readiness = run.results;
                for item in &operation.readiness {
                    let runtime = self
                        .runtime
                        .entry_instance(&InstanceKey::new(&operation.lab_id, &item.service_id));
                    operation.results.push(ServiceResult {
                        command_id: item.service_id.clone(),
                        instance_id: Some(item.instance_id.clone()),
                        generation_id: item
                            .evidence
                            .as_ref()
                            .map(|evidence| evidence.generation_id.clone()),
                        lab_id: Some(operation.lab_id.clone()),
                        network_alias: item
                            .evidence
                            .as_ref()
                            .filter(|evidence| {
                                Some(evidence.generation_id.as_str())
                                    == runtime.generation_id.as_deref()
                            })
                            .and_then(|_| runtime.container.as_ref())
                            .and_then(|evidence| evidence.network_alias.clone()),
                        outcome: if matches!(
                            item.phase,
                            NodePhase::Failed | NodePhase::Blocked | NodePhase::Cancelled
                        ) {
                            "failed"
                        } else {
                            "started"
                        }
                        .into(),
                        status: runtime.status,
                        message: item.cause.as_ref().map(|cause| cause.code.clone()),
                    });
                }
                let failures = operation
                    .results
                    .iter()
                    .filter(|item| item.outcome == "failed")
                    .count();
                operation.state = if released
                    && operation
                        .readiness
                        .iter()
                        .any(|item| item.phase == NodePhase::Cancelled)
                {
                    operation.error = Some(AppError::new(
                        "READINESS_CANCELLED",
                        "The activation was released during startup",
                    ));
                    "interrupted"
                } else if failures == 0 {
                    "succeeded"
                } else if failures == operation.results.len() {
                    "failed"
                } else {
                    "partial"
                }
                .into();
            }
        }
        if let Some(activation) = data.activations.get_mut(&activation_id) {
            if activation.state == "starting" {
                activation.state = if activation.service_ids.is_empty() {
                    "stopped"
                } else if operation.state == "succeeded" {
                    "active"
                } else {
                    "partial"
                }
                .into();
            }
        }
        self.checkpoint(&mut data, &operation);
    }

    async fn prepare_readiness_backend(
        self: &Arc<Self>,
        operation: &Operation,
        graph: &ExecutionGraph,
        cancelled: tokio::sync::watch::Receiver<bool>,
    ) -> Result<ApplicationReadiness, AppError> {
        let (revision, config, selected, probe_slots, launch_slots) = {
            let data = self.data.lock().unwrap();
            let desired = data.lab_start_selections(&operation.lab_id)?;
            let selected: BTreeMap<_, _> = graph
                .nodes
                .keys()
                .filter_map(|id| {
                    let key = InstanceKey::new(&operation.lab_id, id);
                    data.selected_standard_worktree(
                        &data.definitions,
                        operation.target.as_ref(),
                        &key,
                        desired.get(id),
                    )
                    .map(|(binding, evidence)| (id.clone(), (binding.to_owned(), evidence)))
                })
                .collect();
            (
                data.config_revision,
                data.config.clone(),
                selected,
                Arc::clone(&data.readiness_probe_slots),
                Arc::clone(&data.readiness_launch_slots),
            )
        };
        let mut inputs = BTreeMap::new();
        for id in &graph.start_order {
            if *cancelled.borrow() {
                return Err(AppError::new(
                    "READINESS_CANCELLED",
                    "The activation was released before launch",
                ));
            }
            let _slot = launch_slots.acquire().await.map_err(|_| {
                AppError::new("READINESS_CANCELLED", "The readiness worker is unavailable")
            })?;
            let input = match graph.nodes[id].kind {
                NodeKind::Remote => PreparedNode::Remote,
                NodeKind::Container => {
                    let (engine, image, artifact) = self
                        .prepare_container_start(&operation.lab_id, id)
                        .await
                        .ok_or_else(|| {
                            AppError::new("BINDING_UNRESOLVED", "Missing container binding")
                        })??;
                    PreparedNode::Container(engine, image, artifact)
                }
                NodeKind::Process => {
                    let isolated = self
                        .data
                        .lock()
                        .unwrap()
                        .isolated_process_binding(&operation.lab_id, id)?;
                    if let Some(declaration) = isolated {
                        let key = InstanceKey::new(&operation.lab_id, id);
                        let (selected_override, desired) = {
                            let data = self.data.lock().unwrap();
                            (
                                data.binding_overrides.get(&key).cloned(),
                                data.lab_records
                                    .desired_selections(&operation.lab_id)
                                    .map_err(super::lab_application::lab_error)?,
                            )
                        };
                        let current = self.runtime.entry_instance(&key);
                        let frozen = if current.managed {
                            current.worktree
                        } else if selected_override.is_none() {
                            match desired.get(id) {
                                Some(crate::lab_isolation::lab_snapshots::VersionReference::Worktree { binding_id, revision, dirty }) => {
                                    Some(WorktreeEvidence { binding_id: binding_id.clone(), revision: revision.clone(), dirty: *dirty })
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let binding = frozen
                            .as_ref()
                            .map(|evidence| evidence.binding_id.as_str())
                            .or(selected_override.as_deref())
                            .unwrap_or(&declaration.worktree_binding_id);
                        {
                            let data = self.data.lock().unwrap();
                            let (worktree, _, _) = Self::worktree_inputs(&data, id, binding)?;
                            self.ensure_replacement_worktree_root(&data, &key, &worktree)?;
                        }
                        PreparedNode::IsolatedWorktree(
                            self.prepare_binding(
                                id,
                                binding,
                                revision,
                                &operation.id,
                                frozen.as_ref(),
                            )
                            .await?,
                            revision,
                            declaration,
                        )
                    } else if let Some((binding, evidence)) = selected.get(id) {
                        PreparedNode::Worktree(
                            self.prepare_binding(
                                id,
                                binding,
                                revision,
                                &operation.id,
                                evidence.as_ref(),
                            )
                            .await?,
                            revision,
                        )
                    } else {
                        let key = InstanceKey::new(&operation.lab_id, id);
                        let command = &config.commands[id];
                        let project = &config.projects[&command.project_id];
                        let (settings, revision) = self
                            .runtime
                            .prepare_process_start(&key, command, project)
                            .map_err(|_| {
                                AppError::new(
                                    "BINDING_UNRESOLVED",
                                    "The approved process settings could not be resolved",
                                )
                            })?;
                        PreparedNode::Process(settings, revision)
                    }
                }
            };
            inputs.insert(
                id.clone(),
                input.with_one_shot(graph.nodes[id].policy.one_shot),
            );
        }
        Ok(ApplicationReadiness {
            app: self.clone(),
            lab_id: operation.lab_id.clone(),
            activation_id: operation.activation_id.clone().unwrap(),
            operation_id: operation.id.clone(),
            revision,
            config,
            inputs,
            cancelled,
            probe_slots,
            launch_slots,
        })
    }
}

#[derive(Clone)]
enum PreparedNode {
    Remote,
    Process(LaunchSettings, u64),
    Worktree(LaunchSettings, u64),
    IsolatedWorktree(
        LaunchSettings,
        u64,
        crate::lab_isolation::process_settings::LabProcessBinding,
    ),
    Container(Arc<LocalDockerImages>, PreparedImage, ImageArtifactRef),
}

impl PreparedNode {
    fn with_one_shot(self, one_shot: bool) -> Self {
        match self {
            Self::Process(settings, revision) => {
                Self::Process(settings.with_one_shot(one_shot), revision)
            }
            Self::Worktree(settings, revision) => {
                Self::Worktree(settings.with_one_shot(one_shot), revision)
            }
            Self::IsolatedWorktree(settings, revision, binding) => {
                Self::IsolatedWorktree(settings.with_one_shot(one_shot), revision, binding)
            }
            node => node,
        }
    }
}

struct ApplicationReadiness {
    app: Arc<HandyApplication>,
    lab_id: String,
    activation_id: String,
    operation_id: String,
    revision: u64,
    config: Config,
    inputs: BTreeMap<String, PreparedNode>,
    cancelled: tokio::sync::watch::Receiver<bool>,
    probe_slots: Arc<tokio::sync::Semaphore>,
    launch_slots: Arc<tokio::sync::Semaphore>,
}

impl ApplicationReadiness {
    async fn revalidate_worktree(
        &self,
        key: &InstanceKey,
        settings: &LaunchSettings,
        revision: u64,
        deadline: TokioInstant,
    ) -> Result<(), LaunchFailure> {
        tokio::time::timeout_at(
            deadline,
            self.app
                .revalidate_worktree_launch(key, settings, revision, &self.operation_id),
        )
        .await
        .map_err(|_| failed_launch("OPERATION_DEADLINE"))?
        .map_err(|_| failed_launch("BINDING_CHANGED"))?;
        if *self.cancelled.borrow() {
            return Err(failed_launch("READINESS_CANCELLED"));
        }
        Ok(())
    }
}

impl ReadinessBackend for ApplicationReadiness {
    fn launch<'a>(
        &'a self,
        node: &'a GraphNode,
        deadline: TokioInstant,
    ) -> ReadinessTask<'a, Result<LaunchAcknowledgement, LaunchFailure>> {
        Box::pin(async move {
            let key = InstanceKey::new(&self.lab_id, &node.service_id);
            let _turn = self
                .app
                .wait_for_launch_turn(&key, &self.activation_id, deadline)
                .await?;
            let lock = self.app.instance_lifecycle_lock(&key);
            let _guard = tokio::time::timeout_at(deadline, lock.lock())
                .await
                .map_err(|_| failed_launch("OPERATION_DEADLINE"))?;
            let _slot = tokio::time::timeout_at(deadline, self.launch_slots.acquire())
                .await
                .map_err(|_| failed_launch("OPERATION_DEADLINE"))?
                .map_err(|_| failed_launch("READINESS_CANCELLED"))?;
            {
                let data = self.app.data.lock().unwrap();
                if *self.cancelled.borrow() || data.closing || data.config_revision != self.revision
                {
                    return Err(failed_launch("READINESS_CANCELLED"));
                }
            }
            let command = &self.config.commands[&node.service_id];
            let project = &self.config.projects[&command.project_id];
            let previous_generation = self.app.runtime.entry_instance(&key).generation_id;
            let launched = match self.inputs[&node.service_id].clone() {
                PreparedNode::Remote => {
                    return Ok(LaunchAcknowledgement {
                        evidence: LaunchEvidence {
                            generation_id: self.activation_id.clone(),
                            worktree_revision: None,
                            image_id: None,
                        },
                        acquired: false,
                    })
                }
                PreparedNode::Process(settings, revision) => {
                    let (current, current_revision) = self
                        .app
                        .runtime
                        .prepare_process_start(&key, command, project)
                        .map_err(|_| failed_launch("BINDING_CHANGED"))?;
                    if revision != current_revision
                        || !settings.matches(&current.with_one_shot(settings.one_shot()))
                    {
                        return Err(failed_launch("BINDING_CHANGED"));
                    }
                    self.app
                        .runtime
                        .start_prepared_process(&key, settings, revision, command, project)
                        .await
                }
                PreparedNode::Worktree(settings, revision) => {
                    self.revalidate_worktree(&key, &settings, revision, deadline)
                        .await?;
                    self.app
                        .runtime
                        .start_with_settings(&key, settings, revision, false)
                        .await
                }
                PreparedNode::IsolatedWorktree(settings, revision, declaration) => {
                    self.revalidate_worktree(&key, &settings, revision, deadline)
                        .await?;
                    self.app
                        .start_isolated_worktree(
                            &key,
                            settings,
                            revision,
                            &declaration,
                            &node.policy.dependencies,
                            &self.activation_id,
                        )
                        .await
                }
                PreparedNode::Container(engine, image, artifact) => {
                    let result = self
                        .app
                        .launch_configured_container(
                            &key,
                            engine,
                            image,
                            &artifact,
                            node.policy.one_shot,
                        )
                        .await;
                    if matches!(&result, Ok(StartDisposition::Managed)) {
                        self.app
                            .record_started_image(&self.lab_id, &node.service_id, artifact);
                    }
                    result
                }
            };
            let entry = self.app.runtime.entry_instance(&key);
            let acquired = entry.managed
                && entry.generation_id.is_some()
                && (matches!(&launched, Ok(StartDisposition::Managed))
                    || (launched.is_err() && entry.generation_id != previous_generation));
            let evidence = LaunchEvidence {
                generation_id: entry
                    .generation_id
                    .clone()
                    .unwrap_or_else(|| self.activation_id.clone()),
                worktree_revision: entry.worktree.map(|evidence| evidence.revision),
                image_id: entry.container.map(|container| container.image_id),
            };
            if acquired || matches!(&launched, Ok(StartDisposition::Observed)) {
                let mut data = self.app.data.lock().unwrap();
                if let Some(activation) = data.activations.get_mut(&self.activation_id) {
                    if !activation.service_ids.contains(&node.service_id) {
                        activation.service_ids.push(node.service_id.clone());
                        activation.instance_ids.push(key.encoded());
                    }
                    if acquired {
                        activation
                            .acquired_generations
                            .insert(node.service_id.clone(), evidence.generation_id.clone());
                    } else {
                        activation
                            .observed_service_ids
                            .insert(node.service_id.clone());
                    }
                    let checkpoint = activation.clone();
                    data.dirty_activations
                        .insert(self.activation_id.clone(), checkpoint);
                    let _ = data.flush_receipts();
                    self.app.changes.notify();
                }
            }
            match launched {
                Ok(StartDisposition::Observed)
                    if node.policy.probe.is_some() || node.policy.one_shot =>
                {
                    Err(failed_launch("EXTERNAL_INSTANCE"))
                }
                Ok(_) => Ok(LaunchAcknowledgement { evidence, acquired }),
                Err(error) => {
                    let code =
                        error
                            .split_once(':')
                            .map_or("START_FAILED", |(code, _)| match code {
                                "INVALID_CONNECTIVITY" => "INVALID_CONNECTIVITY",
                                "LAB_ALIAS_CONFLICT" => "LAB_ALIAS_CONFLICT",
                                "LAB_PEER_NOT_APPROVED" => "LAB_PEER_NOT_APPROVED",
                                "LAB_NETWORK_UNAVAILABLE" => "LAB_NETWORK_UNAVAILABLE",
                                "LAB_NETWORK_MEMBER_UNVERIFIED" => "LAB_NETWORK_MEMBER_UNVERIFIED",
                                "LAB_NETWORK_CLEANUP_PENDING" => "LAB_NETWORK_CLEANUP_PENDING",
                                "LAB_NETWORK_MANIFEST_CONFLICT" => "LAB_NETWORK_MANIFEST_CONFLICT",
                                "LOCAL_INPUT_CHANGED" => "LOCAL_INPUT_CHANGED",
                                "LOCAL_INPUT_UNAVAILABLE" => "LOCAL_INPUT_UNAVAILABLE",
                                "IMAGE_MOUNTS_UNAPPROVED" => "IMAGE_MOUNTS_UNAPPROVED",
                                "IMAGE_MOUNTS_RETAINED" => "IMAGE_MOUNTS_RETAINED",
                                "LOCAL_INPUT_APPROVAL_REQUIRED" => "LOCAL_INPUT_APPROVAL_REQUIRED",
                                "LOCAL_GATEWAY_PORT_UNAVAILABLE" => {
                                    "LOCAL_GATEWAY_PORT_UNAVAILABLE"
                                }
                                "LOCAL_GATEWAY_UNSUPPORTED" => "LOCAL_GATEWAY_UNSUPPORTED",
                                "LOCAL_VOLUME_OCCUPIED" => "LOCAL_VOLUME_OCCUPIED",
                                "LOCAL_VOLUME_UNVERIFIED" => "LOCAL_VOLUME_UNVERIFIED",
                                "LOCAL_VOLUME_UNCONFIRMED" => "LOCAL_VOLUME_UNCONFIRMED",
                                "BINDING_UNRESOLVED" => "BINDING_UNRESOLVED",
                                _ => "START_FAILED",
                            });
                    Err(LaunchFailure {
                        cause: failure(code),
                        cleanup: acquired.then_some(evidence),
                    })
                }
            }
        })
    }

    fn lifecycle<'a>(
        &'a self,
        node: &'a GraphNode,
        generation: &'a str,
    ) -> ReadinessTask<'a, LifecycleObservation> {
        Box::pin(async move {
            let entry = self
                .app
                .runtime
                .entry_instance(&InstanceKey::new(&self.lab_id, &node.service_id));
            if node.kind == NodeKind::Remote {
                return LifecycleObservation::Running;
            }
            if entry.generation_id.as_deref() != Some(generation)
                && !(generation == self.activation_id
                    && entry.generation_id.is_none()
                    && entry.status == ProcessStatus::Running)
            {
                return LifecycleObservation::Superseded;
            }
            match entry.status {
                ProcessStatus::Completed => LifecycleObservation::ExitedSuccessfully,
                ProcessStatus::Failed => LifecycleObservation::ExitedUnsuccessfully,
                ProcessStatus::Stopping | ProcessStatus::Stopped => {
                    LifecycleObservation::Superseded
                }
                _ => LifecycleObservation::Running,
            }
        })
    }

    fn probe<'a>(
        &'a self,
        node: &'a GraphNode,
        generation: &'a str,
        probe: &'a ReadinessProbe,
    ) -> ReadinessTask<'a, Result<bool, NodeFailure>> {
        Box::pin(async move {
            let key = InstanceKey::new(&self.lab_id, &node.service_id);
            if node.kind == NodeKind::Remote {
                let _slot = self
                    .probe_slots
                    .acquire()
                    .await
                    .map_err(|_| failure("READINESS_CANCELLED"))?;
                return Ok(probe_once(&self.app, &key, generation, probe).await);
            }
            let epoch = self.app.data.lock().unwrap().readiness_probe_epoch;
            let mut samples =
                self.app
                    .generation_probe(&key, generation, probe, node.policy.timing);
            let sample = samples
                .wait_for(|sample| sample.is_some_and(|(observed, _)| observed == epoch))
                .await
                .map_err(|_| failure("GENERATION_SUPERSEDED"))?;
            Ok(sample.is_some_and(|(_, ready)| ready))
        })
    }

    fn release<'a>(
        &'a self,
        _node: &'a GraphNode,
        _deadline: TokioInstant,
    ) -> ReadinessTask<'a, Result<(), NodeFailure>> {
        Box::pin(async { Err(failure("USE_RELEASE_OPERATION")) })
    }
}

impl Data {
    pub(super) fn finish_readiness_turns(&mut self, activation: &str) {
        self.readiness_turns.retain(|_, turn| {
            turn.retain(|id| id != activation);
            !turn.is_empty()
        });
    }
}

struct LaunchTurn<'a> {
    app: &'a HandyApplication,
    key: InstanceKey,
    activation: &'a str,
}

impl Drop for LaunchTurn<'_> {
    fn drop(&mut self) {
        let mut data = self.app.data.lock().unwrap();
        if let Some(turn) = data.readiness_turns.get_mut(&self.key) {
            turn.retain(|id| id != self.activation);
            if turn.is_empty() {
                data.readiness_turns.remove(&self.key);
            }
            self.app.changes.notify();
        }
    }
}

async fn probe_once(
    app: &HandyApplication,
    key: &InstanceKey,
    generation: &str,
    probe: &ReadinessProbe,
) -> bool {
    match probe {
        ReadinessProbe::Tcp { host, port } => {
            match app.scoped_tcp_probe(key, generation, *host, *port) {
                Some((endpoint, false)) => tokio::net::TcpStream::connect(endpoint).await.is_ok(),
                Some((endpoint, true)) => {
                    let Some(before) = app.owned_tcp_proof(key, generation, endpoint).await else {
                        return false;
                    };
                    if tokio::net::TcpStream::connect(endpoint).await.is_err() {
                        return false;
                    }
                    app.owned_tcp_proof(key, generation, endpoint)
                        .await
                        .as_ref()
                        == Some(&before)
                }
                None => false,
            }
        }
        ReadinessProbe::Http { endpoint_id } => app
            .observe_local_readiness_endpoint(endpoint_id, key, generation)
            .await
            .is_ok_and(|value| (200..300).contains(&value.status_code)),
        ReadinessProbe::Remote { endpoint_id } => app
            .observe_approved_endpoint(endpoint_id)
            .await
            .is_ok_and(|value| (200..300).contains(&value.status_code)),
        ReadinessProbe::Command => app
            .runtime
            .probe_generation(key, generation)
            .await
            .unwrap_or(false),
    }
}

async fn monitor_generation(
    owner: std::sync::Weak<HandyApplication>,
    monitor_key: (InstanceKey, String),
    probe: ReadinessProbe,
    timing: dependency_graph::ReadinessTiming,
    slots: Arc<tokio::sync::Semaphore>,
    mut changes: tokio::sync::broadcast::Receiver<crate::events::Change>,
    sender: tokio::sync::watch::Sender<Option<(u64, bool)>>,
) {
    let (key, generation) = &monitor_key;
    let attempt = std::time::Duration::from_millis(timing.attempt_ms);
    let interval = std::time::Duration::from_millis(timing.interval_ms);
    let mut previously_healthy = false;
    loop {
        let Some(app) = owner.upgrade() else { break };
        let state = app.probe_state(&app.data.lock().unwrap(), key, generation);
        let epoch = match state {
            ProbeState::Ended => break,
            ProbeState::Paused => {
                drop(app);
                if matches!(
                    changes.recv().await,
                    Err(tokio::sync::broadcast::error::RecvError::Closed)
                ) {
                    break;
                }
                continue;
            }
            ProbeState::Active(epoch) => epoch,
        };
        let sample = tokio::select! {
            sample = bounded_probe(&slots, attempt, probe_once(&app, key, generation, &probe)) => {
                let Some(sample) = sample else { break };
                sample
            }
            _ = probe_state_changed(&owner, key, generation, epoch, &mut changes) => continue,
        };
        {
            // Publish only while the epoch and ownership are still current.
            let data = app.data.lock().unwrap();
            if app.probe_state(&data, key, generation) != ProbeState::Active(epoch) {
                continue;
            }
            if sample || previously_healthy {
                app.runtime.mark_probe_health(key, generation, sample);
            }
            previously_healthy |= sample;
            sender.send_replace(Some((epoch, sample)));
        }
        drop(app);
        tokio::select! {
            _ = tokio::time::sleep(interval) => {},
            _ = probe_state_changed(&owner, key, generation, epoch, &mut changes) => {},
        }
    }
    if let Some(app) = owner.upgrade() {
        app.data
            .lock()
            .unwrap()
            .readiness_monitors
            .remove(&monitor_key);
    }
}

async fn bounded_probe(
    slots: &tokio::sync::Semaphore,
    attempt: std::time::Duration,
    probe: impl std::future::Future<Output = bool>,
) -> Option<bool> {
    let _permit = slots.acquire().await.ok()?;
    Some(tokio::time::timeout(attempt, probe).await.unwrap_or(false))
}

async fn probe_state_changed(
    owner: &std::sync::Weak<HandyApplication>,
    key: &InstanceKey,
    generation: &str,
    epoch: u64,
    changes: &mut tokio::sync::broadcast::Receiver<crate::events::Change>,
) {
    loop {
        if !owner.upgrade().is_some_and(|app| {
            app.probe_state(&app.data.lock().unwrap(), key, generation) == ProbeState::Active(epoch)
        }) {
            return;
        }
        if matches!(
            changes.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        ) {
            return;
        }
    }
}

fn has_status_command(record: &crate::definitions::ExecutionRecord) -> bool {
    match &record.execution {
        LocalExecution::Legacy { status, .. } => status
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty()),
        LocalExecution::Process(execution) => execution.status.is_some(),
        LocalExecution::Unresolved => false,
    }
}

fn failure(code: &str) -> NodeFailure {
    NodeFailure {
        code: code.into(),
        prerequisite: None,
    }
}

fn failed_launch(code: &str) -> LaunchFailure {
    LaunchFailure {
        cause: failure(code),
        cleanup: None,
    }
}

fn activation_not_found() -> AppError {
    AppError::new("ACTIVATION_NOT_FOUND", "Unknown activation ID in this lab")
}

fn readiness_undefined() -> AppError {
    AppError::new(
        "READINESS_UNDEFINED",
        "A required service has no readiness probe or one-shot completion",
    )
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[tokio::test]
    async fn a_ready_later_request_waits_for_the_earlier_instance_admission() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let key = InstanceKey::default_for("fixture");
        app.data.lock().unwrap().readiness_turns.insert(
            key.clone(),
            std::collections::VecDeque::from(["first".into(), "second".into()]),
        );
        let deadline = TokioInstant::now() + std::time::Duration::from_secs(5);
        let mut later = Box::pin(app.wait_for_launch_turn(&key, "second", deadline));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut later)
                .await
                .is_err()
        );
        let first = app
            .wait_for_launch_turn(&key, "first", deadline)
            .await
            .unwrap_or_else(|_| panic!("the first admission could not proceed"));
        drop(first);
        assert!(later.await.is_ok());
        assert!(!app.data.lock().unwrap().readiness_turns.contains_key(&key));
        crate::core_tests::close_profile(app, &directory).await;
    }
}

#[cfg(test)]
mod probe_capacity_tests {
    use super::bounded_probe;
    use std::sync::Arc;
    use tokio::sync::Semaphore;
    use tokio::time::{sleep, Duration, Instant};

    #[tokio::test(start_paused = true)]
    async fn probe_worker_queue_does_not_consume_the_network_attempt_budget() {
        let slots = Arc::new(Semaphore::new(1));
        let held = Arc::clone(&slots).acquire_owned().await.unwrap();
        let release_after = Duration::from_secs(2);
        let started = Instant::now();
        let occupier = tokio::spawn(async move {
            sleep(release_after).await;
            drop(held);
        });
        let result = bounded_probe(&slots, Duration::from_millis(100), async {
            sleep(Duration::from_millis(20)).await;
            true
        })
        .await;
        occupier.await.unwrap();

        assert_eq!(result, Some(true));
        assert!(started.elapsed() >= release_after);
    }
}
