#[path = "desktop_log_history.rs"]
mod desktop_log_history;
#[path = "lab_application.rs"]
mod lab_application;
#[path = "startup_recovery.rs"]
mod startup_recovery;
pub use desktop_log_history::{DesktopLogHistoryPage, DesktopLogHistoryRequest};
#[path = "reuse_catalog.rs"]
mod reuse_catalog;
use crate::dependency_graph::{ExecutionGraph, ReadinessPolicy};
use crate::lab_isolation::{
    lab_records::LabRecords, lab_resources::CleanupPreview, lab_snapshots::VersionReference,
};
use lab_application::{IsolatedAllocation, PendingLabRestore};
pub use lab_application::{
    LabCleanupApply, LabCleanupRequest, LabCleanupResult, LabInspection, LabProcessBindingRequest,
    LabRestoreApply, LabRestoreRequest,
};
pub(crate) use reuse_catalog::{service_name_filter, ReuseFacts};
#[path = "integration_application.rs"]
mod integration_application;
pub use integration_application::{IntegrationApply, IntegrationPreview, IntegrationReceipt};
#[path = "container_settings_application.rs"]
mod container_settings_application;
#[path = "endpoint_bridge.rs"]
mod endpoint_bridge;
#[path = "image_catalog_bridge.rs"]
mod image_catalog_bridge;
#[path = "network_application.rs"]
mod network_application;
pub(crate) use container_settings_application::ApprovedContainerSettings;
pub use container_settings_application::{
    ContainerDataSettings, ContainerSettings, ContainerSettingsPreview, ContainerSettingsRequest,
    ContainerSettingsSummary, ContainerSettingsView, GatewaySettings,
};
#[path = "portable_application_export.rs"]
mod portable_application_export;
#[path = "portable_application_import.rs"]
mod portable_application_import;
#[path = "portable_bindings_application.rs"]
mod portable_bindings_application;
#[path = "resource_application.rs"]
mod resource_application;
pub use resource_application::{
    ResourcePlan, ResourcePolicyView, ResourceStatus, ResourceUsageView,
};
#[path = "readiness_application.rs"]
mod readiness_application;
use crate::bindings::{
    binding_error, BindingChangeRequest, BindingOperationRequest, BindingSwitchPreview,
    BindingView, WorktreeBinding, WorktreeEvidence,
};
use crate::definition_store::DefinitionStore;
use crate::definitions::{
    AppliedDefinitionRequest, DefinitionApplied, DefinitionApplyRequest, DefinitionChange,
    DefinitionDiff, DefinitionDocument, DefinitionKind, DefinitionPreview, DefinitionRef,
    DefinitionTrustReview, DefinitionValidation, DesktopServiceChange, LocalExecution,
    ProcessExecution, TrustChange,
};
use crate::events::Changes;
use crate::instance::{InstanceKey, DEFAULT_LAB_ID};
use crate::model::{Config, Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::receipt_store::{HistoryCursor, HistoryFilter, HistoryPage, ReceiptStore};
use crate::runtime::{
    LaunchSettings, LogEntry, ProcessStatus, RuntimeEntry, RuntimeManager, StartDisposition,
};
use crate::security::Environment;
pub use image_catalog_bridge::{ComposeSourceBinding, ContainerBinding};
use image_catalog_bridge::{DurableBuildIntent, DurableImageIntent, ImageOperations};
pub use network_application::{ConnectivityView, ContainerConnectivity};
pub use readiness_application::LaunchPlanView;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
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
    #[serde(skip)]
    full_definition_control: bool,
}

impl Actor {
    pub fn desktop() -> Self {
        Self {
            kind: "ui".into(),
            session_id: "desktop".into(),
            full_definition_control: false,
        }
    }
    pub fn agent() -> Self {
        Self {
            kind: "mcp".into(),
            session_id: Uuid::new_v4().to_string(),
            full_definition_control: false,
        }
    }

