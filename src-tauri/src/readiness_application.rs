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
        let mut preview =
            self.create_definition_preview(&mut data, next, vec![target], &Actor::desktop())?;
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
        validate_lab(lab_id)?;
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        self.plan_graph_inner(&data, &data.definitions, target, lab_id, true)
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
        if definitions.definitions.readiness.is_empty() && !isolated {
            return Ok(None);
        }
        let graph = self.plan_graph_inner(data, definitions, target, lab_id, strict)?;
        Ok((isolated
            || graph
                .nodes
                .values()
                .any(|node| node.policy != ReadinessPolicy::default()))
        .then_some(graph))
    }

    fn plan_graph_inner(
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
                let blocker = if isolation.is_err() {
                    Some(PreflightFailure::BindingMissing)
                } else if endpoint
                    .is_some_and(|id| !definitions.local.approved_endpoints.contains_key(id))
                {
                    Some(PreflightFailure::EndpointUnapproved)
                } else if strict && kind != NodeKind::Remote && !record.approved() {
                    Some(PreflightFailure::ExecutionUnapproved)
                } else if strict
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
        dependency_graph::plan_graph(requested, &inventory, &occupied).map_err(|issue| {
            let code = match &issue {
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

    pub(super) async fn execute_readiness(
        self: Arc<Self>,
        mut operation: Operation,
        graph: ExecutionGraph,
    ) {
        let activation_id = operation.activation_id.clone().unwrap();
        let cancelled = {
            let mut data = self.data.lock().unwrap();
            if data.closing {
                operation.state = "interrupted".into();
                operation.error = Some(AppError::new(
                    "SHUTTING_DOWN",
                    "Queued operation was not executed",
                ));
                if let Some(activation) = data.activations.get_mut(&activation_id) {
                    activation.state = "interrupted".into();
                }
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
        let result = if *cancelled.borrow() {
            Err(AppError::new(
                "READINESS_CANCELLED",
                "The activation was released before launch",
            ))
        } else {
            match tokio::time::timeout_at(
                budget,
                self.prepare_readiness_backend(&operation, &graph, cancelled.clone()),
            )
            .await
            {
                Ok(Ok(backend)) => Ok(readiness_scheduler::execute(
                    &graph,
                    Arc::new(backend),
                    cancelled,
                    budget,
                    |result| {
                        if result.phase == NodePhase::Failed {
                            if let Some(evidence) = &result.evidence {
                                self.runtime.mark_probe_health(
                                    &InstanceKey::new(&operation.lab_id, &result.service_id),
                                    &evidence.generation_id,
                                    false,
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
                Ok(Err(error)) => Err(error),
                Err(_) => Err(AppError::new(
                    "OPERATION_DEADLINE",
                    "Dependency preflight exceeded its deadline",
                )),
            }
        };
        let mut data = self.data.lock().unwrap();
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
        let (revision, config, selected, probe_slots) = {
            let data = self.data.lock().unwrap();
            let defaults = operation
                .target
                .as_ref()
                .filter(|target| target.kind == TargetKind::Group)
                .and_then(|target| data.definitions.local.bindings.recipes.get(&target.id));
            let selected: BTreeMap<_, _> = graph
                .nodes
                .keys()
                .filter_map(|id| {
                    let slot = &data.definitions.definitions.services[id].root_slot;
                    data.binding_overrides
                        .get(&InstanceKey::new(&operation.lab_id, id))
                        .or_else(|| defaults.and_then(|bindings| bindings.get(slot)))
                        .or_else(|| data.definitions.local.bindings.services.get(id))
                        .map(|binding| (id.clone(), binding.clone()))
                })
                .collect();
            (
                data.config_revision,
                data.config.clone(),
                selected,
                Arc::clone(&data.readiness_probe_slots),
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
                        let desired = self
                            .data
                            .lock()
                            .unwrap()
                            .lab_records
                            .desired_selections(&operation.lab_id)
                            .map_err(super::lab_application::lab_error)?;
                        let frozen = match desired.get(id) {
                            Some(
                                crate::lab_isolation::lab_snapshots::VersionReference::Worktree {
                                    binding_id,
                                    revision,
                                    dirty,
                                },
                            ) => Some(WorktreeEvidence {
                                binding_id: binding_id.clone(),
                                revision: revision.clone(),
                                dirty: *dirty,
                            }),
                            _ => None,
                        };
                        let binding = frozen
                            .as_ref()
                            .map_or(declaration.worktree_binding_id.as_str(), |evidence| {
                                &evidence.binding_id
                            });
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
                    } else if let Some(binding) = selected.get(id) {
                        PreparedNode::Worktree(
                            self.prepare_binding(id, binding, revision, &operation.id, None)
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
            inputs.insert(id.clone(), input);
        }
        Ok(ApplicationReadiness {
            app: self.clone(),
            lab_id: operation.lab_id.clone(),
            activation_id: operation.activation_id.clone().unwrap(),
            revision,
            config,
            inputs,
            cancelled,
            probe_slots,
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

struct ApplicationReadiness {
    app: Arc<HandyApplication>,
    lab_id: String,
    activation_id: String,
    revision: u64,
    config: Config,
    inputs: BTreeMap<String, PreparedNode>,
    cancelled: tokio::sync::watch::Receiver<bool>,
    probe_slots: Arc<tokio::sync::Semaphore>,
}

impl ReadinessBackend for ApplicationReadiness {
    fn launch<'a>(
        &'a self,
        node: &'a GraphNode,
        deadline: TokioInstant,
    ) -> ReadinessTask<'a, Result<LaunchAcknowledgement, LaunchFailure>> {
        Box::pin(async move {
            let key = InstanceKey::new(&self.lab_id, &node.service_id);
            let lock = self.app.instance_lifecycle_lock(&key);
            let _guard = tokio::time::timeout_at(deadline, lock.lock())
                .await
                .map_err(|_| failed_launch("OPERATION_DEADLINE"))?;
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
                    self.app
                        .runtime
                        .start_prepared_process(&key, settings, revision, command, project)
                        .await
                }
                PreparedNode::Worktree(settings, revision) => {
                    self.app
                        .runtime
                        .start_with_settings(&key, settings, revision, false)
                        .await
                }
                PreparedNode::IsolatedWorktree(settings, revision, declaration) => {
                    self.app
                        .start_isolated_worktree(
                            &key,
                            settings,
                            revision,
                            &declaration,
                            &self.activation_id,
                        )
                        .await
                }
                PreparedNode::Container(engine, image, artifact) => {
                    let result = self
                        .app
                        .runtime
                        .launch_container(&key, engine, image, self.app.runtime.environment.clone())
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
                Err(_) => Err(LaunchFailure {
                    cause: failure("START_FAILED"),
                    cleanup: acquired.then_some(evidence),
                }),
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
            let _slot = self
                .probe_slots
                .acquire()
                .await
                .map_err(|_| failure("READINESS_CANCELLED"))?;
            let good = match probe {
                ReadinessProbe::Tcp { host, port } => {
                    tokio::net::TcpStream::connect((*host, *port)).await.is_ok()
                }
                ReadinessProbe::Http { endpoint_id } | ReadinessProbe::Remote { endpoint_id } => {
                    self.app
                        .observe_approved_endpoint(endpoint_id)
                        .await
                        .is_ok_and(|value| (200..300).contains(&value.status_code))
                }
                ReadinessProbe::Command => self
                    .app
                    .runtime
                    .probe_generation(&key, generation)
                    .await
                    .map_err(|_| failure("GENERATION_SUPERSEDED"))?,
            };
            if good {
                self.app.runtime.mark_probe_health(&key, generation, true);
            }
            Ok(good)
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

fn has_status_command(record: &crate::definitions::ExecutionRecord) -> bool {
    match &record.execution {
        LocalExecution::Legacy { status, .. } => status
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty()),
        LocalExecution::Process(execution) => execution.status.is_some(),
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
