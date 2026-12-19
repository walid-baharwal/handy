use crate::events::Changes;
use crate::instance::{InstanceKey, DEFAULT_LAB_ID};
use crate::model::{Config, Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::receipt_store::{HistoryCursor, HistoryFilter, HistoryPage, ReceiptStore};
use crate::runtime::{LogEntry, ProcessStatus, RuntimeEntry, RuntimeManager, StartDisposition};
use crate::security::Environment;
use crate::store::ConfigStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

const START_LIMIT: usize = 4096;
const RELEASE_QUEUE_RESERVE: usize = 64;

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
    #[serde(default = "default_lab_id")]
    lab_id: String,
}

impl OriginalIntent {
    fn new(request: &OperationRequest, lab_id: &str) -> Self {
        Self {
            version: 1,
            action: request.action,
            target: request.target.clone(),
            activation_id: request.activation_id.clone(),
            expected_session_id: request.expected_session_id.clone(),
            lab_id: lab_id.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceResult {
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lab_id: Option<String>,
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
    #[serde(default = "default_lab_id")]
    pub lab_id: String,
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
            && self.lab_id == intent.lab_id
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
    #[serde(default = "default_lab_id")]
    pub lab_id: String,
    #[serde(default)]
    pub instance_ids: Vec<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub current_instance_ids: Option<Vec<String>>,
    pub target: TargetRef,
    pub actor: Actor,
    pub state: String,
    pub service_ids: Vec<String>,
    #[serde(default)]
    pub retry_cleanup: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    observed_service_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    acquired_generations: BTreeMap<String, String>,
}

impl Activation {
    fn owns(&self) -> bool {
        !self.service_ids.is_empty() && self.state != "interrupted"
    }

    fn project_current_instances(&mut self, runtime: &[RuntimeEntry]) {
        if !self.owns() || self.acquired_generations.is_empty() {
            self.current_instance_ids = Some(Vec::new());
            return;
        }
        self.current_instance_ids = Some(
            runtime
                .iter()
                .filter(|entry| {
                    entry.managed
                        && self
                            .acquired_generations
                            .get(&entry.command_id)
                            .is_some_and(|generation| {
                                entry.generation_id.as_ref() == Some(generation)
                            })
                })
                .map(|entry| entry.instance_id.clone())
                .collect(),
        );
    }
}

struct Data {
    config: Config,
    config_revision: u64,
    receipts: ReceiptStore,
    operations: BTreeMap<String, Operation>,
    activations: BTreeMap<String, Activation>,
    dirty_operations: BTreeMap<String, Operation>,
    dirty_activations: BTreeMap<String, Activation>,
    uncertain_admission: Option<(Operation, Option<Activation>)>,
    initial_warning: Option<String>,
    storage_warning: Option<String>,
    closing: bool,
    #[cfg(test)]
    fixture_labs: BTreeSet<String>,
}

impl Data {
    fn operation_by_request(&self, key: &str) -> Result<Option<Operation>, AppError> {
        if let Some(operation) = self.operations.get(key) {
            return Ok(Some(self.project_progress(operation)));
        }
        self.receipts
            .operation_by_request(key)
            .map_err(receipt_read_error)
    }

    fn project_progress(&self, operation: &Operation) -> Operation {
        let mut receipt = operation.clone();
        if self.dirty_operations.contains_key(&receipt.request_id) {
            if let Ok(Some(saved)) = self.receipts.operation_by_request(&receipt.request_id) {
                receipt.durable_state = Some(saved.state);
                receipt.durable_result_count = Some(saved.results.len());
            }
        }
        receipt
    }

    fn active_operation(operation: &Operation) -> bool {
        matches!(operation.state.as_str(), "queued" | "running")
    }

    fn current_activation(activation: &Activation) -> bool {
        !matches!(activation.state.as_str(), "stopped" | "interrupted")
    }

    fn flush_receipts(&mut self) -> Result<(), String> {
        if let Some((operation, activation)) = &self.uncertain_admission {
            match self.receipts.operation_by_request(&operation.request_id)? {
                Some(saved) if saved.id == operation.id => {
                    self.receipts.checkpoint(operation, activation.as_ref())?
                }
                Some(_) => {
                    return Err(
                        "The receipt on disk does not match the interrupted admission".into(),
                    )
                }
                None => self.receipts.accept(operation, activation.as_ref())?,
            }
            self.operations.remove(&operation.request_id);
            self.uncertain_admission = None;
        }
        if !self.dirty_operations.is_empty() || !self.dirty_activations.is_empty() {
            self.receipts.checkpoints(
                self.dirty_operations.values(),
                self.dirty_activations.values(),
            )?;
            self.dirty_operations.clear();
            self.dirty_activations.clear();
        }
        self.operations
            .retain(|_, operation| Self::active_operation(operation));
        self.activations
            .retain(|_, activation| Self::current_activation(activation));
        self.storage_warning = None;
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub session_id: String,
    pub lab_id: String,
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
    pub runtime: Arc<RuntimeManager>,
    pub changes: Arc<Changes>,
    gate: AsyncMutex<()>,
    queue: tokio::sync::mpsc::Sender<Operation>,
    #[cfg(test)]
    start_limit: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    uncertain_receipt_after_commit: std::sync::atomic::AtomicBool,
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
        let receipts = ReceiptStore::open(&directory)?;
        let changes = Arc::new(Changes::new());
        let (queue, mut receiver) = tokio::sync::mpsc::channel(START_LIMIT + RELEASE_QUEUE_RESERVE);
        let app = Arc::new(Self {
            data: Mutex::new(Data {
                config: loaded.config,
                config_revision: 1,
                receipts,
                operations: BTreeMap::new(),
                activations: BTreeMap::new(),
                dirty_operations: BTreeMap::new(),
                dirty_activations: BTreeMap::new(),
                uncertain_admission: None,
                initial_warning: loaded.warning,
                storage_warning: None,
                closing: false,
                #[cfg(test)]
                fixture_labs: BTreeSet::new(),
            }),
            store,
            runtime: Arc::new(RuntimeManager::new(changes.clone(), environment)),
            changes,
            gate: AsyncMutex::new(()),
            queue,
            #[cfg(test)]
            start_limit: START_LIMIT.into(),
            #[cfg(test)]
            uncertain_receipt_after_commit: false.into(),
            _owner: owner,
        });
        let weak = Arc::downgrade(&app);
        tokio::spawn(async move {
            while let Some(operation) = receiver.recv().await {
                let Some(app) = weak.upgrade() else { break };
                app.execute(operation).await;
            }
        });
        Ok(app)
    }

    fn start_limit(&self) -> usize {
        #[cfg(test)]
        return self.start_limit.load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        return START_LIMIT;
    }

    #[cfg(test)]
    pub(crate) fn register_fixture_lab(&self, id: &str) {
        self.data.lock().unwrap().fixture_labs.insert(id.into());
    }

    #[cfg(test)]
    pub(crate) fn set_start_limit(&self, limit: usize) {
        self.start_limit
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn fail_receipt_confirmation_after_commit(&self) {
        self.uncertain_receipt_after_commit
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn forbid_receipt_writes(&self, forbidden: bool) {
        self.data.lock().unwrap().receipts.forbid_writes(forbidden);
    }

    pub fn snapshot(&self) -> Snapshot {
        match self.checked_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let data = self.data.lock().unwrap();
                let mut snapshot = self.build_snapshot(
                    &data,
                    DEFAULT_LAB_ID,
                    data.activations
                        .values()
                        .filter(|activation| activation.lab_id == DEFAULT_LAB_ID)
                        .cloned()
                        .collect(),
                    data.operations
                        .values()
                        .filter(|operation| operation.lab_id == DEFAULT_LAB_ID)
                        .map(|operation| data.project_progress(operation))
                        .collect(),
                );
                snapshot.startup_warning = Some(error.message);
                snapshot
            }
        }
    }

    pub fn checked_snapshot(&self) -> Result<Snapshot, AppError> {
        let data = self.data.lock().unwrap();
        let lab = DEFAULT_LAB_ID;
        let mut operations: BTreeMap<_, _> = data
            .receipts
            .operations_for_lab(lab)
            .map_err(receipt_read_error)?
            .into_iter()
            .map(|operation| (operation.request_id.clone(), operation))
            .collect();
        operations.extend(
            data.operations
                .values()
                .filter(|operation| operation.lab_id == lab)
                .map(|operation| {
                    (
                        operation.request_id.clone(),
                        data.project_progress(operation),
                    )
                }),
        );
        let activations = Self::legacy_activations(&data)?;
        Ok(self.build_snapshot(&data, lab, activations, operations.into_values().collect()))
    }

    pub(crate) fn bounded_agent_snapshot(
        &self,
        include_operations: bool,
        envelope_budget: usize,
    ) -> Result<Value, AppError> {
        let data = self.data.lock().unwrap();
        let lab = DEFAULT_LAB_ID;
        let base = self.build_snapshot(&data, lab, Vec::new(), Vec::new());
        let mut snapshot = self.agent_projection(&base)?;
        // CallToolResult carries both structured JSON and its escaped text representation.
        // Leave room for the fixed envelope in addition to the projected JSON itself.
        let mut remaining = envelope_budget
            .checked_sub(256)
            .ok_or_else(snapshot_too_large)?;
        consume_snapshot_budget(&mut remaining, &snapshot, false)?;

        let mut activations = BTreeMap::new();
        for activation in data
            .activations
            .values()
            .filter(|activation| activation.lab_id == lab)
        {
            let mut activation = activation.clone();
            activation.project_current_instances(&base.runtime);
            let projected = self.agent_projection(&activation)?;
            consume_snapshot_budget(&mut remaining, &projected, !activations.is_empty())?;
            activations.insert(activation.id.clone(), projected);
        }
        data.receipts
            .visit_lab_activations(lab, envelope_budget, |id, payload| {
                if !activations.contains_key(id) {
                    let mut activation: Activation =
                        serde_json::from_str(payload).map_err(|_| {
                            AppError::new(
                                "RECEIPT_READ_FAILED",
                                "Stored activation metadata is unreadable",
                            )
                        })?;
                    activation.project_current_instances(&base.runtime);
                    let projected = self.agent_projection(activation)?;
                    consume_snapshot_budget(&mut remaining, &projected, !activations.is_empty())?;
                    activations.insert(id.to_owned(), projected);
                }
                Ok(())
            })?;
        snapshot["activations"] = Value::Array(activations.into_values().collect());

        if include_operations {
            let mut operations = BTreeMap::new();
            for operation in data
                .operations
                .values()
                .filter(|operation| operation.lab_id == lab)
            {
                let projected = self.agent_projection(data.project_progress(operation))?;
                consume_snapshot_budget(&mut remaining, &projected, !operations.is_empty())?;
                operations.insert(operation.request_id.clone(), projected);
            }
            data.receipts
                .visit_lab_operations(lab, envelope_budget, |key, payload| {
                    if !operations.contains_key(key) {
                        let projected = self.agent_receipt_projection(payload)?;
                        consume_snapshot_budget(
                            &mut remaining,
                            &projected,
                            !operations.is_empty(),
                        )?;
                        operations.insert(key.to_owned(), projected);
                    }
                    Ok(())
                })?;
            snapshot["operations"] = Value::Array(operations.into_values().collect());
        }
        Ok(snapshot)
    }

    fn agent_projection(&self, value: impl Serialize) -> Result<Value, AppError> {
        let mut value = serde_json::to_value(value).map_err(|_| {
            AppError::new("INTERNAL_ERROR", "Could not encode the runtime snapshot")
        })?;
        self.runtime.environment.project_agent(&mut value);
        Ok(value)
    }

    fn agent_receipt_projection(&self, payload: &str) -> Result<Value, AppError> {
        let mut value = serde_json::from_str(payload).map_err(|_| {
            AppError::new(
                "RECEIPT_READ_FAILED",
                "Stored receipt metadata is unreadable",
            )
        })?;
        self.runtime.environment.project_agent(&mut value);
        Ok(value)
    }

    fn legacy_activations(data: &Data) -> Result<Vec<Activation>, AppError> {
        let mut activations: BTreeMap<_, _> = data
            .receipts
            .activations_for_lab(DEFAULT_LAB_ID)
            .map_err(receipt_read_error)?
            .into_iter()
            .map(|activation| (activation.id.clone(), activation))
            .collect();
        activations.extend(
            data.activations
                .iter()
                .filter(|(_, activation)| activation.lab_id == DEFAULT_LAB_ID)
                .map(|(id, activation)| (id.clone(), activation.clone())),
        );
        Ok(activations.into_values().collect())
    }

    pub fn compact_snapshot(&self) -> Result<Snapshot, AppError> {
        self.compact_snapshot_for_lab(DEFAULT_LAB_ID)
    }

    pub fn compact_snapshot_for_lab(&self, lab: &str) -> Result<Snapshot, AppError> {
        validate_lab(lab)?;
        let data = self.data.lock().unwrap();
        let mut operations: Vec<_> = data
            .operations
            .values()
            .filter(|operation| operation.lab_id == lab)
            .map(|operation| data.project_progress(operation))
            .collect();
        operations.extend(
            data.receipts
                .history_for_lab(lab, None, 12, &HistoryFilter::default())
                .map_err(receipt_read_error)?
                .operations,
        );
        Ok(self.build_snapshot(
            &data,
            lab,
            data.activations
                .values()
                .filter(|activation| {
                    activation.lab_id == lab && Data::current_activation(activation)
                })
                .cloned()
                .collect(),
            operations,
        ))
    }

    pub(crate) fn operation_history_view(
        &self,
        lab: &str,
        after: Option<(&HistoryCursor, u64)>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> Result<(HistoryPage, crate::events::Change, u64, bool), AppError> {
        validate_lab(lab)?;
        if !(1..=200).contains(&limit) {
            return Err(AppError::new(
                "INVALID_LIMIT",
                "Receipt history limit must be 1..200",
            ));
        }
        if filter.state.as_deref().is_some_and(|state| {
            !matches!(
                state,
                "queued" | "running" | "succeeded" | "partial" | "failed" | "interrupted"
            )
        }) {
            return Err(AppError::new(
                "INVALID_FILTER",
                "Unknown operation state filter",
            ));
        }
        let data = self.data.lock().unwrap();
        let reset = after.is_some_and(|(_, revision)| revision != data.config_revision);
        let cursor = after.filter(|_| !reset).map(|(cursor, _)| cursor);
        let page = data
            .receipts
            .history_for_lab(lab, cursor, limit, filter)
            .map_err(receipt_read_error)?;
        Ok((page, self.changes.current(), data.config_revision, reset))
    }

    fn build_snapshot(
        &self,
        data: &Data,
        lab_id: &str,
        mut activations: Vec<Activation>,
        operations: Vec<Operation>,
    ) -> Snapshot {
        let (mut runtime, change) = self.runtime.view_lab(lab_id, data.config.commands.keys());
        runtime.sort_by(|a, b| a.command_id.cmp(&b.command_id));
        for activation in &mut activations {
            activation.project_current_instances(&runtime);
        }
        Snapshot {
            session_id: change.session_id,
            lab_id: lab_id.into(),
            revision: change.revision,
            config_revision: data.config_revision,
            config: data.config.clone(),
            runtime,
            activations,
            operations,
            startup_warning: data
                .storage_warning
                .clone()
                .or_else(|| data.initial_warning.clone()),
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
        if let Some(operation) = data.operations.get(&id).or_else(|| {
            data.operations
                .values()
                .find(|operation| operation.id == id)
        }) {
            return Ok(data.project_progress(operation));
        }
        data.receipts
            .operation(&id)
            .map_err(receipt_read_error)?
            .ok_or_else(|| {
                AppError::new(
                    "OPERATION_NOT_FOUND",
                    "No operation has this ID or request key",
                )
            })
    }

    pub fn submit(
        self: &Arc<Self>,
        request: OperationRequest,
        actor: Actor,
    ) -> Result<Operation, AppError> {
        self.submit_in_lab(request, actor, DEFAULT_LAB_ID)
    }

    pub fn submit_in_lab(
        self: &Arc<Self>,
        mut request: OperationRequest,
        actor: Actor,
        lab_id: &str,
    ) -> Result<Operation, AppError> {
        validate_lab(lab_id)?;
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
        let intent = OriginalIntent::new(&request, lab_id);
        if let Some(receipt) = data.operation_by_request(&request.request_id)? {
            if !receipt.matches_intent(&intent) {
                return Err(AppError::new(
                    "IDEMPOTENCY_CONFLICT",
                    "This request key was already used for different or ambiguous arguments",
                ));
            }
            if actor.kind == "mcp"
                && !crate::security::safe_agent_routes(&serde_json::to_value(&receipt).unwrap())
            {
                return Err(AppError::new("UNSAFE_IDENTIFIER", "This operation cannot be exposed to automation. Repair the identifier in Handy."));
            }
            return Ok(receipt);
        }
        data.flush_receipts()
            .map_err(|message| AppError::new("RECEIPT_WRITE_FAILED", message))?;
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Read a fresh snapshot; this request refers to an older Handy runtime",
            ));
        }
        #[cfg(test)]
        let fixture_lab = data.fixture_labs.contains(lab_id);
        #[cfg(not(test))]
        let fixture_lab = false;
        if lab_id != DEFAULT_LAB_ID && !fixture_lab {
            return Err(AppError::new(
                "LAB_NOT_FOUND",
                "The requested lab is not available",
            ));
        }
        if request.action == Action::Start
            && data
                .operations
                .values()
                .filter(|op| op.action == Action::Start && Data::active_operation(op))
                .count()
                >= self.start_limit()
        {
            return Err(AppError::new(
                "RUNTIME_BUSY",
                "The start queue is full; stopping and releasing services remain available",
            ));
        }
        let mut new_activation = None;
        let mut selected_activation = None;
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
                let mut ids: Vec<_> = resolve_operation_target(&data.config, target)?;
                ids.sort();
                if ids.is_empty() {
                    return Err(AppError::new(
                        "EMPTY_TARGET",
                        "The target contains no services",
                    ));
                }
                let id = Uuid::new_v4().to_string();
                new_activation = Some(Activation {
                    id: id.clone(),
                    lab_id: lab_id.into(),
                    instance_ids: Vec::new(),
                    current_instance_ids: None,
                    target: target.clone(),
                    actor: actor.clone(),
                    state: "starting".into(),
                    service_ids: Vec::new(),
                    retry_cleanup: false,
                    observed_service_ids: BTreeSet::new(),
                    acquired_generations: BTreeMap::new(),
                });
                (ids, Some(id))
            }
            Action::Stop => {
                let selected = match (&request.target, &request.activation_id) {
                    (Some(target), None) if actor.kind == "ui" => {
                        let mut matching = data.activations.values().filter(|activation| {
                            activation.lab_id == lab_id
                                && activation.target == *target
                                && activation.actor.kind == "ui"
                        });
                        matching
                            .clone()
                            .find(|activation| activation.owns())
                            .or_else(|| matching.find(|activation| activation.state == "starting"))
                            .cloned()
                    }
                    (None, Some(id)) => Some(match data.activations.get(id) {
                        Some(activation) => activation.clone(),
                        None => data
                            .receipts
                            .activation(id)
                            .map_err(receipt_read_error)?
                            .ok_or_else(|| {
                                AppError::new("ACTIVATION_NOT_FOUND", "Unknown activation ID")
                            })?,
                    }),
                    _ => {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "Stop requires an activation ID or a desktop target",
                        ))
                    }
                };
                if let Some(activation) = selected {
                    if activation.lab_id != lab_id {
                        return Err(AppError::new(
                            "ACTIVATION_NOT_FOUND",
                            "Unknown activation ID in this lab",
                        ));
                    }
                    if activation.state == "interrupted" {
                        return Err(AppError::new("OWNERSHIP_LOST", "This activation predates the current runtime; inspect external services"));
                    }
                    // An earlier queued start can acquire additional members before this release runs.
                    let ids = if activation.state == "starting" {
                        data.operations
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
                    let id = activation.id.clone();
                    selected_activation = Some(activation);
                    (ids, Some(id))
                } else {
                    let mut ids =
                        resolve_operation_target(&data.config, request.target.as_ref().unwrap())?;
                    ids.sort();
                    (ids, None)
                }
            }
        };
        if actor.kind == "mcp" {
            let selected = selected_activation.as_ref().or(new_activation.as_ref());
            if !crate::security::safe_agent_routes(
                &json!({"serviceIds": service_ids, "activation": selected}),
            ) {
                return Err(AppError::new("UNSAFE_IDENTIFIER", "This operation references an identifier that cannot be exposed to automation. Repair it in Handy."));
            }
        }
        // Freeze definitions and environment before admitting the operation. Configuration edits
        // are blocked while any operation is queued or running.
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
            lab_id: lab_id.into(),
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
        let stored = data.receipts.accept(&operation, new_activation.as_ref());
        #[cfg(test)]
        let stored = stored.and_then(|()| {
            if self
                .uncertain_receipt_after_commit
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                Err("Injected confirmation error after SQLite commit".into())
            } else {
                Ok(())
            }
        });
        if stored.is_err() {
            if matches!(
                data.receipts.operation_by_request(&request.request_id),
                Ok(None)
            ) {
                return Err(AppError::new(
                    "RECEIPT_WRITE_FAILED",
                    "No operation started because its receipt could not be saved",
                ));
            }
            let error = receipt_uncertain(&request.request_id);
            operation.state = "interrupted".into();
            operation.error = Some(error.clone());
            if let Some(activation) = &mut new_activation {
                activation.state = "interrupted".into();
            }
            data.operations
                .insert(request.request_id, operation.clone());
            data.uncertain_admission = Some((operation, new_activation));
            data.storage_warning = Some(error.message.clone());
            self.changes.notify();
            return Err(error);
        }
        if let Some(activation) = new_activation {
            data.activations.insert(activation.id.clone(), activation);
        }
        data.operations
            .insert(request.request_id, operation.clone());
        self.changes.notify();
        slot.send(operation.clone());
        Ok(operation)
    }

    async fn execute(self: Arc<Self>, mut operation: Operation) {
        let _guard = self.gate.lock().await;
        let config = {
            let mut data = self.data.lock().unwrap();
            if data.closing {
                operation.state = "interrupted".into();
                operation.error = Some(AppError::new(
                    "SHUTTING_DOWN",
                    "Queued operation was not executed because Handy is shutting down",
                ));
                if operation.action == Action::Start {
                    if let Some(id) = &operation.activation_id {
                        data.activations.get_mut(id).unwrap().state = "interrupted".into();
                    }
                }
                self.checkpoint(&mut data, &operation);
                return;
            }
            operation.state = "running".into();
            self.checkpoint(&mut data, &operation);
            data.config.clone()
        };
        for id in &operation.service_ids {
            let instance = InstanceKey::new(&operation.lab_id, id);
            let command = &config.commands[id];
            let project = &config.projects[&command.project_id];
            let mut acquisition = None;
            let intended_generation = if operation.action == Action::Stop {
                let data = self.data.lock().unwrap();
                operation
                    .activation_id
                    .as_ref()
                    .and_then(|activation_id| data.activations.get(activation_id))
                    .and_then(|activation| activation.acquired_generations.get(id))
                    .cloned()
            } else {
                None
            };
            let outcome = if operation.action == Action::Start {
                match self
                    .runtime
                    .start_instance(&instance, command.clone(), project.clone())
                    .await
                {
                    Err(error) => Err(error),
                    Ok(StartDisposition::Observed) => {
                        acquisition = Some(StartDisposition::Observed);
                        Ok("observed")
                    }
                    Ok(StartDisposition::Managed) => {
                        // Allow immediate shell failures to surface. This is launch acknowledgement.
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        let entry = self.runtime.entry_instance(&instance);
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
                self.release_service(&operation, &instance, command, project)
                    .await
            };

            let succeeded = outcome.is_ok();
            let (outcome, message) = match outcome {
                Ok(outcome) => (outcome.into(), None),
                Err(error) => (
                    "failed".into(),
                    Some(self.runtime.environment.redact(&error)),
                ),
            };
            let entry = self.runtime.entry_instance(&instance);
            let generation =
                if operation.action == Action::Stop && operation.activation_id.is_some() {
                    intended_generation
                } else {
                    entry.generation_id
                };
            operation.results.push(ServiceResult {
                command_id: id.clone(),
                instance_id: Some(entry.instance_id),
                generation_id: generation.clone(),
                lab_id: Some(entry.lab_id),
                outcome,
                status: entry.status,
                message,
            });
            let mut data = self.data.lock().unwrap();
            if let Some(activation) = operation
                .activation_id
                .as_ref()
                .and_then(|id| data.activations.get_mut(id))
            {
                if let Some(acquired) = acquisition {
                    activation.service_ids.push(id.clone());
                    activation.instance_ids.push(instance.encoded());
                    if acquired == StartDisposition::Observed {
                        activation.observed_service_ids.insert(id.clone());
                    } else if let Some(generation) = generation {
                        activation
                            .acquired_generations
                            .insert(id.clone(), generation);
                    }
                } else if operation.action == Action::Stop && succeeded {
                    activation.service_ids.retain(|held| held != id);
                    activation
                        .instance_ids
                        .retain(|held| held != &instance.encoded());
                    activation.observed_service_ids.remove(id);
                    activation.acquired_generations.remove(id);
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
            .and_then(|id| data.activations.get_mut(id))
        {
            if operation.action == Action::Stop {
                activation.retry_cleanup = failures != 0;
            }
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
        instance: &InstanceKey,
        command: &HandyCommand,
        project: &Project,
    ) -> Result<&'static str, String> {
        let explicit_desktop = operation.activation_id.is_none() && operation.actor.kind == "ui";
        let current_generation = self.runtime.entry_instance(instance).generation_id;
        {
            let data = self.data.lock().unwrap();
            if let Some(id) = &operation.activation_id {
                let Some(activation) = data.activations.get(id) else {
                    return Ok("already_released");
                };
                if !activation.service_ids.contains(&command.id) {
                    return Ok("already_released");
                }
                if activation.observed_service_ids.contains(&command.id) {
                    return Ok("external_or_stopped");
                }
                if activation.acquired_generations.get(&command.id) != current_generation.as_ref() {
                    return Ok("already_released");
                }
            }
            if data.activations.values().any(|activation| {
                activation.lab_id == operation.lab_id
                    && activation.owns()
                    && Some(&activation.id) != operation.activation_id.as_ref()
                    && activation.service_ids.contains(&command.id)
                    && if activation.observed_service_ids.contains(&command.id) {
                        explicit_desktop && current_generation.is_none()
                    } else {
                        activation.acquired_generations.get(&command.id)
                            == current_generation.as_ref()
                    }
            }) {
                return Ok("retained");
            }
        }
        self.runtime
            .release_instance(instance, command, project, explicit_desktop)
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
        data.operations
            .insert(operation.request_id.clone(), operation.clone());
        data.dirty_operations
            .insert(operation.request_id.clone(), operation.clone());
        if let Some(activation) = operation
            .activation_id
            .as_ref()
            .and_then(|id| data.activations.get(id))
        {
            data.dirty_activations
                .insert(activation.id.clone(), activation.clone());
        }
        if data.flush_receipts().is_err() {
            data.storage_warning = Some("Operation progress could not be saved; the last durable checkpoint remains authoritative after restart".into());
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

fn receipt_read_error(message: String) -> AppError {
    AppError::new("RECEIPT_READ_FAILED", message)
}

fn default_lab_id() -> String {
    DEFAULT_LAB_ID.into()
}

pub(crate) fn validate_lab(id: &str) -> Result<(), AppError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(AppError::new(
            "INVALID_LAB",
            "Lab IDs must contain 1–128 letters, digits, hyphens or underscores",
        ));
    }
    Ok(())
}

fn resolve_operation_target(config: &Config, target: &TargetRef) -> Result<Vec<String>, AppError> {
    config
        .ensure_target_exists(target)
        .map_err(|error| AppError::new("TARGET_NOT_FOUND", error))?;
    Ok(config.resolve(target)?.into_iter().collect())
}

fn snapshot_too_large() -> AppError {
    AppError::new(
        "RESPONSE_TOO_LARGE",
        "Use a compact view or paged history to retrieve this result",
    )
}

fn consume_snapshot_budget(
    remaining: &mut usize,
    value: &Value,
    needs_comma: bool,
) -> Result<(), AppError> {
    struct EnvelopeBytes(usize);

    impl std::io::Write for EnvelopeBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            // The minified object is copied verbatim into structuredContent. In text,
            // its quotation marks and backslashes acquire one more escape byte.
            let escaped = bytes
                .iter()
                .filter(|byte| matches!(**byte, b'"' | b'\\'))
                .count();
            self.0 = self
                .0
                .saturating_add(bytes.len().saturating_mul(2))
                .saturating_add(escaped);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut bytes = EnvelopeBytes(if needs_comma { 2 } else { 0 });
    serde_json::to_writer(&mut bytes, value)
        .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not size the runtime snapshot"))?;
    *remaining = remaining
        .checked_sub(bytes.0)
        .ok_or_else(snapshot_too_large)?;
    Ok(())
}