    pub(crate) fn for_full_definition_control(mut self) -> Self {
        self.full_definition_control = true;
        self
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
    Build,
    Start,
    Stop,
    Restart,
    Switch,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginalIntent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_revision: Option<u64>,
    version: u8,
    action: Action,
    target: Option<TargetRef>,
    activation_id: Option<String>,
    expected_session_id: String,
    #[serde(default = "default_lab_id")]
    lab_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<BindingOperationRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<DurableImageIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build: Option<DurableBuildIntent>,
}

impl OriginalIntent {
    fn new(request: &OperationRequest, lab_id: &str) -> Self {
        Self {
            external_revision: None,
            version: 1,
            action: request.action,
            target: request.target.clone(),
            activation_id: request.activation_id.clone(),
            expected_session_id: request.expected_session_id.clone(),
            lab_id: lab_id.into(),
            binding: None,
            image: None,
            build: None,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_alias: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readiness: Vec<crate::readiness_scheduler::NodeResult>,
    pub error: Option<AppError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_intent: Option<OriginalIntent>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub durable_state: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub durable_result_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_artifact: Option<crate::execution_bindings::local_build::BuildArtifact>,
}

impl Operation {
    fn matches_intent(&self, intent: &OriginalIntent) -> bool {
        if let Some(original) = &self.original_intent {
            return original == intent;
        }
        // The old desktop target path and an explicit desktop release could produce
        // identical receipts containing only the chosen activation.
        if intent.external_revision.is_some()
            || (self.action == Action::Stop
                && self.actor.kind == "ui"
                && self.activation_id.is_some())
        {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    readiness_graph: Option<ExecutionGraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_operation_id: Option<String>,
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

struct PendingDefinitionPreview {
    deadline: Instant,
    scope: String,
    full_control: bool,
    response: DefinitionPreview,
    document: DefinitionDocument,
}

#[derive(Clone)]
struct PendingBinding {
    key: InstanceKey,
    binding_id: Option<String>,
    revision: u64,
    generation: String,
    activation: String,
    evidence: Option<WorktreeEvidence>,
    deadline: Instant,
}

struct Data {
    resource_policy: crate::resource_policy::ResourcePolicy,
    unconfirmed_resource_policy: Option<crate::resource_policy::ResourcePolicy>,
    resource_previews: BTreeMap<String, resource_application::PendingResourcePolicy>,
    lab_records: Arc<LabRecords>,
    recovery: startup_recovery::Recovery,
    integration_previews: BTreeMap<String, integration_application::PendingIntegration>,
    lab_cleanup_previews: BTreeMap<String, CleanupPreview>,
    lab_restore_previews: BTreeMap<String, PendingLabRestore>,
    lab_cleanup_active: BTreeSet<String>,
    isolated_allocations: std::collections::HashMap<InstanceKey, IsolatedAllocation>,
    image_operations: ImageOperations,
    readiness_locks: std::collections::HashMap<InstanceKey, std::sync::Weak<AsyncMutex<()>>>,
    readiness_cancellations: BTreeMap<String, tokio::sync::watch::Sender<bool>>,
    readiness_probe_slots: Arc<tokio::sync::Semaphore>,
    readiness_launch_slots: Arc<tokio::sync::Semaphore>,
    readiness_turns: std::collections::HashMap<InstanceKey, std::collections::VecDeque<String>>,
    readiness_probe_epoch: u64,
    readiness_monitors:
        std::collections::HashMap<(InstanceKey, String), readiness_application::ProbeWatch>,
    config: Config,
    config_revision: u64,
    definitions: DefinitionDocument,
    binding_previews: BTreeMap<String, PendingBinding>,
    binding_operations: BTreeMap<String, PendingBinding>,
    binding_overrides: std::collections::HashMap<InstanceKey, String>,
    previews: BTreeMap<String, PendingDefinitionPreview>,
    portable_import_previews: BTreeMap<String, portable_application_import::PendingPortableImport>,
    unconfirmed_definitions: Option<(DefinitionDocument, Option<String>)>,
    receipts: ReceiptStore,
    operations: BTreeMap<String, Operation>,
    activations: BTreeMap<String, Activation>,
    dirty_operations: BTreeMap<String, Operation>,
    dirty_activations: BTreeMap<String, Activation>,
    uncertain_admission: Option<(Operation, Option<Activation>)>,
    initial_warning: Option<String>,
    storage_warning: Option<String>,
    closing: bool,
    shutdown_cancelled_operations: HashSet<String>,
    #[cfg(test)]
    fixture_labs: BTreeSet<String>,
}

impl Data {
    pub(super) fn selected_standard_worktree<'a>(
        &'a self,
        definitions: &'a DefinitionDocument,
        target: Option<&TargetRef>,
        key: &InstanceKey,
        desired: Option<&'a VersionReference>,
    ) -> Option<(&'a str, Option<WorktreeEvidence>)> {
        if let Some(binding) = self.binding_overrides.get(key) {
            return Some((binding, None));
        }
        if let Some(VersionReference::Worktree {
            binding_id,
            revision,
            dirty,
        }) = desired
        {
            return Some((
                binding_id,
                Some(WorktreeEvidence {
                    binding_id: binding_id.clone(),
                    revision: revision.clone(),
                    dirty: *dirty,
                }),
            ));
        }
        let service = &definitions.definitions.services[key.command_id()];
        target
            .filter(|target| target.kind == TargetKind::Group)
            .and_then(|target| definitions.local.bindings.recipes.get(&target.id))
            .and_then(|bindings| bindings.get(&service.root_slot))
            .or_else(|| definitions.local.bindings.services.get(key.command_id()))
            .map(|binding| (binding.as_str(), None))
    }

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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) reuse_facts: BTreeMap<String, ReuseFacts>,
    pub session_id: String,
    pub lab_id: String,
    pub revision: u64,
    pub config_revision: u64,
    pub config: Config,
    pub runtime: Vec<RuntimeEntry>,
    pub activations: Vec<Activation>,
    pub operations: Vec<Operation>,
    pub startup_warning: Option<String>,
    pub pending_trust_service_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved_service_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogCursor {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lab_id: Option<String>,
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
    store: DefinitionStore,
    profile_directory: PathBuf,
    resource_sampler: Arc<crate::resource_telemetry::ResourceSampler>,
    port_allocator: crate::lab_isolation::port_leases::PortAllocator,
    pub runtime: Arc<RuntimeManager>,
    pub changes: Arc<Changes>,
    gate: AsyncMutex<()>,
    integration_gate: AsyncMutex<()>,
    network_gate: AsyncMutex<()>,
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
        Self::open_with_owner(directory, environment, owner)
    }

    pub(crate) fn open_with_owner(
        directory: PathBuf,
        environment: Arc<Environment>,
        owner: crate::ipc::InstanceGuard,
    ) -> Result<Arc<Self>, String> {
        let (store, loaded) = DefinitionStore::open(&directory)?;
        let lab_records = Arc::new(
            LabRecords::open(&directory)
                .map_err(|_| "Lab records could not be opened".to_owned())?,
        );
        let receipts = ReceiptStore::open(&directory)?;
        let resource_policy = crate::resource_policy::ResourcePolicy::load(&directory)?;
        let changes = Arc::new(Changes::new());
        let (queue, mut receiver) = tokio::sync::mpsc::channel(START_LIMIT + RELEASE_QUEUE_RESERVE);
        let revision = loaded.document.revision;
        let runtime = Arc::new(RuntimeManager::new(changes.clone(), environment));
        let _ = runtime.lab_records.set(Arc::clone(&lab_records));
        runtime.configuration_with_definitions(
            revision,
            &[],
            loaded.document.runtime_definitions(),
        );
        let app = Arc::new(Self {
            data: Mutex::new(Data {
                resource_policy,
                unconfirmed_resource_policy: None,
                resource_previews: BTreeMap::new(),
                lab_records,
                recovery: Default::default(),
                integration_previews: BTreeMap::new(),
                lab_cleanup_previews: BTreeMap::new(),
                lab_restore_previews: BTreeMap::new(),
                lab_cleanup_active: BTreeSet::new(),
                isolated_allocations: std::collections::HashMap::new(),
                image_operations: ImageOperations::default(),
                readiness_locks: std::collections::HashMap::new(),
                readiness_cancellations: BTreeMap::new(),
                readiness_probe_slots: Arc::new(tokio::sync::Semaphore::new(16)),
                readiness_launch_slots: Arc::new(tokio::sync::Semaphore::new(8)),
                readiness_turns: std::collections::HashMap::new(),
                readiness_probe_epoch: 0,
                readiness_monitors: std::collections::HashMap::new(),
                config: loaded.document.compatibility_view(),
                config_revision: revision,
                definitions: loaded.document,
                binding_previews: BTreeMap::new(),
                binding_operations: BTreeMap::new(),
                binding_overrides: std::collections::HashMap::new(),
                previews: BTreeMap::new(),
                portable_import_previews: BTreeMap::new(),
                unconfirmed_definitions: None,
                receipts,
                operations: BTreeMap::new(),
                activations: BTreeMap::new(),
                dirty_operations: BTreeMap::new(),
                dirty_activations: BTreeMap::new(),
                uncertain_admission: None,
                initial_warning: loaded.warning,
                storage_warning: None,
                closing: false,
                shutdown_cancelled_operations: HashSet::new(),
                #[cfg(test)]
                fixture_labs: BTreeSet::new(),
            }),
            store,
            resource_sampler: Arc::new(crate::resource_telemetry::ResourceSampler::new(
                directory.clone(),
            )),
            profile_directory: directory,
            port_allocator: Default::default(),
            runtime,
            changes,
            gate: AsyncMutex::new(()),
            integration_gate: AsyncMutex::new(()),
            network_gate: AsyncMutex::new(()),
            queue,
            #[cfg(test)]
            start_limit: START_LIMIT.into(),
            #[cfg(test)]
            uncertain_receipt_after_commit: false.into(),
            _owner: owner,
        });
        app.startup_recovery()?;
        let weak = Arc::downgrade(&app);
        tokio::spawn(async move {
            while let Some(operation) = receiver.recv().await {
                let Some(app) = weak.upgrade() else { break };
                if operation.action == Action::Start {
                    let sampler = Arc::clone(&app.resource_sampler);
                    tokio::spawn(async move {
                        let _ = sampler.sample().await;
                    });
                }
                if let Some(graph) = app.graph_for_start(&operation) {
                    tokio::spawn(app.execute_readiness(operation, graph));
                } else {
                    app.execute(operation).await;
                }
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
        data.require_known_lab(lab)?;
        self.compact_snapshot_for_data(&data, lab)
    }

    pub fn compact_desktop_snapshot(
        &self,
    ) -> Result<(Snapshot, BTreeMap<String, ProcessExecution>), AppError> {
        let data = self.data.lock().unwrap();
        let executions = data
            .definitions
            .local
            .execution
            .iter()
            .filter_map(|(id, record)| match &record.execution {
                LocalExecution::Process(execution) => Some((id.clone(), execution.clone())),
                LocalExecution::Legacy { .. } | LocalExecution::Unresolved => None,
            })
            .collect();
        Ok((
            self.compact_snapshot_for_data(&data, DEFAULT_LAB_ID)?,
            executions,
        ))
    }

    fn compact_snapshot_for_data(&self, data: &Data, lab: &str) -> Result<Snapshot, AppError> {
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
        data.require_known_lab(lab)?;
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
            reuse_facts: BTreeMap::new(),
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
            pending_trust_service_ids: data
                .definitions
                .local
                .execution
                .iter()
                .filter(|(_, record)| {
                    !record.approved() && !matches!(record.execution, LocalExecution::Unresolved)
                })
                .map(|(id, _)| id.clone())
                .collect(),
            unresolved_service_ids: data
                .definitions
                .local
                .portable_services
                .keys()
                .filter(|id| {
                    !data.definitions.portable_runtime_kind_valid(id)
                        || !data
                            .definitions
                            .missing_bindings_for_lab(
                                &data.definitions.definitions.services[*id],
                                lab_id,
                            )
                            .is_empty()
                })
                .cloned()
                .collect(),
        }
    }

    pub fn agent_snapshot(&self) -> Value {
        let mut snapshot = serde_json::to_value(self.snapshot()).unwrap();
        self.runtime.environment.project_agent(&mut snapshot);
        snapshot
    }

    pub fn logs(&self, request: LogRequest) -> Result<LogPage, AppError> {
        self.logs_for_lab(DEFAULT_LAB_ID, request)
    }

    pub fn logs_for_lab(&self, lab: &str, request: LogRequest) -> Result<LogPage, AppError> {
        self.data.lock().unwrap().require_known_lab(lab)?;
        if request
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID) != lab)
        {
            return Err(AppError::new(
                "INVALID_CURSOR",
                "This log cursor belongs to a different lab",
            ));
        }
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
        let snapshot = self.runtime.log_read_snapshot_lab(lab, after);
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
                    lab_id: (lab != DEFAULT_LAB_ID).then(|| lab.to_owned()),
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
        self.submit_with_lab(request, actor, None)
    }

    pub fn submit_with_lab(
        self: &Arc<Self>,
        request: OperationRequest,
        actor: Actor,
        lab_id: Option<&str>,
    ) -> Result<Operation, AppError> {
        if let Some(lab) = lab_id {
            return self.submit_in_lab(request, actor, lab);
        }
        let activation_lab = if request.action == Action::Stop {
            if let Some(id) = request.activation_id.as_deref() {
                let id = Uuid::parse_str(id)
                    .map(|value| value.to_string())
                    .unwrap_or_else(|_| id.to_owned());
                let data = self.data.lock().unwrap();
                if let Some(activation) = data.activations.get(&id) {
                    Some(activation.lab_id.clone())
                } else {
                    data.receipts
                        .activation(&id)
                        .map_err(receipt_read_error)?
                        .map(|activation| activation.lab_id)
                }
            } else {
                None
            }
        } else {
            None
        };
        self.submit_in_lab(
            request,
            actor,
            activation_lab.as_deref().unwrap_or(DEFAULT_LAB_ID),
        )
    }

    pub fn submit_in_lab(
        self: &Arc<Self>,
        request: OperationRequest,
        actor: Actor,
        lab_id: &str,
    ) -> Result<Operation, AppError> {
        self.submit_in_lab_inner(request, actor, lab_id, false, None)
    }

    // Only the full-control router may admit a target stop for a desktop claim.
    // Keep the requesting agent as the receipt actor; never impersonate the UI.
    pub(crate) fn submit_desktop_target_for_agent(
        self: &Arc<Self>,
        request: OperationRequest,
        actor: Actor,
        lab_id: &str,
    ) -> Result<Operation, AppError> {
        if actor.kind != "mcp"
            || request.action != Action::Stop
            || request.target.is_none()
            || request.activation_id.is_some()
        {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "Expected an agent target stop",
            ));
        }
        self.submit_in_lab_inner(request, actor, lab_id, true, None)
    }

    pub(crate) fn submit_external_stop(
        self: &Arc<Self>,
        request: OperationRequest,
        actor: Actor,
        lab_id: &str,
        revision: u64,
    ) -> Result<Operation, AppError> {
        if request.action != Action::Stop
            || request.activation_id.is_some()
            || lab_id != DEFAULT_LAB_ID
            || !request
                .target
                .as_ref()
                .is_some_and(|target| target.kind == TargetKind::Command)
        {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "External stop requires one exact command in Default",
            ));
        }
        self.submit_in_lab_inner(request, actor, lab_id, true, Some(revision))
    }

