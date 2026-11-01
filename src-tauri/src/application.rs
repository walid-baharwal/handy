use crate::events::Changes;
use crate::model::{Config, Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::runtime::{LogEntry, ProcessStatus, RuntimeEntry, RuntimeManager};
use crate::security::Environment;
use crate::store::ConfigStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

const JOURNAL_LIMIT: usize = 4096;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub code: String,
    pub message: String,
}

impl AppError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<String> for AppError {
    fn from(message: String) -> Self {
        Self::new("VALIDATION_ERROR", message)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub kind: String,
    pub session_id: String,
}

impl Actor {
    pub fn desktop() -> Self {
        Self {
            kind: "ui".into(),
            session_id: "desktop".into(),
        }
    }
    pub fn agent() -> Self {
        Self {
            kind: "mcp".into(),
            session_id: Uuid::new_v4().to_string(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationRequest {
    pub request_id: String,
    pub expected_session_id: String,
    pub action: Action,
    pub target: Option<TargetRef>,
    pub activation_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Start,
    Stop,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceResult {
    pub command_id: String,
    pub outcome: String,
    pub status: ProcessStatus,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: String,
    pub request_id: String,
    pub runtime_session_id: String,
    pub action: Action,
    pub target: Option<TargetRef>,
    pub activation_id: Option<String>,
    pub actor: Actor,
    pub state: String,
    #[serde(default)]
    pub created_at: u64,
    pub service_ids: Vec<String>,
    pub results: Vec<ServiceResult>,
    pub error: Option<AppError>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Activation {
    pub id: String,
    pub target: TargetRef,
    pub actor: Actor,
    pub state: String,
    pub service_ids: Vec<String>,
}

impl Activation {
    fn owns(&self) -> bool {
        !matches!(self.state.as_str(), "stopped" | "interrupted")
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    operations: BTreeMap<String, Operation>,
    activations: BTreeMap<String, Activation>,
}

struct Data {
    config: Config,
    config_revision: u64,
    journal: Journal,
    warning: Option<String>,
    closing: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub session_id: String,
    pub revision: u64,
    pub config_revision: u64,
    pub config: Config,
    pub runtime: Vec<RuntimeEntry>,
    pub activations: Vec<Activation>,
    pub operations: Vec<Operation>,
    pub startup_warning: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogCursor {
    pub session_id: String,
    pub sequence: u64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogRequest {
    pub cursor: Option<LogCursor>,
    pub command_id: Option<String>,
    pub max_entries: Option<usize>,
    pub max_bytes: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogPage {
    pub entries: Vec<LogEntry>,
    pub cursor: LogCursor,
    pub earliest_sequence: u64,
    pub has_more: bool,
    pub gap: bool,
    pub reset: bool,
}

pub struct HandyApplication {
    data: Mutex<Data>,
    store: ConfigStore,
    journal_path: PathBuf,
    pub runtime: Arc<RuntimeManager>,
    pub changes: Arc<Changes>,
    gate: AsyncMutex<()>,
    queue: tokio::sync::mpsc::UnboundedSender<(Operation, Config)>,
    _owner: crate::ipc::InstanceGuard,
}

impl HandyApplication {
    pub fn open(directory: PathBuf) -> Result<Arc<Self>, String> {
        Self::with_environment(directory, Arc::new(Environment::capture()))
    }

    pub fn with_environment(
        directory: PathBuf,
        environment: Arc<Environment>,
    ) -> Result<Arc<Self>, String> {
        let owner = crate::ipc::InstanceGuard::acquire(&directory)?;
        let store = ConfigStore::new(directory.clone())?;
        let loaded = store.load();
        let journal_path = directory.join("operations.v1.json");
        let mut journal: Journal = if journal_path.exists() {
            serde_json::from_slice(
                &fs::read(&journal_path).map_err(|_| "Could not read operation receipts")?,
            )
            .map_err(|_| "Operation receipts are unreadable; refusing to forget retry keys")?
        } else {
            Journal::default()
        };
        for operation in journal.operations.values_mut() {
            if matches!(operation.state.as_str(), "queued" | "running") {
                operation.state = "interrupted".into();
                operation.error = Some(AppError::new(
                    "RUNTIME_RESTARTED",
                    "Handy restarted; inspect a fresh snapshot before a new operation",
                ));
            }
        }
        for activation in journal.activations.values_mut() {
            activation.state = "interrupted".into();
        }
        let changes = Arc::new(Changes::new());
        let (queue, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let app = Arc::new(Self {
            data: Mutex::new(Data {
                config: loaded.config,
                config_revision: 1,
                journal,
                warning: loaded.warning,
                closing: false,
            }),
            store,
            journal_path,
            runtime: Arc::new(RuntimeManager::new(changes.clone(), environment)),
            changes,
            gate: AsyncMutex::new(()),
            queue,
            _owner: owner,
        });
        app.persist(&app.data.lock().unwrap().journal)?;
        let weak = Arc::downgrade(&app);
        tokio::spawn(async move {
            while let Some((operation, config)) = receiver.recv().await {
                let Some(app) = weak.upgrade() else { break };
                app.execute(operation, config).await;
            }
        });
        Ok(app)
    }

    fn persist(&self, journal: &Journal) -> Result<(), String> {
        crate::store::write_private_json(&self.journal_path, journal)
    }

    pub fn snapshot(&self) -> Snapshot {
        let data = self.data.lock().unwrap();
        let mut runtime: Vec<_> = data
            .config
            .commands
            .keys()
            .map(|id| self.runtime.entry(id))
            .collect();
        runtime.sort_by(|a, b| a.command_id.cmp(&b.command_id));
        let change = self.changes.current();
        Snapshot {
            session_id: change.session_id,
            revision: change.revision,
            config_revision: data.config_revision,
            config: data.config.clone(),
            runtime,
            activations: data.journal.activations.values().cloned().collect(),
            operations: data.journal.operations.values().cloned().collect(),
            startup_warning: data.warning.clone(),
        }
    }

    pub fn agent_snapshot(&self) -> Value {
        let mut snapshot = serde_json::to_value(self.snapshot()).unwrap();
        if let Some(commands) = snapshot
            .pointer_mut("/config/commands")
            .and_then(Value::as_object_mut)
        {
            for command in commands.values_mut() {
                for key in ["command", "stopCommand", "statusCommand"] {
                    if let Some(value) = command.get_mut(key) {
                        *value = json!("[legacy shell text withheld]");
                    }
                }
            }
        }
        self.runtime.environment.redact_value(&mut snapshot);
        snapshot
    }

    pub fn logs(&self, request: LogRequest) -> Result<LogPage, AppError> {
        let max_entries = request.max_entries.unwrap_or(200);
        let max_bytes = request.max_bytes.unwrap_or(256 * 1024);
        if !(1..=1000).contains(&max_entries) || !(1024..=1024 * 1024).contains(&max_bytes) {
            return Err(AppError::new(
                "INVALID_LIMIT",
                "maxEntries must be 1..1000 and maxBytes 1024..1048576",
            ));
        }
        let reset = request
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.session_id != self.changes.session_id);
        let after = request
            .cursor
            .filter(|_| !reset)
            .map_or(0, |cursor| cursor.sequence);
        if after >= self.runtime.next_log_sequence() {
            return Err(AppError::new(
                "INVALID_CURSOR",
                "The log cursor is ahead of the current runtime",
            ));
        }
        let (entries, sequence, earliest_sequence, has_more, gap) = self.runtime.read_logs(
            after,
            request.command_id.as_deref(),
            max_entries,
            max_bytes - 512,
        );
        if has_more && entries.is_empty() && sequence == after {
            return Err(AppError::new(
                "LOG_BUDGET_TOO_SMALL",
                "maxBytes cannot fit this entry's metadata; increase the byte budget",
            ));
        }
        Ok(LogPage {
            entries,
            cursor: LogCursor {
                session_id: self.changes.session_id.clone(),
                sequence,
            },
            earliest_sequence,
            has_more,
            gap,
            reset,
        })
    }

    pub fn operation(&self, id: &str) -> Result<Operation, AppError> {
        self.data
            .lock()
            .unwrap()
            .journal
            .operations
            .values()
            .find(|op| op.id == id || op.request_id == id)
            .cloned()
            .ok_or_else(|| {
                AppError::new(
                    "OPERATION_NOT_FOUND",
                    "No operation has this ID or request key",
                )
            })
    }

    pub fn submit(
        self: &Arc<Self>,
        mut request: OperationRequest,
        actor: Actor,
    ) -> Result<Operation, AppError> {
        request.request_id = Uuid::parse_str(&request.request_id)
            .map_err(|_| {
                AppError::new(
                    "INVALID_REQUEST_ID",
                    "requestId must be a UUID reused for identical retries",
                )
            })?
            .to_string();
        let mut data = self.data.lock().unwrap();
        if let Some(existing) = data.journal.operations.get(&request.request_id) {
            if existing.action != request.action
                || existing.target != request.target
                || existing
                    .activation_id
                    .as_deref()
                    .filter(|_| request.action == Action::Stop)
                    != request.activation_id.as_deref()
                || existing.runtime_session_id != request.expected_session_id
            {
                return Err(AppError::new(
                    "IDEMPOTENCY_CONFLICT",
                    "This request key was already used for different arguments",
                ));
            }
            return Ok(existing.clone());
        }
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Read a fresh snapshot; this request refers to an older Handy runtime",
            ));
        }
        // This is an admission limit for new acquisitions, never a barrier to cleanup.
        // Release receipts remain durable beyond the limit so retries cannot repeat cleanup
        // or force us to discard an earlier request's idempotency key.
        if request.action == Action::Start && data.journal.operations.len() >= JOURNAL_LIMIT {
            return Err(AppError::new(
                "RECEIPT_CAPACITY",
                "The receipt limit prevents new starts; stopping and releasing services remain available, and no retry keys were discarded",
            ));
        }
        let mut journal = data.journal.clone();
        let (service_ids, activation_id) = match request.action {
            Action::Start => {
                if request.activation_id.is_some() {
                    return Err(AppError::new(
                        "INVALID_ARGUMENTS",
                        "Start accepts a target, not an activation ID",
                    ));
                }
                let target = request
                    .target
                    .as_ref()
                    .ok_or_else(|| AppError::new("INVALID_ARGUMENTS", "Start requires target"))?;
                let mut ids: Vec<_> = data.config.resolve(target)?.into_iter().collect();
                ids.sort();
                if ids.is_empty() {
                    return Err(AppError::new(
                        "EMPTY_TARGET",
                        "The target contains no services",
                    ));
                }
                let id = Uuid::new_v4().to_string();
                journal.activations.insert(
                    id.clone(),
                    Activation {
                        id: id.clone(),
                        target: target.clone(),
                        actor: actor.clone(),
                        state: "starting".into(),
                        service_ids: ids.clone(),
                    },
                );
                (ids, Some(id))
            }
            Action::Stop => {
                if request.activation_id.is_none() && actor.kind == "ui" {
                    let target = request.target.as_ref().ok_or_else(|| {
                        AppError::new(
                            "INVALID_ARGUMENTS",
                            "Stop requires a target or activation ID",
                        )
                    })?;
                    let mut ids: Vec<_> = data.config.resolve(target)?.into_iter().collect();
                    ids.sort();
                    (ids, None)
                } else {
                    if request.target.is_some() || request.activation_id.is_none() {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "Stop requires activationId and no target",
                        ));
                    }
                    let id = request.activation_id.as_ref().unwrap();
                    let activation = journal.activations.get(id).ok_or_else(|| {
                        AppError::new("ACTIVATION_NOT_FOUND", "Unknown activation ID")
                    })?;
                    if activation.state == "interrupted" {
                        return Err(AppError::new("OWNERSHIP_LOST", "This activation predates the current runtime; inspect external services"));
                    }
                    (activation.service_ids.clone(), Some(id.clone()))
                }
            }
        };
        // Freeze definitions and environment before admitting the operation. Configuration edits
        // are blocked while any operation is queued or running.
        let config = data.config.clone();
        let operation = Operation {
            id: Uuid::new_v4().to_string(),
            request_id: request.request_id.clone(),
            runtime_session_id: self.changes.session_id.clone(),
            action: request.action,
            target: request.target,
            activation_id,
            actor,
            state: "queued".into(),
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            service_ids,
            results: Vec::new(),
            error: None,
        };
        journal
            .operations
            .insert(request.request_id, operation.clone());
        self.persist(&journal).map_err(|_| {
            AppError::new(
                "RECEIPT_WRITE_FAILED",
                "No operation started because its receipt could not be saved",
            )
        })?;
        data.journal = journal;
        self.changes.notify();
        self.queue.send((operation.clone(), config)).map_err(|_| {
            AppError::new(
                "RUNTIME_UNAVAILABLE",
                "Operation worker is unavailable; inspect its durable receipt before retrying",
            )
        })?;
        Ok(operation)
    }

    async fn execute(self: Arc<Self>, mut operation: Operation, config: Config) {
        let _guard = self.gate.lock().await;
        {
            let mut data = self.data.lock().unwrap();
            if data.closing {
                operation.state = "interrupted".into();
                operation.error = Some(AppError::new(
                    "SHUTTING_DOWN",
                    "Queued operation was not executed because Handy is shutting down",
                ));
                if let Some(activation) = operation
                    .activation_id
                    .as_ref()
                    .and_then(|id| data.journal.activations.get_mut(id))
                {
                    activation.state = "interrupted".into();
                }
                self.checkpoint(&mut data, &operation);
                return;
            }
        }
        operation.state = "running".into();
        self.update_operation(&operation);
        for id in &operation.service_ids {
            let released = operation.activation_id.as_ref().is_some_and(|id| {
                self.data
                    .lock()
                    .unwrap()
                    .journal
                    .activations
                    .get(id)
                    .is_some_and(|activation| activation.state == "stopped")
            });
            if operation.action == Action::Stop && released {
                operation.results.push(ServiceResult {
                    command_id: id.clone(),
                    outcome: "already_released".into(),
                    status: self.runtime.entry(id).status,
                    message: None,
                });
                self.update_operation(&operation);
                continue;
            }
            let command = &config.commands[id];
            let project = &config.projects[&command.project_id];
            let outcome = if operation.action == Action::Start {
                match self.runtime.start(command.clone(), project.clone()).await {
                    Err(error) => Err(error),
                    Ok(()) => {
                        // This is launch acknowledgement, not readiness. Catch immediate shell failures;
                        // later exits remain authoritative in the runtime snapshot.
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        if self.runtime.status(id) == Some(ProcessStatus::Failed) {
                            Err("START_FAILED: process exited during launch; inspect logs".into())
                        } else {
                            Ok("started")
                        }
                    }
                }
            } else {
                let retained = {
                    let data = self.data.lock().unwrap();
                    data.journal.activations.values().any(|activation| {
                        activation.owns()
                            && Some(&activation.id) != operation.activation_id.as_ref()
                            && activation.service_ids.contains(id)
                    })
                };
                if retained {
                    Ok("retained")
                } else if self.runtime.can_stop(command)
                    && (self.runtime.entry(id).managed
                        || operation.actor.kind == "ui" && operation.target.is_some())
                {
                    self.runtime.stop(command, project).await.map(|_| "stopped")
                } else {
                    Ok("external_or_stopped")
                }
            };
            let (outcome, message) = match outcome {
                Ok(outcome) => (outcome.into(), None),
                Err(error) => (
                    "failed".into(),
                    Some(self.runtime.environment.redact(&error)),
                ),
            };
            operation.results.push(ServiceResult {
                command_id: id.clone(),
                outcome,
                status: self.runtime.entry(id).status,
                message,
            });
            self.update_operation(&operation);
        }
        let failures = operation
            .results
            .iter()
            .filter(|result| result.outcome == "failed")
            .count();
        operation.state = if failures == 0 {
            "succeeded"
        } else if failures == operation.results.len() {
            "failed"
        } else {
            "partial"
        }
        .into();
        let mut data = self.data.lock().unwrap();
        if let Some(activation) = operation
            .activation_id
            .as_ref()
            .and_then(|id| data.journal.activations.get_mut(id))
        {
            activation.state = if operation.action == Action::Start {
                if failures == 0 {
                    "active"
                } else {
                    "partial"
                }
            } else if failures == 0 {
                "stopped"
            } else {
                "partial"
            }
            .into();
        }
        self.checkpoint(&mut data, &operation);
    }

    fn update_operation(&self, operation: &Operation) {
        let mut data = self.data.lock().unwrap();
        self.checkpoint(&mut data, operation);
    }

    fn checkpoint(&self, data: &mut Data, operation: &Operation) {
        data.journal
            .operations
            .insert(operation.request_id.clone(), operation.clone());
        if self.persist(&data.journal).is_err() {
            data.warning = Some("Operation progress could not be saved; accepted receipts remain authoritative after restart".into());
        }
        self.changes.notify();
    }

    pub fn stop_desktop_target(
        self: &Arc<Self>,
        target: &TargetRef,
        request_id: &str,
    ) -> Result<Vec<Operation>, AppError> {
        // Target controls release desktop acquisitions only. Explicit activation controls in the
        // UI can release an agent acquisition without implicitly releasing another owner.
        if let Ok(existing) = self.operation(request_id) {
            return Ok(vec![existing]);
        }
        let activation = self.snapshot().activations.into_iter().find(|activation| {
            activation.target == *target && activation.actor.kind == "ui" && activation.owns()
        });
        let (target, activation_id) = if let Some(activation) = activation {
            (None, Some(activation.id))
        } else {
            (Some(target.clone()), None)
        };
        Ok(vec![self.submit(
            OperationRequest {
                request_id: request_id.into(),
                expected_session_id: self.changes.session_id.clone(),
                action: Action::Stop,
                target,
                activation_id,
            },
            Actor::desktop(),
        )?])
    }

    pub async fn reconcile(&self) {
        let _guard = self.gate.lock().await;
        let config = self.data.lock().unwrap().config.clone();
        self.runtime.refresh_statuses(&config).await;
    }

    pub async fn shutdown(&self) {
        self.data.lock().unwrap().closing = true;
        let _guard = self.gate.lock().await;
        let config = self.data.lock().unwrap().config.clone();
        self.runtime.shutdown(config).await;
    }

    pub fn clear_logs(&self) -> u64 {
        self.runtime.clear_logs()
    }

    fn edit(
        &self,
        expected_revision: u64,
        mutate: impl FnOnce(&mut Config) -> Result<(), String>,
    ) -> Result<Config, AppError> {
        let mut data = self.data.lock().unwrap();
        if expected_revision != data.config_revision {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Configuration changed; refresh before saving",
            ));
        }
        if data.closing
            || data
                .journal
                .operations
                .values()
                .any(|operation| matches!(operation.state.as_str(), "queued" | "running"))
        {
            return Err(AppError::new(
                "OPERATION_IN_PROGRESS",
                "Wait for pending operations before editing configuration",
            ));
        }
        let mut next = data.config.clone();
        mutate(&mut next)?;
        for activation in data
            .journal
            .activations
            .values()
            .filter(|activation| activation.owns())
        {
            for id in &activation.service_ids {
                let old = &data.config.commands[id];
                let Some(new) = next.commands.get(id) else {
                    return Err(AppError::new(
                        "SERVICE_IN_USE",
                        "Release active acquisitions before removing their service definitions",
                    ));
                };
                if old.command != new.command
                    || old.cwd != new.cwd
                    || old.stop_command != new.stop_command
                    || old.status_command != new.status_command
                    || data.config.projects[&old.project_id].base_dir
                        != next
                            .projects
                            .get(&new.project_id)
                            .map(|project| project.base_dir.clone())
                            .unwrap_or_default()
                {
                    return Err(AppError::new(
                        "SERVICE_IN_USE",
                        "Release active acquisitions before changing execution settings",
                    ));
                }
            }
            if activation.target.kind == TargetKind::Group
                && data
                    .config
                    .groups
                    .get(&activation.target.id)
                    .map(|group| &group.targets)
                    != next
                        .groups
                        .get(&activation.target.id)
                        .map(|group| &group.targets)
            {
                return Err(AppError::new(
                    "RECIPE_IN_USE",
                    "Release active acquisitions before changing recipe membership",
                ));
            }
        }
        self.store.save(&next)?;
        data.config = next.clone();
        data.config_revision += 1;
        self.changes.notify();
        Ok(next)
    }

    pub fn detect(
        &self,
        base_dir: &str,
    ) -> Result<Vec<crate::detector::CommandSuggestion>, String> {
        crate::detector::detect(base_dir)
    }

    pub fn save_project(
        &self,
        mut project: Project,
        commands: Vec<HandyCommand>,
        revision: u64,
    ) -> Result<Config, AppError> {
        self.edit(revision, |config| {
            if !std::path::Path::new(&project.base_dir).is_dir() {
                return Err("Choose an existing project folder".into());
            }
            if commands
                .iter()
                .any(|command| command.project_id != project.id)
            {
                return Err("All saved commands must belong to this project".into());
            }
            let unique: HashSet<_> = commands.iter().map(|command| &command.id).collect();
            if unique.len() != commands.len() {
                return Err("Duplicate command IDs".into());
            }
            if let Some(existing) = config.projects.get(&project.id) {
                for id in &existing.command_ids {
                    let old = &config.commands[id];
                    let changed = existing.base_dir != project.base_dir
                        || commands.iter().find(|new| new.id == *id).is_none_or(|new| {
                            old.command != new.command
                                || old.cwd != new.cwd
                                || old.stop_command != new.stop_command
                                || old.status_command != new.status_command
                        });
                    if changed && self.runtime.is_active(id) {
                        return Err(format!(
                            "Stop '{}' before changing or removing it",
                            old.name
                        ));
                    }
                }
            }
            let old = config
                .projects
                .get(&project.id)
                .map(|project| project.command_ids.clone())
                .unwrap_or_default();
            for id in old {
                config.commands.remove(&id);
            }
            project.command_ids = commands.iter().map(|command| command.id.clone()).collect();
            for command in commands {
                config.commands.insert(command.id.clone(), command);
            }
            config.projects.insert(project.id.clone(), project);
            Ok(())
        })
    }

    pub fn delete_project(&self, id: &str, revision: u64) -> Result<Config, AppError> {
        self.edit(revision, |config| {
            let ids = config
                .projects
                .get(id)
                .map(|project| project.command_ids.clone())
                .unwrap_or_default();
            if ids.iter().any(|id| self.runtime.is_active(id)) {
                return Err("Stop this project before deleting it".into());
            }
            config.projects.remove(id);
            for id in &ids {
                config.commands.remove(id);
            }
            for group in config.groups.values_mut() {
                group.targets.retain(|target| {
                    !(target.kind == TargetKind::Project && target.id == id
                        || target.kind == TargetKind::Command && ids.contains(&target.id))
                });
            }
            Ok(())
        })
    }

    pub fn save_group(&self, group: Group, revision: u64) -> Result<Config, AppError> {
        self.edit(revision, |config| {
            if config
                .groups
                .get(&group.id)
                .is_some_and(|old| old.targets != group.targets)
                && config
                    .resolve(&TargetRef {
                        kind: TargetKind::Group,
                        id: group.id.clone(),
                    })?
                    .iter()
                    .any(|id| self.runtime.is_active(id))
            {
                return Err("Stop this group before changing its targets".into());
            }
            config.groups.insert(group.id.clone(), group);
            Ok(())
        })
    }

    pub fn delete_group(&self, id: &str, revision: u64) -> Result<Config, AppError> {
        self.edit(revision, |config| {
            if config.groups.contains_key(id)
                && config
                    .resolve(&TargetRef {
                        kind: TargetKind::Group,
                        id: id.into(),
                    })?
                    .iter()
                    .any(|id| self.runtime.is_active(id))
            {
                return Err("Stop this group before deleting it".into());
            }
            config.groups.remove(id);
            for group in config.groups.values_mut() {
                group
                    .targets
                    .retain(|target| !(target.kind == TargetKind::Group && target.id == id));
            }
            Ok(())
        })
    }
}
