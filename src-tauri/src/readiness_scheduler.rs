use super::dependency_graph::{
    DependencyCondition, ExecutionGraph, GraphNode, NodeKind, ReadinessProbe,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{self, Duration, Instant};

const OPERATION_LIMIT: Duration = Duration::from_secs(300);
const PROBE_LIMIT: usize = 16;

pub type ReadinessTask<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchEvidence {
    pub generation_id: String,
    pub worktree_revision: Option<String>,
    pub image_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodePhase {
    Waiting,
    Starting,
    Started,
    Ready,
    Completed,
    Failed,
    Blocked,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeFailure {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prerequisite: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeResult {
    pub service_id: String,
    pub instance_id: String,
    pub phase: NodePhase,
    pub elapsed_ms: u64,
    pub evidence: Option<LaunchEvidence>,
    pub cause: Option<NodeFailure>,
}

pub struct LaunchAcknowledgement {
    pub evidence: LaunchEvidence,
    /// Remote observation confers no cleanup authority.
    pub acquired: bool,
}

pub struct LaunchFailure {
    pub cause: NodeFailure,
    pub cleanup: Option<LaunchEvidence>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecycleObservation {
    Running,
    ExitedSuccessfully,
    ExitedUnsuccessfully,
    Superseded,
}

/// The backend owns admission order and durable acquisition. Cancellation of
/// the waiting future cannot erase cleanup duty after a native side effect.
pub trait ReadinessBackend: Send + Sync + 'static {
    fn launch<'a>(
        &'a self,
        node: &'a GraphNode,
        deadline: Instant,
    ) -> ReadinessTask<'a, Result<LaunchAcknowledgement, LaunchFailure>>;

    fn lifecycle<'a>(
        &'a self,
        node: &'a GraphNode,
        generation: &'a str,
    ) -> ReadinessTask<'a, LifecycleObservation>;

    fn probe<'a>(
        &'a self,
        node: &'a GraphNode,
        generation: &'a str,
        probe: &'a ReadinessProbe,
    ) -> ReadinessTask<'a, Result<bool, NodeFailure>>;

    fn release<'a>(
        &'a self,
        node: &'a GraphNode,
        deadline: Instant,
    ) -> ReadinessTask<'a, Result<(), NodeFailure>>;
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessRun {
    pub results: Vec<NodeResult>,
    pub acquired: BTreeSet<String>,
}

struct NodeState {
    result: NodeResult,
    started: bool,
    ready: bool,
    finished: bool,
    acquired: bool,
}

impl NodeState {
    fn fulfills(&self, condition: DependencyCondition) -> bool {
        match condition {
            DependencyCondition::Started => self.started,
            DependencyCondition::Ready => self.ready,
            DependencyCondition::Completed => self.result.phase == NodePhase::Completed,
        }
    }
}

enum Event {
    Launch(String, Result<LaunchAcknowledgement, LaunchFailure>),
    Observe(String, Instant, Result<NodePhase, NodeFailure>),
}

pub async fn execute(
    graph: &ExecutionGraph,
    backend: Arc<impl ReadinessBackend>,
    mut cancelled: watch::Receiver<bool>,
    requested_deadline: Instant,
    mut publish: impl FnMut(&NodeResult),
) -> ReadinessRun {
    let started_at = Instant::now();
    let deadline = requested_deadline.min(started_at + OPERATION_LIMIT);
    let mut state: BTreeMap<_, _> = graph
        .nodes
        .iter()
        .map(|(id, node)| {
            (
                id.clone(),
                NodeState {
                    result: NodeResult {
                        service_id: id.clone(),
                        instance_id: node.instance_id.clone(),
                        phase: NodePhase::Waiting,
                        elapsed_ms: 0,
                        evidence: None,
                        cause: None,
                    },
                    started: false,
                    ready: false,
                    finished: false,
                    acquired: false,
                },
            )
        })
        .collect();
    let mut active_launch: Option<tokio::task::JoinHandle<Event>> = None;
    let mut running_probes = 0;
    let mut observers = VecDeque::new();
    let mut work = JoinSet::new();
    let mut cancellation_open = true;

    loop {
        let stop = if *cancelled.borrow_and_update() {
            Some("READINESS_CANCELLED")
        } else if Instant::now() >= deadline {
            Some("OPERATION_DEADLINE")
        } else {
            None
        };
        if let Some(code) = stop {
            work.abort_all();
            // An already admitted launch may have created a cleanup duty. Wait for its
            // bounded native result before publishing the operation as terminal.
            if let Some(admitted) = active_launch.take() {
                if let Ok(Event::Launch(id, result)) = admitted.await {
                    let item = state.get_mut(&id).unwrap();
                    match result {
                        Ok(acknowledgement) => {
                            item.acquired = acknowledgement.acquired;
                            item.result.evidence = Some(acknowledgement.evidence);
                        }
                        Err(error) => {
                            item.acquired = error.cleanup.is_some();
                            item.result.evidence = error.cleanup;
                        }
                    }
                }
            }
            for item in state.values_mut().filter(|item| !item.finished) {
                update(
                    item,
                    NodePhase::Cancelled,
                    Some(failure(code)),
                    started_at,
                    &mut publish,
                );
            }
            break;
        }

        for id in &graph.start_order {
            if state[id].result.phase != NodePhase::Waiting {
                continue;
            }
            let mut eligible = true;
            let mut blocked_by = None;
            for edge in graph.edges.iter().filter(|edge| edge.service_id == *id) {
                let prerequisite = &state[&edge.prerequisite];
                if !prerequisite.fulfills(edge.condition) {
                    eligible = false;
                    if prerequisite.finished {
                        blocked_by = Some(edge.prerequisite.clone());
                        break;
                    }
                }
            }
            if let Some(prerequisite) = blocked_by {
                let item = state.get_mut(id).unwrap();
                item.finished = true;
                update(
                    item,
                    NodePhase::Blocked,
                    Some(NodeFailure {
                        code: "DEPENDENCY_BLOCKED".into(),
                        prerequisite: Some(prerequisite),
                    }),
                    started_at,
                    &mut publish,
                );
            } else if eligible && active_launch.is_none() {
                update(
                    state.get_mut(id).unwrap(),
                    NodePhase::Starting,
                    None,
                    started_at,
                    &mut publish,
                );
                let node = graph.nodes[id].clone();
                let backend = backend.clone();
                let launch_id = node.service_id.clone();
                active_launch = Some(tokio::spawn(async move {
                    Event::Launch(launch_id, backend.launch(&node, deadline).await)
                }));
            }
        }

        while running_probes < PROBE_LIMIT {
            let Some((id, service_deadline)) = observers.pop_front() else {
                break;
            };
            let node = graph.nodes[&id].clone();
            let item = &state[&id];
            let generation = item.result.evidence.as_ref().unwrap().generation_id.clone();
            let already_ready = item.ready;
            let backend = backend.clone();
            running_probes += 1;
            work.spawn(async move {
                let result = observe(
                    backend.as_ref(),
                    &node,
                    &generation,
                    already_ready,
                    service_deadline,
                )
                .await;
                Event::Observe(node.service_id, service_deadline, result)
            });
        }

        if state.values().all(|item| item.finished) {
            break;
        }
        if work.is_empty() && active_launch.is_none() {
            mark_interrupted(&mut state, "SCHEDULER_STALLED", started_at, &mut publish);
            break;
        }
        let event = tokio::select! {
            result = async { active_launch.as_mut().unwrap().await }, if active_launch.is_some() => {
                active_launch = None;
                Some(result)
            }
            result = work.join_next(), if !work.is_empty() => result,
            changed = cancelled.changed(), if cancellation_open => {
                cancellation_open = changed.is_ok();
                continue;
            }
            _ = time::sleep_until(deadline) => continue,
        };
        match event {
            Some(Ok(Event::Launch(id, result))) => {
                let item = state.get_mut(&id).unwrap();
                match result {
                    Ok(launch) => {
                        item.result.evidence = Some(launch.evidence);
                        item.started = true;
                        item.acquired = launch.acquired;
                        let node = &graph.nodes[&id];
                        item.finished = !node.policy.one_shot && node.policy.probe.is_none();
                        if !item.finished {
                            let node_deadline = deadline.min(
                                Instant::now()
                                    + Duration::from_millis(node.policy.timing.deadline_ms),
                            );
                            observers.push_back((id, node_deadline));
                        }
                        update(item, NodePhase::Started, None, started_at, &mut publish);
                    }
                    Err(error) => {
                        item.acquired = error.cleanup.is_some();
                        item.result.evidence = error.cleanup;
                        item.finished = true;
                        update(
                            item,
                            NodePhase::Failed,
                            Some(error.cause),
                            started_at,
                            &mut publish,
                        );
                    }
                }
            }
            Some(Ok(Event::Observe(id, service_deadline, result))) => {
                running_probes -= 1;
                let item = state.get_mut(&id).unwrap();
                match result {
                    Ok(NodePhase::Ready) => {
                        item.ready = true;
                        item.finished = !graph.nodes[&id].policy.one_shot;
                        if !item.finished {
                            observers.push_back((id, service_deadline));
                        }
                        update(item, NodePhase::Ready, None, started_at, &mut publish);
                    }
                    Ok(phase) => {
                        item.finished = true;
                        update(item, phase, None, started_at, &mut publish);
                    }
                    Err(error) => {
                        item.finished = true;
                        update(
                            item,
                            NodePhase::Failed,
                            Some(error),
                            started_at,
                            &mut publish,
                        );
                    }
                }
            }
            _ => {
                mark_interrupted(
                    &mut state,
                    "READINESS_WORKER_INTERRUPTED",
                    started_at,
                    &mut publish,
                );
                work.abort_all();
                break;
            }
        }
    }

    let acquired = state
        .iter()
        .filter_map(|(id, item)| item.acquired.then(|| id.clone()))
        .collect();
    let results = graph
        .start_order
        .iter()
        .map(|id| state.remove(id).unwrap().result)
        .collect();
    ReadinessRun { results, acquired }
}

async fn observe(
    backend: &impl ReadinessBackend,
    node: &GraphNode,
    generation: &str,
    already_ready: bool,
    deadline: Instant,
) -> Result<NodePhase, NodeFailure> {
    let timing = node.policy.timing;
    loop {
        let attempt = deadline.min(Instant::now() + Duration::from_millis(timing.attempt_ms));
        if Instant::now() >= deadline {
            return Err(failure("READINESS_DEADLINE"));
        }
        let result = time::timeout_at(attempt, async {
            if node.kind != NodeKind::Remote {
                if let Some(result) = lifecycle_terminal(
                    backend.lifecycle(node, generation).await,
                    node.policy.one_shot,
                ) {
                    return Some(result);
                }
            }
            let probe = node.policy.probe.as_ref().filter(|_| !already_ready)?;
            match backend.probe(node, generation, probe).await {
                Ok(true) => {
                    // A passing probe from an obsolete generation confers no readiness.
                    lifecycle_terminal(
                        backend.lifecycle(node, generation).await,
                        node.policy.one_shot,
                    )
                    .or(Some(Ok(NodePhase::Ready)))
                }
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            }
        })
        .await;
        if let Ok(Some(outcome)) = result {
            return outcome;
        }
        time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(timing.interval_ms)))
            .await;
    }
}