    fn submit_in_lab_inner(
        self: &Arc<Self>,
        mut request: OperationRequest,
        actor: Actor,
        lab_id: &str,
        allow_desktop_target: bool,
        external_revision: Option<u64>,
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
        let mut intent = OriginalIntent::new(&request, lab_id);
        intent.external_revision = external_revision;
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
        self.reconcile_definition_commit(&mut data)?;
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
        data.require_known_lab(lab_id)?;
        if data.lab_cleanup_active.contains(lab_id) {
            return Err(AppError::new(
                "LAB_REVIEW_CHANGED",
                "Wait for the lab cleanup to finish",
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
                self.reconcile_resource_policy(&mut data)?;
                let graph = self.plan_readiness(&data, &data.definitions, target, lab_id, true)?;
                if let Some(graph) = &graph {
                    ids = graph.start_order.clone();
                }
                if ids.is_empty() {
                    return Err(AppError::new(
                        "EMPTY_TARGET",
                        "The target contains no services",
                    ));
                }
                data.recovery.check_start(&data.lab_records, lab_id, &ids)?;
                let desired = data.lab_start_selections(lab_id)?;
                for id in &ids {
                    resource_application::validate_launch_limits(&data, lab_id, id)?;
                    let service = &data.definitions.definitions.services[id];
                    let key = InstanceKey::new(lab_id, id);
                    let selected_worktree = data
                        .selected_standard_worktree(
                            &data.definitions,
                            Some(target),
                            &key,
                            desired.get(id),
                        )
                        .map(|(binding, _)| binding);
                    let imported = data.definitions.local.portable_services.contains_key(id);
                    if imported && graph.is_some() {
                        // Readiness planning checked the exact scope, including isolated lab bindings.
                        continue;
                    }
                    if !data.definitions.portable_launch_bindings_ready(
                        id,
                        lab_id,
                        selected_worktree,
                        None,
                    ) {
                        return Err(AppError::new(
                            "BINDING_UNRESOLVED",
                            "Connect this service to the local resources required by its imported definition",
                        ));
                    }
                    if graph.as_ref().is_some_and(|graph| {
                        graph.nodes[id].kind == crate::dependency_graph::NodeKind::Remote
                    }) {
                        continue;
                    }
                    let record = &data.definitions.local.execution[id];
                    if !record.approved() && !data.definitions.portable_launch_approved(id) {
                        return Err(AppError::new(
                            "EXECUTION_UNAPPROVED",
                            "Review pending service execution settings in Handy before starting",
                        ));
                    }
                    if !data
                        .definitions
                        .missing_bindings_for_lab(
                            &data.definitions.definitions.services[id],
                            lab_id,
                        )
                        .is_empty()
                    {
                        return Err(AppError::new(
                            "BINDING_UNRESOLVED",
                            "Bind the service's required local inputs before starting",
                        ));
                    }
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
                    readiness_graph: graph.clone(),
                    start_operation_id: None,
                });
                (ids, Some(id))
            }
            Action::Stop => {
                let selected = match (&request.target, &request.activation_id) {
                    (Some(target), None) if actor.kind == "ui" || allow_desktop_target => {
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
                if let Some(revision) = external_revision {
                    let id = &request.target.as_ref().unwrap().id;
                    let entry = self.runtime.entry_instance(&InstanceKey::new(lab_id, id));
                    if revision != data.config_revision
                        || selected.is_some()
                        || entry.status != ProcessStatus::Running
                        || entry.managed
                        || entry.status_unknown
                        || entry.generation_id.is_some()
                    {
                        return Err(AppError::new(
                            "EXTERNAL_REVIEW_CHANGED",
                            "Refresh the service and review its external stop command again",
                        ));
                    }
                }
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
                    let ids = if let Some(graph) = &activation.readiness_graph {
                        graph
                            .release_order
                            .iter()
                            .filter(|id| {
                                activation.state == "starting"
                                    || activation.service_ids.contains(id)
                            })
                            .cloned()
                            .collect()
                    } else if activation.state == "starting" {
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
            Action::Build | Action::Switch | Action::Restart => {
                return Err(binding_error(
                    "INVALID_ARGUMENTS",
                    "Use the scoped instance replacement request",
                ));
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
        let operation = Operation {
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
            readiness: Vec::new(),
            error: None,
            original_intent: Some(intent),
            durable_state: None,
            durable_result_count: None,
            build_artifact: None,
        };
        self.admit_operation(&mut data, operation, new_activation)
    }

    fn admit_operation(
        &self,
        data: &mut Data,
        mut operation: Operation,
        mut new_activation: Option<Activation>,
    ) -> Result<Operation, AppError> {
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
        if let Some(activation) = new_activation.as_mut() {
            activation.start_operation_id = Some(operation.id.clone());
        }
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
                data.receipts.operation_by_request(&operation.request_id),
                Ok(None)
            ) {
                return Err(AppError::new(
                    "RECEIPT_WRITE_FAILED",
                    "No operation started because its receipt could not be saved",
                ));
            }
            let error = receipt_uncertain(&operation.request_id);
            operation.state = "interrupted".into();
            operation.error = Some(error.clone());
            if let Some(activation) = &mut new_activation {
                activation.state = "interrupted".into();
            }
            data.operations
                .insert(operation.request_id.clone(), operation.clone());
            data.uncertain_admission = Some((operation, new_activation));
            data.storage_warning = Some(error.message.clone());
            self.changes.notify();
            return Err(error);
        }
        if let Some(activation) = new_activation {
            if let Some(graph) = &activation.readiness_graph {
                data.readiness_cancellations
                    .insert(activation.id.clone(), tokio::sync::watch::channel(false).0);
                for id in &graph.start_order {
                    data.readiness_turns
                        .entry(InstanceKey::new(&activation.lab_id, id))
                        .or_default()
                        .push_back(activation.id.clone());
                }
            }
            data.activations.insert(activation.id.clone(), activation);
        }
        if operation.action == Action::Stop {
            if let Some(id) = &operation.activation_id {
                if let Some(sender) = data.readiness_cancellations.get(id) {
                    sender.send_replace(true);
                    data.finish_readiness_turns(id);
                }
            }
        }
        data.operations
            .insert(operation.request_id.clone(), operation.clone());
        self.changes.notify();
        slot.send(operation.clone());
        Ok(operation)
    }

    async fn execute(self: Arc<Self>, mut operation: Operation) {
        let _guard = self.gate.lock().await;
        let config = {
            let mut data = self.data.lock().unwrap();
            if data
                .shutdown_cancelled_operations
                .remove(&operation.request_id)
                || data.closing
            {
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
        if operation.action == Action::Build {
            self.execute_build_operation(&mut operation).await;
            return;
        }
        if let Some(image) = operation
            .original_intent
            .as_ref()
            .and_then(|intent| intent.image.clone())
        {
            self.execute_image_operation(&mut operation, image).await;
            return;
        }
        if matches!(operation.action, Action::Restart | Action::Switch) {
            let plan = self
                .data
                .lock()
                .unwrap()
                .binding_operations
                .remove(&operation.request_id);
            if let Some(plan) = plan {
                self.execute_binding_operation(&mut operation, plan).await;
            } else {
                operation.state = "interrupted".into();
                operation.error = Some(binding_error(
                    "BINDING_CHANGED",
                    "Replacement preflight is no longer available",
                ));
                self.checkpoint(&mut self.data.lock().unwrap(), &operation);
            }
            return;
        }
        let mut worktrees = std::collections::HashMap::new();
        if operation.action == Action::Start {
            let prepared = async {
                let (revision, selected) = {
                    let data = self.data.lock().unwrap();
                    let desired = data.lab_start_selections(&operation.lab_id)?;
                    let selected = operation
                        .service_ids
                        .iter()
                        .filter_map(|id| {
                            if data.definitions.local.containers.contains_key(id) {
                                return None;
                            }
                            let key = InstanceKey::new(&operation.lab_id, id);
                            data.selected_standard_worktree(
                                &data.definitions,
                                operation.target.as_ref(),
                                &key,
                                desired.get(id),
                            )
                            .map(|(binding, evidence)| (id.clone(), binding.to_owned(), evidence))
                        })
                        .collect::<Vec<_>>();
                    for (id, binding, _) in &selected {
                        let key = InstanceKey::new(&operation.lab_id, id);
                        let (worktree, _, _) = Self::worktree_inputs(&data, id, binding)?;
                        self.ensure_replacement_worktree_root(&data, &key, &worktree)?;
                    }
                    (data.config_revision, selected)
                };
                for (id, binding, evidence) in selected {
                    let settings = self
                        .prepare_binding(&id, &binding, revision, &operation.id, evidence.as_ref())
                        .await?;
                    worktrees.insert(id, (settings, revision));
                }
                Ok::<_, AppError>(())
            }
            .await;
            if let Err(error) = prepared {
                operation.state = "failed".into();
                operation.error = Some(error);
                let mut data = self.data.lock().unwrap();
                if let Some(activation) = operation
                    .activation_id
                    .as_ref()
                    .and_then(|id| data.activations.get_mut(id))
                {
                    activation.state = "stopped".into();
                }
                self.checkpoint(&mut data, &operation);
                return;
            }
        }
        let release_graph = if operation.action == Action::Stop {
            operation.activation_id.as_ref().and_then(|id| {
                self.data
                    .lock()
                    .unwrap()
                    .activations
                    .get(id)
                    .and_then(|activation| activation.readiness_graph.clone())
            })
        } else {
            None
        };
        let mut protected_prerequisites = BTreeSet::new();
        for id in &operation.service_ids {
            let instance = InstanceKey::new(&operation.lab_id, id);
            let lifecycle = self.instance_lifecycle_lock(&instance);
            let _lifecycle = lifecycle.lock().await;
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
                let started = if let Some(container) =
                    self.prepare_container_start(&operation.lab_id, id).await
                {
                    match container {
                        Ok((engine, prepared, artifact)) => {
                            let started = self
                                .launch_configured_container(
                                    &instance, engine, prepared, &artifact, false,
                                )
                                .await;
                            if matches!(&started, Ok(StartDisposition::Managed)) {
                                self.record_started_image(&operation.lab_id, id, artifact);
                            }
                            started
                        }
                        Err(error) => Err(error.message),
                    }
                } else if let Some((settings, revision)) = worktrees.remove(id) {
                    match self
                        .revalidate_worktree_launch(&instance, &settings, revision, &operation.id)
                        .await
                    {
                        Ok(()) => {
                            self.runtime
                                .start_with_settings(&instance, settings, revision, false)
                                .await
                        }
                        Err(error) => Err(format!("{}: {}", error.code, error.message)),
                    }
                } else {
                    self.runtime
                        .start_instance(&instance, command.clone(), project.clone())
                        .await
                };
                match started {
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
            } else if protected_prerequisites.contains(id) {
                Err("DEPENDENT_CLEANUP_PENDING: a dependent still requires cleanup".into())
            } else {
                self.release_service(&operation, &instance, command, project)
                    .await
            };

            let succeeded = outcome.is_ok();
            if !succeeded {
                if let Some(graph) = &release_graph {
                    protected_prerequisites
                        .extend(graph.protected_prerequisites(&BTreeSet::from([id.clone()])));
                }
            }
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
                network_alias: (operation.action == Action::Start)
                    .then(|| {
                        entry
                            .container
                            .as_ref()
                            .and_then(|evidence| evidence.network_alias.clone())
                    })
                    .flatten(),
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
        let explicit_desktop = operation.activation_id.is_none()
            && operation
                .original_intent
                .as_ref()
                .is_some_and(|intent| intent.external_revision.is_some());
        let current_generation = self.runtime.entry_instance(instance).generation_id;
        {
            let data = self.data.lock().unwrap();
            // A target with no activation still requires execution approval, even
            // when an ordinary release will not invoke external cleanup.
            if operation.activation_id.is_none()
                && current_generation.is_none()
                && data
                    .definitions
                    .local
                    .execution
                    .get(&command.id)
                    .is_some_and(|record| {
                        !record.approved()
                            && !matches!(record.execution, LocalExecution::Unresolved)
                    })
            {
                return Err("EXECUTION_UNAPPROVED: review the service in Handy".into());
            }
            if operation
                .original_intent
                .as_ref()
                .and_then(|intent| intent.external_revision)
                .is_some_and(|revision| revision != data.config_revision)
            {
                return Err("EXTERNAL_REVIEW_CHANGED: refresh before stopping".into());
            }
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
                    self.data
                        .lock()
                        .unwrap()
                        .isolated_allocations
                        .remove(instance);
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
            let mut data = self.data.lock().unwrap();
            if self.reconcile_definition_commit(&mut data).is_err() {
                return;
            }
            (data.config.clone(), data.config_revision)
        };
        self.runtime.refresh_statuses(&config, revision).await;
    }

    pub async fn shutdown(&self) -> bool {
        let lifecycle_locks = {
            let mut data = self.data.lock().unwrap();
            data.closing = true;
            data.readiness_probe_epoch = data.readiness_probe_epoch.wrapping_add(1);
            let queued = data
                .operations
                .values()
                .filter(|operation| operation.state == "queued")
                .map(|operation| operation.request_id.clone())
                .collect::<Vec<_>>();
            data.shutdown_cancelled_operations.extend(queued);
            self.changes.notify();
            for sender in data.readiness_cancellations.values() {
                sender.send_replace(true);
            }
            data.readiness_locks
                .values()
                .filter_map(std::sync::Weak::upgrade)
                .collect::<Vec<_>>()
        };
        let _guard = self.gate.lock().await;
        let mut lifecycle_guards = Vec::with_capacity(lifecycle_locks.len());
        for lock in lifecycle_locks {
            lifecycle_guards.push(lock.lock_owned().await);
        }
        let prerequisites = {
            let data = self.data.lock().unwrap();
            let mut prerequisites = crate::runtime::ShutdownDependencies::new();
            for activation in data
                .activations
                .values()
                .filter(|activation| activation.owns())
            {
                let Some(graph) = &activation.readiness_graph else {
                    continue;
                };
                let owned = |id: &str| {
                    let key = InstanceKey::new(&activation.lab_id, id);
                    let entry = self.runtime.entry_instance(&key);
                    (entry.managed
                        && activation.acquired_generations.get(id) == entry.generation_id.as_ref())
                    .then_some(key)
                };
                for id in activation.acquired_generations.keys() {
                    let Some(service) = owned(id) else { continue };
                    for prerequisite in graph.protected_prerequisites(&BTreeSet::from([id.clone()]))
                    {
                        if prerequisite == *id {
                            continue;
                        }
                        if let Some(prerequisite) = owned(&prerequisite) {
                            prerequisites
                                .entry(service.clone())
                                .or_default()
                                .insert(prerequisite);
                        }
                    }
                }
            }
            prerequisites
        };
        let successful = self.runtime.shutdown_with_dependencies(prerequisites).await;
        if !successful {
            self.reopen_after_incomplete_shutdown();
        }
        successful
    }

    fn reopen_after_incomplete_shutdown(&self) {
        let mut data = self.data.lock().unwrap();
        let mut updated = Vec::new();
        for activation in data
            .activations
            .values_mut()
            .filter(|activation| activation.owns())
        {
            activation.acquired_generations.retain(|id, generation| {
                let entry = self
                    .runtime
                    .entry_instance(&InstanceKey::new(&activation.lab_id, id));
                let retained =
                    entry.managed && entry.generation_id.as_deref() == Some(generation.as_str());
                if retained {
                    self.runtime
                        .reset_probe_health(&InstanceKey::new(&activation.lab_id, id), generation);
                }
                retained
            });
            activation.service_ids.retain(|id| {
                activation.acquired_generations.contains_key(id)
                    || activation.observed_service_ids.contains(id)
            });
            activation.instance_ids = activation
                .service_ids
                .iter()
                .map(|id| InstanceKey::new(&activation.lab_id, id).encoded())
                .collect();
            activation.retry_cleanup = !activation.acquired_generations.is_empty();
            activation.state = if activation.service_ids.is_empty() {
                "stopped"
            } else {
                "partial"
            }
            .into();
            updated.push(activation.clone());
        }
        for activation in updated {
            data.dirty_activations
                .insert(activation.id.clone(), activation);
        }
        if data.flush_receipts().is_err() {
            data.storage_warning = Some("Shutdown cleanup progress could not be saved".into());
        }
        data.closing = false;
        self.changes.notify();
    }

    pub fn clear_logs(&self) -> u64 {
        self.runtime.clear_logs()
    }

    pub fn clear_logs_for_lab(&self, lab: &str) -> Result<u64, AppError> {
        self.data.lock().unwrap().require_known_lab(lab)?;
        Ok(self.runtime.clear_logs_lab(lab))
    }

    fn edit(
        &self,
        expected_revision: u64,
        mutate: impl FnOnce(&mut Config) -> Result<(), String>,
    ) -> Result<Config, AppError> {
        self.edit_as(expected_revision, &Actor::desktop(), mutate)
    }

    fn edit_as(
        &self,
        expected_revision: u64,
        actor: &Actor,
        mutate: impl FnOnce(&mut Config) -> Result<(), String>,
    ) -> Result<Config, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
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
        let mut document = data.definitions.clone();
        document.sync_actor_config(next.clone(), data.config_revision + 1, actor);
        self.require_edit_safe(&data, &document)?;
        self.commit_definitions(&mut data, document, None)?;
        Ok(next)
    }

    pub fn list_bindings(
        &self,
        lab: &str,
        service_id: Option<&str>,
    ) -> Result<Vec<BindingView>, AppError> {
        self.binding_views(lab, service_id, false)
    }

    pub fn list_desktop_bindings(
        &self,
        lab: &str,
        service_id: Option<&str>,
    ) -> Result<Vec<BindingView>, AppError> {
        self.binding_views(lab, service_id, true)
    }

    fn binding_views(
        &self,
        lab: &str,
        service_id: Option<&str>,
        desktop: bool,
    ) -> Result<Vec<BindingView>, AppError> {
        validate_lab(lab)?;
        let data = self.data.lock().unwrap();
        let slot = service_id
            .map(|id| {
                data.definitions
                    .definitions
                    .services
                    .get(id)
                    .map(|service| service.root_slot.as_str())
                    .ok_or_else(|| binding_error("TARGET_NOT_FOUND", "Unknown service ID"))
            })
            .transpose()?;
        Ok(data
            .definitions
            .local
            .bindings
            .worktrees
            .values()
            .filter(|binding| slot.is_none_or(|slot| slot == binding.slot))
            .map(|binding| binding.view(desktop))
            .collect())
    }

    pub fn inspect_binding(&self, lab: &str, id: &str) -> Result<BindingView, AppError> {
        self.binding_view(lab, id, false)
    }

    pub fn inspect_desktop_binding(&self, lab: &str, id: &str) -> Result<BindingView, AppError> {
        self.binding_view(lab, id, true)
    }

    fn binding_view(&self, lab: &str, id: &str, desktop: bool) -> Result<BindingView, AppError> {
        validate_lab(lab)?;
        self.data
            .lock()
            .unwrap()
            .definitions
            .local
            .bindings
            .worktrees
            .get(id)
            .map(|binding| binding.view(desktop))
            .ok_or_else(|| binding_error("BINDING_NOT_FOUND", "Unknown worktree binding"))
    }

    pub fn preview_binding_change(
        &self,
        change: BindingChangeRequest,
        expected_config_revision: u64,
    ) -> Result<DefinitionPreview, AppError> {
        self.preview_binding_change_as(change, expected_config_revision, &Actor::desktop())
    }

    pub(crate) fn preview_binding_change_as(
        &self,
        change: BindingChangeRequest,
        expected_config_revision: u64,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        if !data
            .definitions
            .definitions
            .binding_slots
            .contains(&change.slot)
        {
            return Err(binding_error(
                "BINDING_INVALID",
                "Select a declared root slot",
            ));
        }
        let id = change
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if change
            .environment
            .iter()
            .filter_map(|entry| entry.value.as_ref())
            .any(|value| self.runtime.environment.redact(value) != *value)
        {
            return Err(binding_error(
                "BINDING_INVALID",
                "Use a named credential reference for sensitive environment values",
            ));
        }
        let candidate = WorktreeBinding::from_change(id.clone(), &change)?;
        let mut next = data.definitions.clone();
        next.revision += 1;
        if let Some(service_id) = &change.service_id {
            let slot = next
                .definitions
                .services
                .get(service_id)
                .map(|service| service.root_slot.as_str());
            if slot != Some(&candidate.slot) {
                return Err(binding_error(
                    "BINDING_INVALID",
                    "The service must declare the binding's root slot",
                ));
            }
            next.local
                .bindings
                .services
                .insert(service_id.clone(), id.clone());
        }
        if let Some(recipe_id) = &change.recipe_id {
            let target = TargetRef {
                kind: TargetKind::Group,
                id: recipe_id.clone(),
            };
            let members = data.config.resolve(&target)?;
            if !members
                .iter()
                .any(|id| next.definitions.services[id].root_slot == candidate.slot)
            {
                return Err(binding_error(
                    "BINDING_INVALID",
                    "The recipe has no service in this root slot",
                ));
            }
            next.local
                .bindings
                .recipes
                .entry(recipe_id.clone())
                .or_default()
                .insert(candidate.slot.clone(), id.clone());
        }
        let view = candidate.view(false);
        let previous = next.local.bindings.worktrees.insert(id.clone(), candidate);
        self.ensure_lab_worktree_retargets(&data, &next)?;
        let mut preview = self.create_definition_preview(&mut data, next, Vec::new(), actor)?;
        let mut before = previous.map_or(Value::Null, |binding| json!(binding.view(false)));
        let mut after =
            json!({"binding":view,"serviceId":change.service_id,"recipeId":change.recipe_id});
        self.runtime.environment.project_agent(&mut before);
        self.runtime.environment.project_agent(&mut after);
        preview.validation.diff.push(DefinitionDiff {
            field: id,
            before,
            after,
        });
        data.previews.get_mut(&preview.preview_id).unwrap().response = preview.clone();
        Ok(preview)
    }

    fn sole_binding_owner(
        &self,
        data: &Data,
        key: &InstanceKey,
    ) -> Result<(String, crate::runtime::RuntimeEntry), AppError> {
        let entry = self.runtime.entry_instance(key);
        let Some(generation) = entry.generation_id.as_ref().filter(|_| entry.managed) else {
            return Err(binding_error(
                "INSTANCE_NOT_RUNNING",
                "No managed generation is available to replace",
            ));
        };
        let mut owners = data.activations.values().filter(|activation| {
            activation.lab_id == key.lab_id()
                && activation.owns()
                && activation.acquired_generations.get(key.command_id()) == Some(generation)
        });
        let owner = owners.next().ok_or_else(|| {
            binding_error(
                "INSTANCE_NOT_OWNED",
                "No current activation owns this generation",
            )
        })?;
        if owners.next().is_some() {
            return Err(binding_error(
                "INSTANCE_SHARED",
                "Release competing activations before replacing this instance",
            ));
        }
        Ok((owner.id.clone(), entry))
    }

    fn worktree_inputs(
        data: &Data,
        service_id: &str,
        binding_id: &str,
    ) -> Result<(WorktreeBinding, ProcessExecution, String), AppError> {
        let service = data
            .definitions
            .definitions
            .services
            .get(service_id)
            .ok_or_else(|| binding_error("TARGET_NOT_FOUND", "Unknown service definition"))?;
        let binding = data
            .definitions
            .local
            .bindings
            .worktrees
            .get(binding_id)
            .filter(|binding| binding.slot == service.root_slot)
            .ok_or_else(|| {
                binding_error(
                    "BINDING_NOT_FOUND",
                    "The selected worktree does not match this service's root slot",
                )
            })?;
        let record = &data.definitions.local.execution[service_id];
        if !record.approved() {
            return Err(binding_error(
                "EXECUTION_UNAPPROVED",
                "Review the service execution settings before selecting a worktree",
            ));
        }
        let LocalExecution::Process(execution) = &record.execution else {
            return Err(binding_error(
                "BINDING_INVALID",
                "Worktree selection requires a structured process definition",
            ));
        };
        Ok((binding.clone(), execution.clone(), service.cwd.clone()))
    }

    pub async fn preview_binding_switch(
        &self,
        instance_id: &str,
        binding_id: Option<&str>,
    ) -> Result<BindingSwitchPreview, AppError> {
        let key = parse_instance_id(instance_id)?;
        let (activation, entry, revision, current, desired) = {
            let data = self.data.lock().unwrap();
            let (activation, entry) = self.sole_binding_owner(&data, &key)?;
            let current = entry
                .worktree
                .as_ref()
                .and_then(|evidence| {
                    data.definitions
                        .local
                        .bindings
                        .worktrees
                        .get(&evidence.binding_id)
                })
                .map(|binding| binding.view(false));
            let desired = binding_id
                .map(|id| {
                    let resolved = Self::worktree_inputs(&data, key.command_id(), id)?;
                    self.ensure_replacement_worktree_root(&data, &key, &resolved.0)?;
                    Ok::<_, AppError>(resolved)
                })
                .transpose()?;
            (activation, entry, data.config_revision, current, desired)
        };
        let generation = entry.generation_id.unwrap();
        let (replacement, evidence) = if let Some((binding, process, cwd)) = desired {
            let (_, evidence, _) = binding
                .prepare(
                    &process,
                    &cwd,
                    revision,
                    &generation,
                    &self.runtime.environment,
                    None,
                )
                .await?;
            (Some(binding.view(false)), Some(evidence))
        } else {
            (current.clone(), entry.worktree)
        };
        let id = Uuid::new_v4().to_string();
        let mut data = self.data.lock().unwrap();
        let (owner, latest) = self.sole_binding_owner(&data, &key)?;
        if data.config_revision != revision
            || latest.generation_id.as_deref() != Some(&generation)
            || owner != activation
        {
            return Err(binding_error(
                "BINDING_CHANGED",
                "The instance or definitions changed during preview",
            ));
        }
        let now = Instant::now();
        data.binding_previews
            .retain(|_, preview| preview.deadline > now);
        if data.binding_previews.len() >= 64 {
            return Err(binding_error(
                "PREVIEW_CAPACITY",
                "Too many worktree previews are open",
            ));
        }
        data.binding_previews.insert(
            id.clone(),
            PendingBinding {
                key,
                binding_id: binding_id.map(str::to_owned),
                revision,
                generation: generation.clone(),
                activation,
                evidence,
                deadline: now + std::time::Duration::from_secs(600),
            },
        );
        Ok(BindingSwitchPreview {
            preview_id: id,
            session_id: self.changes.session_id.clone(),
            instance_id: instance_id.into(),
            generation_id: generation,
            config_revision: revision,
            current,
            replacement,
            blockers: Vec::new(),
        })
    }

    pub async fn submit_binding_operation(
        self: &Arc<Self>,
        request: BindingOperationRequest,
        actor: Actor,
    ) -> Result<Operation, AppError> {
        self.admit_binding_operation(request, actor)
    }

    pub fn admit_binding_operation(
        self: &Arc<Self>,
        mut request: BindingOperationRequest,
        actor: Actor,
    ) -> Result<Operation, AppError> {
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
        let key = parse_instance_id(&request.instance_id)?;
        let mut data = self.data.lock().unwrap();
        if let Some(existing) = data.operation_by_request(&request.request_id)? {
            if existing
                .original_intent
                .as_ref()
                .and_then(|intent| intent.binding.as_ref())
                == Some(&request)
            {
                return Ok(existing);
            }
            return Err(binding_error(
                "IDEMPOTENCY_CONFLICT",
                "This request key already identifies a different operation",
            ));
        }
        self.reconcile_definition_commit(&mut data)?;
        data.flush_receipts()
            .map_err(|message| AppError::new("RECEIPT_WRITE_FAILED", message))?;
        if data.closing {
            return Err(binding_error("SHUTTING_DOWN", "Handy is shutting down"));
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(binding_error(
                "SESSION_CHANGED",
                "Read a fresh runtime snapshot",
            ));
        }
        let (activation, entry) = self.sole_binding_owner(&data, &key)?;
        let generation = entry.generation_id.unwrap();
        let action = if request.binding_id.is_some() {
            Action::Switch
        } else {
            Action::Restart
        };
        let plan = if let Some(id) = &request.preview_id {
            data.binding_previews
                .get(id)
                .filter(|preview| {
                    preview.key == key
                        && preview.binding_id == request.binding_id
                        && preview.deadline > Instant::now()
                        && preview.revision == data.config_revision
                        && preview.generation == generation
                        && preview.activation == activation
                })
                .cloned()
                .ok_or_else(|| {
                    binding_error(
                        "BINDING_CHANGED",
                        "Preview this selection again before replacing the instance",
                    )
                })?
        } else if action == Action::Restart {
            PendingBinding {
                key: key.clone(),
                binding_id: None,
                revision: data.config_revision,
                generation,
                activation: activation.clone(),
                evidence: entry.worktree,
                deadline: Instant::now(),
            }
        } else {
            return Err(binding_error(
                "PREVIEW_REQUIRED",
                "Preview this selection before switching the instance",
            ));
        };
        let target = Some(TargetRef {
            kind: TargetKind::Command,
            id: key.command_id().into(),
        });
        let operation = Operation {
            id: Uuid::new_v4().to_string(),
            request_id: request.request_id.clone(),
            runtime_session_id: self.changes.session_id.clone(),
            lab_id: key.lab_id().into(),
            action,
            target: target.clone(),
            activation_id: Some(activation.clone()),
            actor,
            state: "queued".into(),
            created_at: timestamp_millis(),
            service_ids: vec![key.command_id().into()],
            results: Vec::new(),
            readiness: Vec::new(),
            error: None,
            durable_state: None,
            durable_result_count: None,
            build_artifact: None,
            original_intent: Some(OriginalIntent {
                external_revision: None,
                version: 1,
                action,
                target,
                activation_id: Some(activation),
                expected_session_id: request.expected_session_id.clone(),
                lab_id: key.lab_id().into(),
                binding: Some(request.clone()),
                image: None,
                build: None,
            }),
        };
        let receipt = self.admit_operation(&mut data, operation, None)?;
        data.binding_operations
            .insert(receipt.request_id.clone(), plan);
        Ok(receipt)
    }

    async fn prepare_binding(
        &self,
        service_id: &str,
        binding_id: &str,
        revision: u64,
        generation: &str,
        evidence: Option<&WorktreeEvidence>,
    ) -> Result<LaunchSettings, AppError> {
        let (binding, process, cwd) = {
            let data = self.data.lock().unwrap();
            if data.config_revision != revision {
                return Err(binding_error(
                    "BINDING_CHANGED",
                    "Definitions changed before worktree preflight",
                ));
            }
            Self::worktree_inputs(&data, service_id, binding_id)?
        };
        let (frozen, evidence, environment) = binding
            .prepare(
                &process,
                &cwd,
                revision,
                generation,
                &self.runtime.environment,
                evidence,
            )
            .await?;
        Ok(LaunchSettings::for_worktree(
            frozen,
            evidence,
            binding.root.clone(),
            environment,
        ))
    }

    async fn revalidate_worktree_launch(
        &self,
        key: &InstanceKey,
        settings: &LaunchSettings,
        revision: u64,
        generation: &str,
    ) -> Result<(), AppError> {
        let changed = || binding_error("BINDING_CHANGED", "The worktree changed after preflight");
        let evidence = settings.worktree_evidence().ok_or_else(changed)?;
        {
            let data = self.data.lock().unwrap();
            let (binding, _, _) =
                Self::worktree_inputs(&data, key.command_id(), &evidence.binding_id)?;
            self.ensure_replacement_worktree_root(&data, key, &binding)?;
        }
        let current = self
            .prepare_binding(
                key.command_id(),
                &evidence.binding_id,
                revision,
                generation,
                Some(evidence),
            )
            .await?;
        if !settings.matches(&current.with_one_shot(settings.one_shot())) {
            return Err(changed());
        }
        Ok(())
    }

    async fn execute_binding_operation(
        self: &Arc<Self>,
        operation: &mut Operation,
        plan: PendingBinding,
    ) {
        let lifecycle = self.instance_lifecycle_lock(&plan.key);
        let _lifecycle = lifecycle.lock().await;
        let id = plan.key.command_id().to_owned();
        let replacement = self.replace_binding_generation(&plan).await;
        let entry = self.runtime.entry_instance(&plan.key);
        if let Err(error) = &replacement {
            operation.error = Some(error.clone());
        }
        operation.results.push(ServiceResult {
            command_id: id.clone(),
            instance_id: Some(entry.instance_id),
            generation_id: entry.generation_id.clone(),
            lab_id: Some(entry.lab_id),
            network_alias: None,
            status: entry.status,
            outcome: if replacement.is_ok() {
                "replaced"
            } else if operation
                .error
                .as_ref()
                .is_some_and(|error| error.code == "REPLACEMENT_RESTORED")
            {
                "restored"
            } else {
                "failed"
            }
            .into(),
            message: operation.error.as_ref().map(|error| error.message.clone()),
        });
        operation.state = if replacement.is_ok() {
            "succeeded"
        } else {
            "failed"
        }
        .into();
        let mut data = self.data.lock().unwrap();
        data.transfer_isolated_allocation(
            &plan.key,
            entry.generation_id.as_deref().filter(|_| entry.managed),
        );
        if let Some(activation) = data.activations.get_mut(&plan.activation) {
            if let Some(generation) = entry.generation_id.filter(|_| entry.managed) {
                activation.acquired_generations.insert(id, generation);
                activation.retry_cleanup = replacement.is_err() && entry.cleanup_pending;
            } else {
                activation.service_ids.retain(|held| held != &id);
                activation
                    .instance_ids
                    .retain(|held| held != &plan.key.encoded());
                activation.acquired_generations.remove(&id);
                activation.state = if activation.service_ids.is_empty() {
                    "stopped"
                } else {
                    "partial"
                }
                .into();
            }
        }
        if replacement.is_ok() {
            if let Some(id) = plan.binding_id {
                data.binding_overrides.insert(plan.key.clone(), id);
            }
        }
        self.checkpoint(&mut data, operation);
        drop(data);
        self.monitor_replacement(&plan.key);
    }

    async fn replace_binding_generation(
        self: &Arc<Self>,
        plan: &PendingBinding,
    ) -> Result<(), AppError> {
        let previous = self.runtime.frozen_settings(&plan.key).ok_or_else(|| {
            binding_error(
                "INSTANCE_NOT_RUNNING",
                "The previous launch is no longer available",
            )
        })?;
        let old_entry = self.runtime.entry_instance(&plan.key);
        let effective = plan.binding_id.as_deref().or_else(|| {
            old_entry
                .worktree
                .as_ref()
                .map(|evidence| evidence.binding_id.as_str())
        });
        let next = match effective {
            Some(binding_id) => {
                {
                    let data = self.data.lock().unwrap();
                    let (binding, _, _) =
                        Self::worktree_inputs(&data, plan.key.command_id(), binding_id)?;
                    self.ensure_replacement_worktree_root(&data, &plan.key, &binding)?;
                }
                let prepared = self
                    .prepare_binding(
                        plan.key.command_id(),
                        binding_id,
                        plan.revision,
                        &plan.generation,
                        plan.evidence.as_ref(),
                    )
                    .await?;
                self.data.lock().unwrap().isolated_replacement_settings(
                    &plan.key,
                    &plan.generation,
                    prepared,
                )?
            }
            None => previous.clone(),
        }
        .with_one_shot(previous.one_shot());
        next.preflight_existing()
            .map_err(|error| AppError::new("BINDING_INVALID", error))?;
        {
            let data = self.data.lock().unwrap();
            let (owner, entry) = self.sole_binding_owner(&data, &plan.key)?;
            if data.closing
                || data.config_revision != plan.revision
                || owner != plan.activation
                || entry.generation_id.as_deref() != Some(&plan.generation)
            {
                return Err(binding_error(
                    "BINDING_CHANGED",
                    "The instance or ownership changed before replacement",
                ));
            }
        }
        let _root_claim = self
            .runtime
            .pin_worktree_replacement(&plan.key, &previous, &next)
            .map_err(|message| AppError::new("LAB_RESOURCE_CONFLICT", message))?;
        if !self
            .runtime
            .release_managed_instance(&plan.key)
            .await
            .map_err(|error| {
                AppError::new("STOP_FAILED", self.runtime.environment.redact(&error))
            })?
        {
            return Err(binding_error(
                "INSTANCE_NOT_RUNNING",
                "The selected generation already exited",
            ));
        }
        if self
            .start_binding_launch(&plan.key, next, plan.revision)
            .await
            .is_ok()
        {
            return Ok(());
        }
        if self.runtime.entry_instance(&plan.key).managed {
            return Err(binding_error(
                "REPLACEMENT_CLEANUP_PENDING",
                "Replacement failed and retains its cleanup obligation",
            ));
        }
        let rollback = if let Some(old) = &old_entry.worktree {
            self.prepare_binding(
                plan.key.command_id(),
                &old.binding_id,
                plan.revision,
                &plan.generation,
                Some(old),
            )
            .await
            .ok()
            .and_then(|candidate| {
                self.data
                    .lock()
                    .unwrap()
                    .isolated_replacement_settings(&plan.key, &plan.generation, candidate)
                    .ok()
            })
            .filter(|candidate| candidate.same_environment(&previous))
            .map(|candidate| candidate.with_one_shot(previous.one_shot()))
        } else {
            previous.preflight_existing().ok().map(|()| previous)
        };
        if let Some(previous) = rollback {
            if self
                .start_binding_launch(&plan.key, previous, plan.revision)
                .await
                .is_ok()
            {
                return Err(binding_error(
                    "REPLACEMENT_RESTORED",
                    "Replacement failed; the previous launch was restored",
                ));
            }
        }
        Err(binding_error(
            "REPLACEMENT_FAILED",
            "The replacement failed and the previous launch could not be restored",
        ))
    }

    async fn start_binding_launch(
        self: &Arc<Self>,
        key: &InstanceKey,
        settings: LaunchSettings,
        revision: u64,
    ) -> Result<StartDisposition, String> {
        let disposition = self
            .runtime
            .start_with_settings(key, settings, revision, false)
            .await?;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if self.runtime.entry_instance(key).status == ProcessStatus::Failed {
            return Err("Process exited during launch".into());
        }
        Ok(disposition)
    }

    pub(crate) fn project_control_view(
        &self,
        id: &str,
    ) -> Result<(Project, Vec<(HandyCommand, DefinitionTrustReview)>, u64), AppError> {
        let data = self.data.lock().unwrap();
        let project = data
            .config
            .projects
            .get(id)
            .cloned()
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Unknown project definition"))?;
        let services = project
            .command_ids
            .iter()
            .map(|service_id| {
                Ok((
                    data.config.commands[service_id].clone(),
                    self.definition_trust_review(&data, service_id)?,
                ))
            })
            .collect::<Result<_, AppError>>()?;
        Ok((project, services, data.config_revision))
    }

    pub(crate) fn project_edit_baseline(
        &self,
        project_id: &str,
        expected_revision: u64,
    ) -> Result<Vec<HandyCommand>, AppError> {
        let data = self.data.lock().unwrap();
        self.check_definition_revision(&data, expected_revision)?;
        let Some(project) = data.config.projects.get(project_id) else {
            return Ok(Vec::new());
        };
        Ok(project
            .command_ids
            .iter()
            .map(|id| data.config.commands[id].clone())
            .collect())
    }

    pub fn preview_desktop_project(
        &self,
        project: Project,
        commands: Vec<DesktopServiceChange>,
        expected_config_revision: u64,
    ) -> Result<DefinitionPreview, AppError> {
        self.preview_project_as(
            project,
            commands,
            expected_config_revision,
            &Actor::desktop(),
        )
    }

    pub(crate) fn preview_project_as(
        &self,
        mut project: Project,
        commands: Vec<DesktopServiceChange>,
        expected_config_revision: u64,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        let project_id = project.id.clone();
        let old_project = data.config.projects.get(&project_id).cloned();
        let mut config = data.config.clone();
        if !std::path::Path::new(&project.base_dir).is_dir() {
            return Err(AppError::new(
                "VALIDATION_ERROR",
                "Choose an existing project folder",
            ));
        }
        let mut ids = HashSet::new();
        if commands
            .iter()
            .any(|entry| entry.command.project_id != project.id || !ids.insert(&entry.command.id))
        {
            return Err(AppError::new(
                "VALIDATION_ERROR",
                "Each project command requires a distinct ID and its own project",
            ));
        }
        if commands.iter().any(|entry| {
            config
                .commands
                .get(&entry.command.id)
                .is_some_and(|existing| existing.project_id != project.id)
        }) {
            return Err(AppError::new(
                "VALIDATION_ERROR",
                "A service belongs to another project",
            ));
        }
        if actor.kind != "ui"
            && !project
                .command_ids
                .iter()
                .map(String::as_str)
                .eq(commands.iter().map(|entry| entry.command.id.as_str()))
        {
            return Err(AppError::new(
                "VALIDATION_ERROR",
                "Project commandIds must match the ordered command inputs",
            ));
        }
        if let Some(existing) = config.projects.get(&project.id) {
            for id in &existing.command_ids {
                config.commands.remove(id);
            }
        }
        project.command_ids = commands
            .iter()
            .map(|entry| entry.command.id.clone())
            .collect();
        config.projects.insert(project.id.clone(), project);
        for entry in &commands {
            let mut command = entry.command.clone();
            if entry.execution.is_some() {
                command.command = "[structured process]".into();
                command.stop_command = None;
                command.status_command = None;
            }
            config.commands.insert(command.id.clone(), command);
        }
        data.definitions.validate_compatibility(&config)?;
        let revision = data.config_revision + 1;
        let mut next = data.definitions.clone();
        next.sync_actor_config(config, revision, actor);
        for entry in &commands {
            if let Some(execution) = &entry.execution {
                next.set_actor_process(&entry.command.id, execution.clone(), revision, actor)?;
            }
        }
        next.validate()?;
        let targets = commands
            .into_iter()
            .map(|entry| DefinitionRef {
                kind: DefinitionKind::Service,
                id: entry.command.id,
            })
            .collect();
        let next_project = &next.definitions.projects[&project_id];
        let old_root = data.definitions.local.roots.get(&project_id);
        let new_root = next.local.roots.get(&project_id);
        let mut extra = Vec::new();
        let mut before = old_project.as_ref().map(|project| json!({
            "name": project.name, "serviceIds": project.command_ids, "folder": "[local folder]",
        })).unwrap_or(Value::Null);
        let mut after = json!({
            "name": next_project.name, "serviceIds": next_project.service_ids,
            "folder": if old_root != new_root { "[local folder changed]" } else { "[local folder]" },
        });
        self.runtime.environment.project_agent(&mut before);
        self.runtime.environment.project_agent(&mut after);
        if before != after {
            extra.push(DefinitionDiff {
                field: project_id.clone(),
                before,
                after,
            });
        }
        if let Some(old_project) = old_project {
            for id in old_project
                .command_ids
                .iter()
                .filter(|id| !next_project.service_ids.contains(id))
            {
                let mut before = data.definitions.inspect(&DefinitionRef {
                    kind: DefinitionKind::Service,
                    id: id.clone(),
                })?;
                self.runtime.environment.project_agent(&mut before);
                extra.push(DefinitionDiff {
                    field: id.clone(),
                    before,
                    after: Value::Null,
                });
            }
        }
        let mut preview = self.create_definition_preview(&mut data, next, targets, actor)?;
        preview.validation.diff.extend(extra);
        data.previews.get_mut(&preview.preview_id).unwrap().response = preview.clone();
        Ok(preview)
    }

    pub fn preview_desktop_recipe(
        &self,
        recipe: Group,
        expected_config_revision: u64,
    ) -> Result<DefinitionPreview, AppError> {
        self.preview_recipe_as(recipe, expected_config_revision, &Actor::desktop())
    }

    pub(crate) fn preview_recipe_as(
        &self,
        recipe: Group,
        expected_config_revision: u64,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        let (next, target) = data.definitions.edit_explicit_recipe(recipe, actor)?;
        self.create_definition_preview(&mut data, next, vec![target], actor)
    }

    pub fn review_definition_trust(&self, id: &str) -> Result<DefinitionTrustReview, AppError> {
        self.definition_trust_review(&self.data.lock().unwrap(), id)
    }

    pub fn approve_definition_trust(
        &self,
        id: &str,
        expected_config_revision: u64,
        execution_revision: u64,
    ) -> Result<DefinitionTrustReview, AppError> {
        self.approve_definition_trust_inner(id, expected_config_revision, execution_revision, None)
    }

    pub(crate) fn approve_known_definition_trust(
        &self,
        id: &str,
        expected_config_revision: u64,
        execution_revision: u64,
        expected_execution: &ProcessExecution,
    ) -> Result<DefinitionTrustReview, AppError> {
        self.approve_definition_trust_inner(
            id,
            expected_config_revision,
            execution_revision,
            Some(expected_execution),
        )
    }

    fn approve_definition_trust_inner(
        &self,
        id: &str,
        expected_config_revision: u64,
        execution_revision: u64,
        expected_execution: Option<&ProcessExecution>,
    ) -> Result<DefinitionTrustReview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, expected_config_revision)?;
        let mut next = data.definitions.clone();
        let record = next
            .local
            .execution
            .get_mut(id)
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Unknown service definition"))?;
        if record.execution_revision != execution_revision {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Execution settings changed; review the new revision",
            ));
        }
        if matches!(record.execution, LocalExecution::Unresolved) {
            return Err(AppError::new(
                "BINDING_UNRESOLVED",
                "Provide local launch settings before approving execution",
            ));
        }
        if let Some(expected) = expected_execution {
            match &record.execution {
                LocalExecution::Process(saved) if saved == expected => {}
                LocalExecution::Process(_) => {
                    return Err(AppError::new(
                        "EXECUTION_REVIEW_MISMATCH",
                        "The supplied execution does not match the saved executable, arguments, status and cleanup",
                    ));
                }
                LocalExecution::Legacy { .. } => {
                    return Err(AppError::new(
                        "DESKTOP_EXECUTION_REVIEW_REQUIRED",
                        "Review and approve legacy shell execution in the Handy desktop",
                    ));
                }
                LocalExecution::Unresolved => {
                    unreachable!("unresolved execution was rejected above")
                }
            }
        }
        if !record.approved() {
            record.approved_revision = Some(execution_revision);
            next.revision = data.config_revision + 1;
            next.validate_service_paths(id)?;
            self.require_edit_safe(&data, &next)?;
            self.commit_definitions(&mut data, next, None)?;
        }
        self.definition_trust_review(&data, id)
    }

    fn definition_trust_review(
        &self,
        data: &Data,
        id: &str,
    ) -> Result<DefinitionTrustReview, AppError> {
        let record = data
            .definitions
            .local
            .execution
            .get(id)
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Unknown service definition"))?;
        let service = &data.definitions.definitions.services[id];
        let configured_directory = data
            .definitions
            .local
            .roots
            .get(&service.root_slot)
            .map(|root| {
                PathBuf::from(root)
                    .join(&service.cwd)
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|| service.cwd.clone());
        let working_directory = data
            .definitions
            .validate_service_paths(id)
            .ok()
            .flatten()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or(configured_directory);
        Ok(DefinitionTrustReview {
            service_id: id.into(),
            session_id: self.changes.session_id.clone(),
            config_revision: data.config_revision,
            execution_revision: record.execution_revision,
            approved: record.approved(),
            execution: record.execution.clone(),
            working_directory,
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_definition_directory_sync(&self, enabled: bool) {
        self.store.fail_directory_sync(enabled);
    }

    pub fn inspect_definition(&self, kind: DefinitionKind, id: &str) -> Result<Value, AppError> {
        let mut value = self
            .data
            .lock()
            .unwrap()
            .definitions
            .inspect(&DefinitionRef {
                kind,
                id: id.into(),
            })?;
        self.runtime.environment.project_agent(&mut value);
        Ok(value)
    }

    pub fn validate_definition(
        &self,
        change: DefinitionChange,
        actor: Actor,
    ) -> Result<DefinitionValidation, AppError> {
        let data = self.data.lock().unwrap();
        let (next, target) = data.definitions.edit(change, &actor)?;
        self.definition_validation(&data, &next, vec![target])
    }

    pub fn preview_definition(
        &self,
        change: DefinitionChange,
        actor: Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        let (next, target) = data.definitions.edit(change, &actor)?;
        self.create_definition_preview(&mut data, next, vec![target], &actor)
    }

    fn create_definition_preview(
        &self,
        data: &mut Data,
        mut next: DefinitionDocument,
        targets: Vec<DefinitionRef>,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let now = Instant::now();
        data.previews.retain(|_, preview| preview.deadline > now);
        if data.previews.len() >= 64 {
            return Err(AppError::new(
                "PREVIEW_CAPACITY",
                "Too many definition previews are open",
            ));
        }
        let preview = DefinitionPreview {
            preview_id: Uuid::new_v4().to_string(),
            expires_at: timestamp_millis().saturating_add(600_000),
            validation: self.definition_validation(data, &next, targets)?,
        };
        next.applied_requests.clear();
        data.previews.insert(
            preview.preview_id.clone(),
            PendingDefinitionPreview {
                deadline: now + std::time::Duration::from_secs(600),
                scope: actor.kind.clone(),
                full_control: actor.full_definition_control,
                response: preview.clone(),
                document: next,
            },
        );
        Ok(preview)
    }

    pub fn apply_definition(
        &self,
        mut request: DefinitionApplyRequest,
        actor: Actor,
    ) -> Result<DefinitionApplied, AppError> {
        // IPC holds its separate edit authorization through this transaction.
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        request.request_id = normalize_uuid(
            &request.request_id,
            "INVALID_REQUEST_ID",
            "requestId must be a UUID",
        )?;
        request.preview_id = normalize_uuid(
            &request.preview_id,
            "INVALID_PREVIEW_ID",
            "previewId must be a UUID",
        )?;
        request.expected_session_id = normalize_uuid(
            &request.expected_session_id,
            "INVALID_SESSION_ID",
            "expectedSessionId must be a UUID",
        )?;
        if data
            .definitions
            .portable_import_requests
            .contains_key(&request.request_id)
        {
            return Err(portable_application_import::portable_request_conflict());
        }
        if let Some(record) = data.definitions.applied_requests.get(&request.request_id) {
            return if record.intent == request {
                Ok(record.result.clone())
            } else {
                Err(AppError::new(
                    "IDEMPOTENCY_CONFLICT",
                    "This request key already identifies a different definition apply",
                ))
            };
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Read a fresh definition snapshot before applying changes",
            ));
        }
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let preview = data
            .previews
            .get(&request.preview_id)
            .filter(|preview| {
                preview.deadline > Instant::now()
                    && preview.scope == actor.kind
                    && preview.full_control == actor.full_definition_control
            })
            .ok_or_else(|| {
                AppError::new(
                    "PREVIEW_EXPIRED",
                    "Create a new preview from the current definitions",
                )
            })?;
        if preview.response.validation.config_revision != data.config_revision {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Configuration changed; preview the change again",
            ));
        }
        let mut next = preview.document.clone();
        next.applied_requests = data.definitions.applied_requests.clone();
        for target in &preview.response.validation.targets {
            if target.kind == DefinitionKind::Service
                && next.local.execution[&target.id].execution_revision == next.revision
            {
                next.validate_service_paths(&target.id)?;
            }
        }
        self.require_edit_safe(&data, &next)?;
        self.check_container_settings_changes(&data, &next)?;
        self.ensure_lab_worktree_retargets(&data, &next)?;
        let result = DefinitionApplied {
            request_id: request.request_id.clone(),
            preview_id: request.preview_id.clone(),
            session_id: self.changes.session_id.clone(),
            config_revision: next.revision,
            targets: preview.response.validation.targets.clone(),
            diff: preview.response.validation.diff.clone(),
        };
        next.applied_requests.insert(
            request.request_id.clone(),
            AppliedDefinitionRequest {
                intent: request.clone(),
                result: result.clone(),
            },
        );
        self.commit_definitions(&mut data, next, Some(&request.request_id))?;
        Ok(result)
    }

    fn check_definition_revision(&self, data: &Data, expected: u64) -> Result<(), AppError> {
        if data.config_revision != expected {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Configuration changed; refresh before editing definitions",
            ));
        }
        Ok(())
    }

