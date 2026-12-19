use crate::events::Changes;
use crate::model::{Config, Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::runtime::{LogEntry, ProcessStatus, RuntimeEntry, RuntimeManager, StartDisposition};
use crate::security::Environment;
use crate::store::ConfigStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginalIntent {
    version: u8,
    action: Action,
    target: Option<TargetRef>,
    activation_id: Option<String>,
    expected_session_id: String,
}

impl From<&OperationRequest> for OriginalIntent {
    fn from(request: &OperationRequest) -> Self {
        Self {
            version: 1,
            action: request.action,
            target: request.target.clone(),
            activation_id: request.activation_id.clone(),
            expected_session_id: request.expected_session_id.clone(),
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_intent: Option<OriginalIntent>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub durable_state: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub durable_result_count: Option<usize>,
}

impl Operation {
    fn matches_intent(&self, intent: &OriginalIntent) -> bool {
        if let Some(original) = &self.original_intent {
            return original == intent;
        }
        // The old desktop target path and an explicit desktop release could produce
        // identical receipts containing only the chosen activation.
        if self.action == Action::Stop && self.actor.kind == "ui" && self.activation_id.is_some() {
            return false;
        }
        self.action == intent.action
            && self.target == intent.target
            && self
                .activation_id
                .as_ref()
                .filter(|_| self.action == Action::Stop)
                == intent.activation_id.as_ref()
            && self.runtime_session_id == intent.expected_session_id
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Activation {
    pub id: String,
    pub target: TargetRef,
    pub actor: Actor,
    pub state: String,
    pub service_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    observed_service_ids: BTreeSet<String>,
}

impl Activation {
    fn owns(&self) -> bool {
        !self.service_ids.is_empty() && self.state != "interrupted"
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
    durable_progress: BTreeMap<String, (String, usize)>,
    unconfirmed_write: Option<Journal>,
}

impl Data {
    fn receipt(&self, operation: &Operation) -> Operation {
        let mut receipt = operation.clone();
        if let Some((state, results)) = self.durable_progress.get(&operation.request_id) {
            if *state != operation.state || *results != operation.results.len() {
                receipt.durable_state = Some(state.clone());
                receipt.durable_result_count = Some(*results);
            }
        }
        receipt
    }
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
    queue: tokio::sync::mpsc::Sender<(Operation, Config)>,
    #[cfg(test)]
    fail_after_replace: std::sync::atomic::AtomicBool,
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
        let (queue, mut receiver) = tokio::sync::mpsc::channel(64);
        let app = Arc::new(Self {
            data: Mutex::new(Data {
                config: loaded.config,
                config_revision: 1,
                journal,
                warning: loaded.warning,
                closing: false,
                durable_progress: BTreeMap::new(),
                unconfirmed_write: None,
            }),
            store,
            journal_path,
            runtime: Arc::new(RuntimeManager::new(changes.clone(), environment)),
            changes,
            gate: AsyncMutex::new(()),
            queue,
            #[cfg(test)]
            fail_after_replace: false.into(),
            _owner: owner,
        });
        {
            let mut data = app.data.lock().unwrap();
            let journal = data.journal.clone();
            app.save_receipts(&mut data, &journal)
                .map_err(|_| "Could not confirm recovery of operation receipts")?;
        }
        let weak = Arc::downgrade(&app);
        tokio::spawn(async move {
            while let Some((operation, config)) = receiver.recv().await {
                let Some(app) = weak.upgrade() else { break };
                app.execute(operation, config).await;
            }
        });
        Ok(app)
    }

    fn persist(&self, journal: &Journal) -> Result<(), crate::store::PrivateWriteError> {
        crate::store::replace_private_json(&self.journal_path, journal)?;
        #[cfg(test)]
        if self
            .fail_after_replace
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(crate::store::PrivateWriteError {
                message: "Injected failure after replacement".into(),
                replaced: true,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_receipt_sync_after_replace(&self) {
        self.fail_after_replace
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn mark_durable(data: &mut Data, journal: &Journal) {
        data.durable_progress = journal
            .operations
            .iter()
            .map(|(key, operation)| {
                (
                    key.clone(),
                    (operation.state.clone(), operation.results.len()),
                )
            })
            .collect();
    }

    fn reconcile_receipts(&self, data: &mut Data) -> Result<(), ()> {
        if let Some(expected) = &data.unconfirmed_write {
            let disk = fs::read(&self.journal_path).map_err(|_| ())?;
            if serde_json::to_vec_pretty(expected).map_err(|_| ())? != disk {
                return Err(());
            }
            crate::store::sync_parent(&self.journal_path).map_err(|_| ())?;
            let confirmed = data.unconfirmed_write.take().unwrap();
            Self::mark_durable(data, &confirmed);
        }
        Ok(())
    }

    fn save_receipts(&self, data: &mut Data, journal: &Journal) -> Result<(), bool> {
        self.reconcile_receipts(data).map_err(|_| true)?;
        match self.persist(journal) {
            Ok(()) => Self::mark_durable(data, journal),
            Err(error) if error.replaced => {
                data.unconfirmed_write = Some(journal.clone());
                self.reconcile_receipts(data).map_err(|_| true)?;
            }
            Err(_) => return Err(false),
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Snapshot {
        let data = self.data.lock().unwrap();
        let (mut runtime, change) = self.runtime.view(data.config.commands.keys());
        runtime.sort_by(|a, b| a.command_id.cmp(&b.command_id));
        Snapshot {
            session_id: change.session_id,
            revision: change.revision,
            config_revision: data.config_revision,
            config: data.config.clone(),
            runtime,
            activations: data.journal.activations.values().cloned().collect(),
            operations: data
                .journal
                .operations
                .values()
                .map(|operation| data.receipt(operation))
                .collect(),
            startup_warning: data.warning.clone(),
        }
    }

    pub fn agent_snapshot(&self) -> Value {
        let mut snapshot = serde_json::to_value(self.snapshot()).unwrap();
        self.runtime.environment.project_agent(&mut snapshot);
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
        // Size the complete serialized page, including cursor, escaped strings and metadata.
        // Search is bounded by log2(maxBytes); each read snapshots the buffer before sizing.
        let snapshot = self.runtime.log_read_snapshot(after);
        let mut low = 0usize;
        let mut high = max_bytes;
        let mut first = true;
        let mut best = None;
        while low <= high {
            let budget = if first {
                first = false;
                max_bytes
            } else {
                low + (high - low) / 2
            };
            let (entries, sequence, earliest_sequence, has_more, gap) =
                RuntimeManager::read_log_snapshot(
                    &snapshot,
                    after,
                    request.command_id.as_deref(),
                    max_entries,
                    budget,
                );
            let page = LogPage {
                entries,
                cursor: LogCursor {
                    session_id: self.changes.session_id.clone(),
                    sequence,
                },
                earliest_sequence,
                has_more,
                gap,
                reset,
            };
            if serde_json::to_vec(&page).unwrap().len() <= max_bytes {
                best = Some(page);
                low = budget + 1;
            } else if budget == 0 {
                break;
            } else {
                high = budget - 1;
            }
        }
        match best {
            Some(page)
                if !(page.has_more && page.entries.is_empty() && page.cursor.sequence == after) =>
            {
                Ok(page)
            }
            _ => Err(AppError::new(
                "LOG_BUDGET_TOO_SMALL",
                "maxBytes cannot fit this entry's metadata; increase the byte budget",
            )),
        }
    }

    pub fn operation(&self, id: &str) -> Result<Operation, AppError> {
        let id = Uuid::parse_str(id).map_or_else(|_| id.to_owned(), |id| id.to_string());
        let data = self.data.lock().unwrap();
        data.journal
            .operations
            .get(&id)
            .or_else(|| {
                data.journal
                    .operations
                    .values()
                    .find(|operation| operation.id == id)
            })
            .map(|operation| data.receipt(operation))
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
        let mut data = self.data.lock().unwrap();
        request.request_id = normalize_uuid(
            &request.request_id,
            "INVALID_REQUEST_ID",
            "requestId must be a UUID reused for identical retries",
        )?;
        request.expected_session_id = normalize_uuid(
            &request.expected_session_id,
            "INVALID_SESSION_ID",
            "expectedSessionId must be a UUID",
        )?;
        if let Some(id) = &mut request.activation_id {
            *id = normalize_uuid(id, "INVALID_ACTIVATION_ID", "activationId must be a UUID")?;
        }
        if actor.kind == "mcp"
            && !crate::security::safe_agent_routes(&json!({"target": request.target}))
        {
            return Err(AppError::new("UNSAFE_IDENTIFIER", "This identifier cannot be exposed to automation. Repair it in Handy before using MCP."));
        }
        let intent = OriginalIntent::from(&request);
        if let Some(existing) = data.journal.operations.get(&request.request_id) {
            if !existing.matches_intent(&intent) {
                return Err(AppError::new(
                    "IDEMPOTENCY_CONFLICT",
                    "This request key was already used for different or ambiguous arguments",
                ));
            }
            let receipt = data.receipt(existing);
            if actor.kind == "mcp"
                && !crate::security::safe_agent_routes(&serde_json::to_value(&receipt).unwrap())
            {
                return Err(AppError::new("UNSAFE_IDENTIFIER", "This operation cannot be exposed to automation. Repair the identifier in Handy."));
            }
            return Ok(receipt);
        }
        self.reconcile_receipts(&mut data)
            .map_err(|_| receipt_uncertain(&request.request_id))?;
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
                        service_ids: Vec::new(),
                        observed_service_ids: BTreeSet::new(),
                    },
                );
                (ids, Some(id))
            }
            Action::Stop => {
                let selected = match (&request.target, &request.activation_id) {
                    (Some(target), None) if actor.kind == "ui" => {
                        let mut matching = journal.activations.values().filter(|activation| {
                            activation.target == *target && activation.actor.kind == "ui"
                        });
                        matching
                            .clone()
                            .find(|activation| activation.owns())
                            .or_else(|| matching.find(|activation| activation.state == "starting"))
                    }
                    (None, Some(id)) => Some(journal.activations.get(id).ok_or_else(|| {
                        AppError::new("ACTIVATION_NOT_FOUND", "Unknown activation ID")
                    })?),
                    _ => {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "Stop requires an activation ID or a desktop target",
                        ))
                    }
                };
                if let Some(activation) = selected {
                    if activation.state == "interrupted" {
                        return Err(AppError::new("OWNERSHIP_LOST", "This activation predates the current runtime; inspect external services"));
                    }
                    // An earlier queued start can acquire additional members before this release runs.
                    let ids = if activation.state == "starting" {
                        journal
                            .operations
                            .values()
                            .find(|operation| {
                                operation.action == Action::Start
                                    && operation.activation_id.as_ref() == Some(&activation.id)
                            })
                            .map(|operation| operation.service_ids.clone())
                            .unwrap_or_else(|| activation.service_ids.clone())
                    } else {
                        activation.service_ids.clone()
                    };
                    (ids, Some(activation.id.clone()))
                } else {
                    let mut ids: Vec<_> = data
                        .config
                        .resolve(request.target.as_ref().unwrap())?
                        .into_iter()
                        .collect();
                    ids.sort();
                    (ids, None)
                }
            }
        };
        if actor.kind == "mcp" {
            let selected = activation_id
                .as_ref()
                .and_then(|id| journal.activations.get(id));
            if !crate::security::safe_agent_routes(
                &json!({"serviceIds": service_ids, "activation": selected}),
            ) {
                return Err(AppError::new("UNSAFE_IDENTIFIER", "This operation references an identifier that cannot be exposed to automation. Repair it in Handy."));
            }
        }
        // Freeze definitions and environment before admitting the operation. Configuration edits
        // are blocked while any operation is queued or running.
        let config = data.config.clone();
        let slot = self.queue.try_reserve().map_err(|error| match error {
            tokio::sync::mpsc::error::TrySendError::Full(_) => {
                AppError::new("RUNTIME_BUSY", "The operation queue is full; retry shortly")
            }
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                AppError::new("RUNTIME_UNAVAILABLE", "The operation worker is unavailable")
            }
        })?;
        let mut operation = Operation {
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
            original_intent: Some(intent),
            durable_state: None,
            durable_result_count: None,
        };
        journal
            .operations
            .insert(request.request_id.clone(), operation.clone());
        match self.save_receipts(&mut data, &journal) {
            Ok(()) => {
                data.journal = journal;
                self.changes.notify();
                slot.send((operation.clone(), config));
                Ok(operation)
            }
            Err(false) => Err(AppError::new(
                "RECEIPT_WRITE_FAILED",
                "No operation started because its receipt could not be saved",
            )),
            Err(true) => {
                let error = receipt_uncertain(&request.request_id);
                operation.state = "interrupted".into();
                operation.error = Some(error.clone());
                if operation.action == Action::Start {
                    if let Some(id) = &operation.activation_id {
                        journal.activations.get_mut(id).unwrap().state = "interrupted".into();
                    }
                }
                journal.operations.insert(request.request_id, operation);
                data.journal = journal;
                data.warning = Some(error.message.clone());
                self.changes.notify();
                Err(error)
            }
        }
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
                if operation.action == Action::Start {
                    if let Some(id) = &operation.activation_id {
                        data.journal.activations.get_mut(id).unwrap().state = "interrupted".into();
                    }
                }
                self.checkpoint(&mut data, &operation);
                return;
            }
            operation.state = "running".into();
            self.checkpoint(&mut data, &operation);
        }
        for id in &operation.service_ids {
            let command = &config.commands[id];
            let project = &config.projects[&command.project_id];
            let mut acquisition = None;
            let outcome = if operation.action == Action::Start {
                match self.runtime.start(command.clone(), project.clone()).await {
                    Err(error) => Err(error),
                    Ok(StartDisposition::Observed) => {
                        acquisition = Some(StartDisposition::Observed);
                        Ok("observed")
                    }
                    Ok(StartDisposition::Managed) => {
                        // Allow immediate shell failures to surface. This is launch acknowledgement.
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        let entry = self.runtime.entry(id);
                        if entry.status == ProcessStatus::Failed {
                            if entry.managed {
                                acquisition = Some(StartDisposition::Managed);
                            }
                            Err("START_FAILED: process exited during launch; inspect logs".into())
                        } else {
                            acquisition = Some(StartDisposition::Managed);
                            Ok("started")
                        }
                    }
                }
            } else {
                self.release_service(&operation, command, project).await
            };

            let succeeded = outcome.is_ok();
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
            let mut data = self.data.lock().unwrap();
            if let Some(activation) = operation
                .activation_id
                .as_ref()
                .and_then(|id| data.journal.activations.get_mut(id))
            {
                if let Some(acquired) = acquisition {
                    activation.service_ids.push(id.clone());
                    if acquired == StartDisposition::Observed {
                        activation.observed_service_ids.insert(id.clone());
                    }
                } else if operation.action == Action::Stop && succeeded {
                    activation.service_ids.retain(|held| held != id);
                    activation.observed_service_ids.remove(id);
                }
            }
            self.checkpoint(&mut data, &operation);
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
            activation.state = if activation.service_ids.is_empty() {
                "stopped"
            } else if failures == 0 {
                "active"
            } else {
                "partial"
            }
            .into();
        }
        self.checkpoint(&mut data, &operation);
    }

    async fn release_service(
        &self,
        operation: &Operation,
        command: &HandyCommand,
        project: &Project,
    ) -> Result<&'static str, String> {
        let explicit_desktop = operation.activation_id.is_none() && operation.actor.kind == "ui";
        {
            let data = self.data.lock().unwrap();
            if let Some(id) = &operation.activation_id {
                let activation = &data.journal.activations[id];
                if !activation.service_ids.contains(&command.id) {
                    return Ok("already_released");
                }
                if activation.observed_service_ids.contains(&command.id) {
                    return Ok("external_or_stopped");
                }
            }
            if data.journal.activations.values().any(|activation| {
                activation.owns()
                    && Some(&activation.id) != operation.activation_id.as_ref()
                    && activation.service_ids.contains(&command.id)
                    && (explicit_desktop || !activation.observed_service_ids.contains(&command.id))
            }) {
                return Ok("retained");
            }
        }
        self.runtime
            .release(command, project, explicit_desktop)
            .await
            .map(|stopped| {
                if stopped {
                    "stopped"
                } else {
                    "external_or_stopped"
                }
            })
    }

    fn checkpoint(&self, data: &mut Data, operation: &Operation) {
        data.journal
            .operations
            .insert(operation.request_id.clone(), operation.clone());
        let journal = data.journal.clone();
        if self.save_receipts(data, &journal).is_err() {
            data.warning = Some("Operation progress could not be saved; the last durable checkpoint remains authoritative after restart".into());
        }
        self.changes.notify();
    }

    pub fn stop_desktop_target(
        self: &Arc<Self>,
        target: &TargetRef,
        request_id: &str,
        expected_session_id: &str,
    ) -> Result<Vec<Operation>, AppError> {
        self.submit(
            OperationRequest {
                request_id: request_id.into(),
                expected_session_id: expected_session_id.into(),
                action: Action::Stop,
                target: Some(target.clone()),
                activation_id: None,
            },
            Actor::desktop(),
        )
        .map(|operation| vec![operation])
    }

    pub async fn reconcile(&self) {
        let _guard = self.gate.lock().await;
        let (config, revision) = {
            let data = self.data.lock().unwrap();
            (data.config.clone(), data.config_revision)
        };
        self.runtime.refresh_statuses(&config, revision).await;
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
        let invalidated: Vec<_> = data
            .config
            .commands
            .iter()
            .filter_map(|(id, old)| {
                let changed = next.commands.get(id).is_none_or(|new| {
                    old.project_id != new.project_id
                        || old.cwd != new.cwd
                        || old.command != new.command
                        || old.stop_command != new.stop_command
                        || old.status_command != new.status_command
                        || data.config.projects[&old.project_id].base_dir
                            != next.projects[&new.project_id].base_dir
                });
                changed.then(|| id.clone())
            })
            .collect();
        data.config = next.clone();
        data.config_revision += 1;
        self.runtime
            .configuration_changed(data.config_revision, &invalidated);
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

fn normalize_uuid(value: &str, code: &str, message: &str) -> Result<String, AppError> {
    Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| AppError::new(code, message))
}

fn receipt_uncertain(request_id: &str) -> AppError {
    AppError::new(
        "RECEIPT_DURABILITY_UNCERTAIN",
        format!(
            "Could not confirm the receipt on disk. Look up request {request_id} before retrying."
        ),
    )
}