fn lifecycle_terminal(
    observation: LifecycleObservation,
    one_shot: bool,
) -> Option<Result<NodePhase, NodeFailure>> {
    match observation {
        LifecycleObservation::Running => None,
        LifecycleObservation::ExitedSuccessfully if one_shot => Some(Ok(NodePhase::Completed)),
        LifecycleObservation::ExitedSuccessfully => Some(Err(failure("EXITED_BEFORE_READY"))),
        LifecycleObservation::ExitedUnsuccessfully => Some(Err(failure("PROCESS_FAILED"))),
        LifecycleObservation::Superseded => Some(Err(failure("GENERATION_SUPERSEDED"))),
    }
}

fn failure(code: &'static str) -> NodeFailure {
    NodeFailure {
        code: code.into(),
        prerequisite: None,
    }
}

fn update(
    item: &mut NodeState,
    phase: NodePhase,
    cause: Option<NodeFailure>,
    started_at: Instant,
    publish: &mut impl FnMut(&NodeResult),
) {
    item.result.phase = phase;
    item.result.cause = cause;
    item.result.elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    publish(&item.result);
}

fn mark_interrupted(
    state: &mut BTreeMap<String, NodeState>,
    code: &'static str,
    started_at: Instant,
    publish: &mut impl FnMut(&NodeResult),
) {
    for item in state.values_mut().filter(|item| !item.finished) {
        update(
            item,
            NodePhase::Failed,
            Some(failure(code)),
            started_at,
            publish,
        );
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseOutcome {
    pub service_id: String,
    pub phase: &'static str,
    pub cause: Option<NodeFailure>,
}

/// The backend checks other activations before releasing a native resource.
/// Retry with the remaining acquired set to avoid repeating successful cleanup.
pub async fn release(
    graph: &ExecutionGraph,
    acquired: &BTreeSet<String>,
    backend: &impl ReadinessBackend,
    deadline: Instant,
) -> (Vec<ReleaseOutcome>, BTreeSet<String>) {
    let mut remaining = acquired.clone();
    let mut protected = BTreeSet::new();
    let mut results = Vec::new();
    for id in graph
        .release_order
        .iter()
        .filter(|id| acquired.contains(*id))
    {
        if protected.contains(id) {
            results.push(ReleaseOutcome {
                service_id: id.clone(),
                phase: "retained",
                cause: Some(failure("DEPENDENT_CLEANUP_PENDING")),
            });
            continue;
        }
        let outcome = if Instant::now() >= deadline {
            Err(failure("CLEANUP_DEADLINE"))
        } else {
            time::timeout_at(deadline, backend.release(&graph.nodes[id], deadline))
                .await
                .unwrap_or_else(|_| Err(failure("CLEANUP_DEADLINE")))
        };
        match outcome {
            Ok(()) => {
                remaining.remove(id);
                results.push(ReleaseOutcome {
                    service_id: id.clone(),
                    phase: "released",
                    cause: None,
                });
            }
            Err(error) => {
                protected.extend(graph.protected_prerequisites(&BTreeSet::from([id.clone()])));
                results.push(ReleaseOutcome {
                    service_id: id.clone(),
                    phase: "failed",
                    cause: Some(error),
                });
            }
        }
    }
    (results, remaining)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependency_graph::{plan_graph, DependencyEdge, ReadinessPolicy};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FixtureBackend {
        calls: Mutex<Vec<String>>,
        db_ready_at: Option<Instant>,
        db_probe_entered: Option<Arc<tokio::sync::Notify>>,
        db_generation_current: Option<Arc<std::sync::atomic::AtomicBool>>,
    }

    impl ReadinessBackend for FixtureBackend {
        fn launch<'a>(
            &'a self,
            node: &'a GraphNode,
            _deadline: Instant,
        ) -> ReadinessTask<'a, Result<LaunchAcknowledgement, LaunchFailure>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("start:{}", node.service_id));
                Ok(LaunchAcknowledgement {
                    evidence: LaunchEvidence {
                        generation_id: format!("gen-{}", node.service_id),
                        worktree_revision: None,
                        image_id: None,
                    },
                    acquired: true,
                })
            })
        }

        fn lifecycle<'a>(
            &'a self,
            node: &'a GraphNode,
            _generation: &'a str,
        ) -> ReadinessTask<'a, LifecycleObservation> {
            Box::pin(async move {
                if node.service_id == "db"
                    && self
                        .db_generation_current
                        .as_ref()
                        .is_some_and(|current| !current.load(std::sync::atomic::Ordering::SeqCst))
                {
                    LifecycleObservation::Superseded
                } else if node.policy.one_shot {
                    LifecycleObservation::ExitedSuccessfully
                } else {
                    LifecycleObservation::Running
                }
            })
        }

        fn probe<'a>(
            &'a self,
            node: &'a GraphNode,
            _generation: &'a str,
            _probe: &'a ReadinessProbe,
        ) -> ReadinessTask<'a, Result<bool, NodeFailure>> {
            Box::pin(async move {
                if node.service_id != "db" {
                    return Ok(true);
                }
                if let Some(entered) = &self.db_probe_entered {
                    entered.notify_one();
                }
                if let Some(ready_at) = self.db_ready_at {
                    time::sleep_until(ready_at).await;
                    Ok(true)
                } else {
                    Err(failure("PROBE_FAILED"))
                }
            })
        }

        fn release<'a>(
            &'a self,
            node: &'a GraphNode,
            _deadline: Instant,
        ) -> ReadinessTask<'a, Result<(), NodeFailure>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("stop:{}", node.service_id));
                if node.service_id == "api" {
                    Err(failure("CLEANUP_FAILED"))
                } else {
                    Ok(())
                }
            })
        }
    }

    fn node(
        id: &str,
        dependencies: Vec<DependencyEdge>,
        probe: Option<ReadinessProbe>,
        one_shot: bool,
    ) -> GraphNode {
        GraphNode {
            service_id: id.into(),
            instance_id: format!("7:default{id}"),
            kind: NodeKind::Process,
            policy: ReadinessPolicy {
                dependencies,
                probe,
                one_shot,
                ..Default::default()
            },
            blocked_by_configuration: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_database_and_completed_migration_allow_the_diamond_to_launch() {
        let edge = |service_id: &str, condition| DependencyEdge {
            service_id: service_id.into(),
            condition,
        };
        let inventory = BTreeMap::from([
            (
                "db".into(),
                node(
                    "db",
                    Vec::new(),
                    Some(ReadinessProbe::Http {
                        endpoint_id: "fixture".into(),
                    }),
                    false,
                ),
            ),
            (
                "migration".into(),
                node(
                    "migration",
                    vec![edge("db", DependencyCondition::Ready)],
                    None,
                    true,
                ),
            ),
            (
                "api".into(),
                node(
                    "api",
                    vec![
                        edge("db", DependencyCondition::Ready),
                        edge("migration", DependencyCondition::Completed),
                    ],
                    None,
                    false,
                ),
            ),
            (
                "reader".into(),
                node(
                    "reader",
                    vec![edge("db", DependencyCondition::Ready)],
                    None,
                    false,
                ),
            ),
            (
                "front".into(),
                node(
                    "front",
                    vec![
                        edge("api", DependencyCondition::Started),
                        edge("reader", DependencyCondition::Started),
                    ],
                    None,
                    false,
                ),
            ),
            ("worker".into(), node("worker", Vec::new(), None, false)),
        ]);
        let graph = plan_graph(["front".into(), "worker".into()], &inventory, &[]).unwrap();
        let delayed = Duration::from_millis(2500);
        let started = Instant::now();
        let backend = Arc::new(FixtureBackend {
            db_ready_at: Some(started + delayed),
            ..FixtureBackend::default()
        });
        let (_sender, cancelled) = watch::channel(false);
        let mut events = Vec::new();
        let run = execute(
            &graph,
            backend.clone(),
            cancelled,
            started + Duration::from_secs(10),
            |event| {
                events.push((event.service_id.clone(), event.phase, event.elapsed_ms));
            },
        )
        .await;
        let position = |id: &str, phase| {
            events
                .iter()
                .position(|event| event.0 == id && event.1 == phase)
                .unwrap()
        };
        let db_ready = position("db", NodePhase::Ready);
        assert!(events[db_ready].2 >= delayed.as_millis() as u64);
        assert!(position("worker", NodePhase::Started) < db_ready);
        assert!(db_ready < position("migration", NodePhase::Starting));
        assert!(position("migration", NodePhase::Completed) < position("api", NodePhase::Starting));
        assert!(position("reader", NodePhase::Started) < position("front", NodePhase::Starting));
        assert!(position("api", NodePhase::Started) < position("front", NodePhase::Starting));
        assert_eq!(
            backend
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| call.as_str() == "start:db")
                .count(),
            1
        );
        assert_eq!(run.acquired.len(), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_ends_a_pending_probe_without_erasing_the_launched_claim() {
        let inventory = BTreeMap::from([(
            "db".into(),
            node("db", Vec::new(), Some(ReadinessProbe::Command), false),
        )]);
        let graph = plan_graph(["db".into()], &inventory, &[]).unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let backend = Arc::new(FixtureBackend {
            db_ready_at: Some(Instant::now() + Duration::from_secs(60)),
            db_probe_entered: Some(entered.clone()),
            ..FixtureBackend::default()
        });
        let (sender, cancelled) = watch::channel(false);
        tokio::spawn(async move {
            entered.notified().await;
            sender.send_replace(true);
        });
        let run = execute(
            &graph,
            backend.clone(),
            cancelled,
            Instant::now() + Duration::from_secs(10),
            |_| {},
        )
        .await;
        assert_eq!(run.results[0].phase, NodePhase::Cancelled);
        assert_eq!(
            run.results[0].cause.as_ref().unwrap().code,
            "READINESS_CANCELLED"
        );
        assert_eq!(run.acquired, BTreeSet::from(["db".into()]));
        assert_eq!(*backend.calls.lock().unwrap(), ["start:db"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_successful_probe_cannot_certify_a_replaced_generation() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let inventory = BTreeMap::from([
            (
                "db".into(),
                node("db", Vec::new(), Some(ReadinessProbe::Command), false),
            ),
            (
                "api".into(),
                node(
                    "api",
                    vec![DependencyEdge {
                        service_id: "db".into(),
                        condition: DependencyCondition::Ready,
                    }],
                    None,
                    false,
                ),
            ),
        ]);
        let graph = plan_graph(["api".into()], &inventory, &[]).unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let current = Arc::new(AtomicBool::new(true));
        let backend = Arc::new(FixtureBackend {
            db_ready_at: Some(Instant::now() + Duration::from_millis(100)),
            db_probe_entered: Some(entered.clone()),
            db_generation_current: Some(current.clone()),
            ..FixtureBackend::default()
        });
        let (_sender, cancelled) = watch::channel(false);
        tokio::spawn(async move {
            entered.notified().await;
            current.store(false, Ordering::SeqCst);
        });
        let run = execute(
            &graph,
            backend.clone(),
            cancelled,
            Instant::now() + Duration::from_secs(10),
            |_| {},
        )
        .await;
        assert_eq!(
            run.results[0].cause.as_ref().unwrap().code,
            "GENERATION_SUPERSEDED"
        );
        assert_eq!(run.results[1].phase, NodePhase::Blocked);
        assert_eq!(*backend.calls.lock().unwrap(), ["start:db"]);
    }

    #[tokio::test]
    async fn failing_ready_prerequisite_blocks_only_its_branch() {
        let inventory = BTreeMap::from([
            (
                "api".into(),
                node(
                    "api",
                    vec![DependencyEdge {
                        service_id: "db".into(),
                        condition: DependencyCondition::Ready,
                    }],
                    None,
                    false,
                ),
            ),
            (
                "db".into(),
                node("db", Vec::new(), Some(ReadinessProbe::Command), false),
            ),
            (
                "migration".into(),
                node("migration", Vec::new(), None, true),
            ),
            (
                "worker".into(),
                node(
                    "worker",
                    vec![DependencyEdge {
                        service_id: "migration".into(),
                        condition: DependencyCondition::Completed,
                    }],
                    None,
                    false,
                ),
            ),
        ]);
        let graph = plan_graph(["api".into(), "worker".into()], &inventory, &[]).unwrap();
        let backend = Arc::new(FixtureBackend::default());
        let (_sender, cancelled) = watch::channel(false);
        let result = execute(
            &graph,
            backend.clone(),
            cancelled,
            Instant::now() + Duration::from_secs(10),
            |_| {},
        )
        .await;
        assert_eq!(
            *backend.calls.lock().unwrap(),
            ["start:db", "start:migration", "start:worker"]
        );
        let api = result
            .results
            .iter()
            .find(|result| result.service_id == "api")
            .unwrap();
        assert_eq!(api.phase, NodePhase::Blocked);
        assert_eq!(
            api.cause.as_ref().unwrap().prerequisite.as_deref(),
            Some("db")
        );
        assert_eq!(
            result.acquired,
            BTreeSet::from(["db".into(), "migration".into(), "worker".into()])
        );
    }

    #[tokio::test]
    async fn failed_reverse_cleanup_retains_prerequisites_and_releases_independent_nodes() {
        let inventory = BTreeMap::from([
            (
                "api".into(),
                node(
                    "api",
                    vec![DependencyEdge {
                        service_id: "db".into(),
                        condition: DependencyCondition::Started,
                    }],
                    None,
                    false,
                ),
            ),
            ("db".into(), node("db", Vec::new(), None, false)),
            ("worker".into(), node("worker", Vec::new(), None, false)),
        ]);
        let graph = plan_graph(["api".into(), "worker".into()], &inventory, &[]).unwrap();
        let backend = FixtureBackend::default();
        let acquired = graph.nodes.keys().cloned().collect();
        let (_, retained) = release(
            &graph,
            &acquired,
            &backend,
            Instant::now() + Duration::from_secs(10),
        )
        .await;
        assert_eq!(retained, BTreeSet::from(["api".into(), "db".into()]));
        assert_eq!(*backend.calls.lock().unwrap(), ["stop:worker", "stop:api"]);
    }
}