    fn definition_validation(
        &self,
        data: &Data,
        next: &DefinitionDocument,
        targets: Vec<DefinitionRef>,
    ) -> Result<DefinitionValidation, AppError> {
        let mut diff = Vec::new();
        let mut missing_bindings = BTreeSet::new();
        let mut trust_changes = BTreeMap::new();
        for target in &targets {
            let mut before = data.definitions.inspect(target).unwrap_or(Value::Null);
            let mut after = next.inspect(target)?;
            self.runtime.environment.project_agent(&mut before);
            self.runtime.environment.project_agent(&mut after);
            if before != after {
                diff.push(DefinitionDiff {
                    field: target.id.clone(),
                    before,
                    after,
                });
            }
            for id in next.definition_targets(target)? {
                missing_bindings.extend(next.missing_bindings(&next.definitions.services[&id]));
                let record = &next.local.execution[&id];
                if data.definitions.local.execution.get(&id) != Some(record) {
                    trust_changes.insert(
                        id.clone(),
                        TrustChange {
                            service_id: id,
                            execution_revision: record.execution_revision,
                            approved: record.approved(),
                        },
                    );
                }
            }
        }
        Ok(DefinitionValidation {
            session_id: self.changes.session_id.clone(),
            config_revision: data.config_revision,
            targets,
            diff,
            missing_bindings: missing_bindings.into_iter().collect(),
            affected_active_instances: self.affected_active_instances(data, next),
            trust_changes: trust_changes.into_values().collect(),
        })
    }

    fn affected_active_instances(&self, data: &Data, next: &DefinitionDocument) -> Vec<String> {
        let next_config = next.compatibility_view();
        let mut affected = BTreeSet::new();
        for activation in data
            .activations
            .values()
            .filter(|activation| activation.owns())
        {
            let membership_changed = data.config.resolve(&activation.target).ok()
                != next_config.resolve(&activation.target).ok();
            for id in &activation.service_ids {
                let entry = self
                    .runtime
                    .entry_instance(&InstanceKey::new(&activation.lab_id, id));
                let live_binding_changed = entry.worktree.as_ref().is_some_and(|evidence| {
                    data.definitions
                        .local
                        .bindings
                        .worktrees
                        .get(&evidence.binding_id)
                        != next.local.bindings.worktrees.get(&evidence.binding_id)
                });
                if membership_changed
                    || live_binding_changed
                    || execution_changed(&data.definitions, next, id)
                {
                    affected.insert(InstanceKey::new(&activation.lab_id, id).encoded());
                }
            }
        }
        for id in data.config.commands.keys() {
            if self.runtime.is_active(id) && execution_changed(&data.definitions, next, id) {
                affected.insert(InstanceKey::default_for(id).encoded());
            }
        }
        affected.into_iter().collect()
    }

    fn require_edit_safe(&self, data: &Data, next: &DefinitionDocument) -> Result<(), AppError> {
        if data.closing || data.operations.values().any(Data::active_operation) {
            return Err(AppError::new(
                "OPERATION_IN_PROGRESS",
                "Wait for pending runtime operations before changing definitions",
            ));
        }
        if !self.affected_active_instances(data, next).is_empty() {
            return Err(AppError::new("SERVICE_IN_USE", "Release affected instances before changing execution settings or recipe membership"));
        }
        Ok(())
    }

    fn commit_definitions(
        &self,
        data: &mut Data,
        next: DefinitionDocument,
        key: Option<&str>,
    ) -> Result<(), AppError> {
        if next.local.containers != data.definitions.local.containers {
            network_application::validate_members(&next.local.containers)?;
            container_settings_application::validate_container_settings_document(&next)?;
        }
        match self.store.save(&next) {
            Ok(()) => self.publish_definitions(data, next),
            Err(error) if error.replaced => {
                data.unconfirmed_definitions = Some((next, key.map(str::to_owned)));
                self.reconcile_definition_commit(data)?;
            }
            Err(_) => {
                return Err(AppError::new(
                    "CONFIG_WRITE_FAILED",
                    "No definition changes were applied because they could not be saved",
                ))
            }
        }
        Ok(())
    }

    fn reconcile_definition_commit(&self, data: &mut Data) -> Result<(), AppError> {
        if let Some((next, key)) = &data.unconfirmed_definitions {
            if self.store.confirm(next).is_err() {
                let suffix = key
                    .as_ref()
                    .map(|key| format!(" Look up apply request {key} before retrying."))
                    .unwrap_or_default();
                return Err(AppError::new(
                    "CONFIG_DURABILITY_UNCERTAIN",
                    format!("Could not confirm the definition commit on disk.{suffix}"),
                ));
            }
            let (confirmed, _) = data.unconfirmed_definitions.take().unwrap();
            self.publish_definitions(data, confirmed);
        }
        Ok(())
    }

    fn publish_definitions(&self, data: &mut Data, next: DefinitionDocument) {
        let invalidated: Vec<_> = data
            .config
            .commands
            .keys()
            .filter(|id| execution_changed(&data.definitions, &next, id))
            .cloned()
            .collect();
        data.config = next.compatibility_view();
        data.config_revision = next.revision;
        data.definitions = next;
        data.previews.clear();
        self.runtime.configuration_with_definitions(
            data.config_revision,
            &invalidated,
            data.definitions.runtime_definitions(),
        );
    }

    pub fn detect(
        &self,
        base_dir: &str,
    ) -> Result<Vec<crate::detector::CommandSuggestion>, String> {
        crate::detector::detect(base_dir)
    }

    pub fn save_project(
        &self,
        project: Project,
        commands: Vec<HandyCommand>,
        revision: u64,
    ) -> Result<Config, AppError> {
        self.save_project_as(project, commands, revision, &Actor::desktop())
    }

    pub(crate) fn save_project_as(
        &self,
        mut project: Project,
        commands: Vec<HandyCommand>,
        revision: u64,
        actor: &Actor,
    ) -> Result<Config, AppError> {
        self.edit_as(revision, actor, |config| {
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
            if commands.iter().any(|command| {
                config
                    .commands
                    .get(&command.id)
                    .is_some_and(|existing| existing.project_id != project.id)
            }) {
                return Err("A service belongs to another project".into());
            }
            if let Some(existing) = config.projects.get(&project.id) {
                if actor.kind != "ui" && existing.command_ids.iter().any(|id| !unique.contains(id))
                {
                    return Err(
                        "Use a project preview to explicitly remove existing services".into(),
                    );
                }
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
        self.delete_project_inner(id, revision, false)
    }

    pub(crate) fn delete_exact_project(&self, id: &str, revision: u64) -> Result<Config, AppError> {
        self.delete_project_inner(id, revision, true)
    }

    fn delete_project_inner(
        &self,
        id: &str,
        revision: u64,
        require_exact: bool,
    ) -> Result<Config, AppError> {
        if id.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "An exact project ID is required",
            ));
        }
        if require_exact && !self.data.lock().unwrap().config.projects.contains_key(id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "Unknown project definition",
            ));
        }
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
        self.delete_group_inner(id, revision, false)
    }

    pub(crate) fn delete_exact_group(&self, id: &str, revision: u64) -> Result<Config, AppError> {
        self.delete_group_inner(id, revision, true)
    }

    fn delete_group_inner(
        &self,
        id: &str,
        revision: u64,
        require_exact: bool,
    ) -> Result<Config, AppError> {
        if id.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "An exact group ID is required",
            ));
        }
        if require_exact && !self.data.lock().unwrap().config.groups.contains_key(id) {
            return Err(AppError::new(
                "TARGET_NOT_FOUND",
                "Unknown group definition",
            ));
        }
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

fn execution_changed(old: &DefinitionDocument, next: &DefinitionDocument, id: &str) -> bool {
    if old.local.containers.get(id) != next.local.containers.get(id) {
        return true;
    }
    let old_service = old.definitions.services.get(id);
    let next_service = next.definitions.services.get(id);
    old.portable_settings_changed(next, id)
        || old.definitions.readiness.get(id) != next.definitions.readiness.get(id)
        || old.local.execution.get(id) != next.local.execution.get(id)
        || old_service
            .zip(next_service)
            .is_some_and(|(old_service, next_service)| {
                old_service.cwd != next_service.cwd
                    || old_service.root_slot != next_service.root_slot
                    || old_service.required_bindings != next_service.required_bindings
                    || old.local.roots.get(&old_service.root_slot)
                        != next.local.roots.get(&next_service.root_slot)
            })
}

fn timestamp_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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

fn parse_instance_id(value: &str) -> Result<InstanceKey, AppError> {
    let invalid = || {
        binding_error(
            "INVALID_INSTANCE_ID",
            "Provide an instance ID from a runtime snapshot",
        )
    };
    let (prefix, remainder) = value.split_once(':').ok_or_else(invalid)?;
    let length: usize = prefix.parse().map_err(|_| invalid())?;
    let (lab, service) = remainder.split_at_checked(length).ok_or_else(invalid)?;
    validate_lab(lab)?;
    if service.is_empty() || !crate::security::safe_routing_id(service) {
        return Err(invalid());
    }
    let key = InstanceKey::new(lab, service);
    if key.encoded() != value {
        return Err(invalid());
    }
    Ok(key)
}
