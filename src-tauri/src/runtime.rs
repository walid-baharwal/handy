#[path = "managed_usage.rs"]
mod managed_usage;
pub use managed_usage::ManagedUsage;

#[path = "tcp_owner.rs"]
mod tcp_owner;
pub(crate) use tcp_owner::{LISTENER_PROOF_SUPPORTED, LISTENER_PROOF_UNSUPPORTED_MESSAGE};

#[path = "container_runtime.rs"]
mod container_runtime;
#[path = "gateway_relay.rs"]
mod gateway_relay;
use crate::bindings::WorktreeEvidence;
use crate::definitions::{Program, RuntimeDefinition};
use crate::events::Changes;
use crate::execution_bindings::worktree::FrozenLaunch;
use crate::instance::{InstanceKey, DEFAULT_LAB_ID};
use crate::model::{Config, HandyCommand, Project};
use crate::security::Environment;
pub(crate) use container_runtime::ContainerLaunchSettings;
use container_runtime::{ContainerEvidence, ContainerRuntime};
pub(crate) use gateway_relay::host_relay_supported;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{timeout, Duration};
use uuid::Uuid;

pub(crate) type ShutdownDependencies = HashMap<InstanceKey, HashSet<InstanceKey>>;

const LOG_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const LINE_LIMIT_BYTES: usize = 64 * 1024;
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEntry {
    pub command_id: String,
    pub lab_id: String,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_limits: Option<crate::execution_bindings::docker_lifecycle::DockerLimits>,
    pub status: ProcessStatus,
    pub status_unknown: bool,
    pub managed: bool,
    pub cleanup_pending: bool,
    pub health: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub sequence: u64,
    pub timestamp: u64,
    pub command_id: String,
    pub lab_id: String,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    pub stream: LogStream,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

struct LogBuffer {
    lab_floor: HashMap<String, u64>,
    entries: VecDeque<LogEntry>,
    bytes: usize,
    next_sequence: u64,
    evicted_through: u64,
}

pub(crate) struct LogHistorySnapshot {
    pub entries: Vec<LogEntry>,
    pub has_older: bool,
    pub epoch: u64,
    pub earliest_sequence: u64,
    pub watermark: u64,
}

#[derive(Clone)]
struct ProcessControl {
    stop: mpsc::Sender<()>,
    terminal: watch::Receiver<ChildExit>,
    identity: tcp_owner::ProcessIdentity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildExit {
    Waiting,
    WaitFailed,
    Confirmed,
}

struct LaunchRecord {
    generation: Uuid,
    isolated_root: bool,
    settings: Arc<LaunchSettings>,
}

#[derive(Clone, PartialEq, Eq)]
enum Invocation {
    Shell(String),
    Program(Program),
}

impl Invocation {
    fn compose_down(&self) -> bool {
        // Recognize direct Compose commands, including common global options.
        // Shell scripts and aliases still require review by the owner.
        fn subcommand<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<&'a str> {
            while let Some(word) = words.next() {
                match word {
                    "-f"
                    | "--file"
                    | "-p"
                    | "--project-name"
                    | "--project-directory"
                    | "--context"
                    | "-c"
                    | "-h"
                    | "--host"
                    | "--config"
                    | "--profile"
                    | "--env-file"
                    | "--ansi"
                    | "--progress"
                    | "--parallel" => {
                        words.next();
                    }
                    option if option.starts_with('-') => {}
                    command => return Some(command),
                }
            }
            None
        }
        let parts: Vec<_> = match self {
            Self::Shell(script) => script
                .split(|c: char| c.is_whitespace() || ";&|".contains(c))
                .filter(|part| !part.is_empty())
                .map(|part| part.trim_matches(['\'', '"']).to_ascii_lowercase())
                .collect(),
            Self::Program(program) => std::iter::once(&program.executable)
                .chain(&program.args)
                .map(|part| part.to_ascii_lowercase())
                .collect(),
        };
        parts.iter().enumerate().any(|(index, word)| {
            let mut args = parts[index + 1..].iter().map(String::as_str);
            let name = word
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .trim_end_matches(".exe");
            let compose = name == "docker-compose"
                || (name == "docker" && subcommand(&mut args) == Some("compose"));
            compose && subcommand(&mut args) == Some("down")
        })
    }
}

#[derive(Clone)]
pub(crate) struct LaunchSettings {
    cwd: PathBuf,
    workspace_root: PathBuf,
    command: Invocation,
    stop_script: Option<Invocation>,
    status_script: Option<Invocation>,
    environment: Arc<Environment>,
    worktree: Option<WorktreeEvidence>,
    one_shot: bool,
}

impl LaunchSettings {
    fn resolve(command: &HandyCommand, project: &Project, environment: &Arc<Environment>) -> Self {
        Self {
            cwd: command_directory(command, project),
            workspace_root: normalized_root(PathBuf::from(&project.base_dir)),
            command: Invocation::Shell(command.command.clone()),
            stop_script: configured(command.stop_command.as_deref())
                .map(|script| Invocation::Shell(script.into())),
            status_script: configured(command.status_command.as_deref())
                .map(|script| Invocation::Shell(script.into())),
            environment: Arc::clone(environment),
            worktree: None,
            one_shot: false,
        }
    }

    fn from_definition(
        command: &HandyCommand,
        project: &Project,
        environment: &Arc<Environment>,
        definition: Option<RuntimeDefinition>,
    ) -> Result<Self, String> {
        match definition {
            None | Some(RuntimeDefinition::Legacy) => {
                Ok(Self::resolve(command, project, environment))
            }
            Some(RuntimeDefinition::Blocked(code)) => Err(format!(
                "{code}: this service requires desktop review or local bindings"
            )),
            Some(RuntimeDefinition::ReviewedLegacy {
                root,
                approved_root,
                cwd,
            }) => {
                let mut legacy = Self::resolve(command, project, environment);
                legacy.cwd = RuntimeDefinition::working_directory(&root, &approved_root, &cwd)?;
                legacy.workspace_root = normalized_root(root);
                Ok(legacy)
            }
            Some(RuntimeDefinition::Process {
                root,
                approved_root,
                cwd,
                execution,
            }) => Ok(Self {
                cwd: RuntimeDefinition::working_directory(&root, &approved_root, &cwd)?,
                workspace_root: normalized_root(root),
                command: Invocation::Program(execution.start),
                stop_script: execution.cleanup.map(Invocation::Program),
                status_script: execution.status.map(Invocation::Program),
                environment: Arc::clone(environment),
                worktree: None,
                one_shot: false,
            }),
        }
    }

    pub(crate) fn with_lab_resources(
        mut self,
        values: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) -> Result<Self, String> {
        let mut environment = self.environment.values.clone();
        for (key, value) in values {
            if environment.insert(key.clone(), value.clone()).is_some() {
                return Err("LAB_RESOURCE_CONFLICT: a declared lab variable also appears in the service environment".into());
            }
        }
        self.environment = Arc::new(Environment::from_values(environment));
        Ok(self)
    }

    pub(crate) fn for_worktree(
        launch: FrozenLaunch,
        worktree: WorktreeEvidence,
        workspace_root: PathBuf,
        environment: Arc<Environment>,
    ) -> Self {
        let program = |program: crate::execution_bindings::worktree::Program| {
            Invocation::Program(Program {
                executable: program.executable.to_string_lossy().into_owned(),
                args: program
                    .args
                    .into_iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            })
        };
        Self {
            cwd: launch.cwd,
            workspace_root,
            command: program(launch.start),
            stop_script: launch.cleanup.map(program),
            status_script: launch.status.map(program),
            environment,
            worktree: Some(worktree),
            one_shot: false,
        }
    }

    pub(crate) fn preflight_existing(&self) -> Result<(), String> {
        if !self.cwd.is_dir() {
            return Err("The previous launch directory is unavailable".into());
        }
        if let Invocation::Program(program) = &self.command {
            let executable = std::path::Path::new(&program.executable);
            if executable.is_absolute() && !executable.is_file() {
                return Err("The selected executable is unavailable".into());
            }
        }
        Ok(())
    }

    pub(crate) fn same_environment(&self, other: &Self) -> bool {
        self.environment.values == other.environment.values
    }

    pub(crate) fn with_one_shot(mut self, one_shot: bool) -> Self {
        self.one_shot = one_shot;
        self
    }

    pub(crate) fn one_shot(&self) -> bool {
        self.one_shot
    }

    pub(crate) fn worktree_evidence(&self) -> Option<&WorktreeEvidence> {
        self.worktree.as_ref()
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.cwd == other.cwd
            && self.workspace_root == other.workspace_root
            && self.command == other.command
            && self.stop_script == other.stop_script
            && self.status_script == other.status_script
            && self.worktree == other.worktree
            && self.one_shot == other.one_shot
            && self.same_environment(other)
    }
}

#[derive(Clone)]
struct Cleanup {
    settings: Arc<LaunchSettings>,
    script_completed: bool,
    owned: bool,
    failed: bool,
}

struct RuntimeState {
    entries: HashMap<InstanceKey, RuntimeEntry>,
    controls: HashMap<InstanceKey, ProcessControl>,
    worktree_reservations: HashMap<Uuid, (InstanceKey, Vec<PathBuf>, bool)>,
    launches: HashMap<InstanceKey, Arc<LaunchRecord>>,
    containers: HashMap<InstanceKey, ContainerRuntime>,
    cleanup: HashMap<InstanceKey, Cleanup>,
    releasing: HashSet<InstanceKey>,
    status_warnings: HashSet<InstanceKey>,
    probes: HashMap<InstanceKey, u64>,
    next_probe: u64,
    config_revision: u64,
    definitions: BTreeMap<String, RuntimeDefinition>,
}

impl RuntimeState {
    fn invalidate_probes(&mut self, key: &InstanceKey) {
        self.probes.insert(key.clone(), self.next_probe);
    }

    fn is_generation(&self, key: &InstanceKey, generation: Uuid) -> bool {
        self.launches
            .get(key)
            .is_some_and(|launch| launch.generation == generation)
    }
}

struct ReleaseGuard<'a> {
    runtime: &'a RuntimeManager,
    key: &'a InstanceKey,
}

impl Drop for ReleaseGuard<'_> {
    fn drop(&mut self) {
        self.runtime
            .state
            .lock()
            .unwrap()
            .releasing
            .remove(self.key);
    }
}

#[derive(PartialEq, Eq)]
pub enum StartDisposition {
    Managed,
    Observed,
}

pub struct RuntimeManager {
    pub(crate) lab_records: std::sync::OnceLock<Arc<crate::lab_isolation::lab_records::LabRecords>>,
    pub changes: Arc<Changes>,
    pub environment: Arc<Environment>,
    state: Mutex<RuntimeState>,
    logs: Mutex<LogBuffer>,
    usage: tokio::sync::Mutex<managed_usage::UsageState>,
}

pub(crate) struct WorktreeReplacementClaim<'a> {
    runtime: &'a RuntimeManager,
    id: Uuid,
}

impl Drop for WorktreeReplacementClaim<'_> {
    fn drop(&mut self) {
        self.runtime
            .state
            .lock()
            .unwrap()
            .worktree_reservations
            .remove(&self.id);
    }
}

impl RuntimeState {
    fn workspace_conflicts(
        &self,
        key: &InstanceKey,
        root: &std::path::Path,
        isolated: bool,
    ) -> bool {
        let overlaps = |other: &InstanceKey, existing: &std::path::Path, other_isolated: bool| {
            (isolated || other_isolated)
                && other.lab_id() != key.lab_id()
                && (existing.starts_with(root) || root.starts_with(existing))
        };
        self.launches.iter().any(|(other, launch)| {
            overlaps(other, &launch.settings.workspace_root, launch.isolated_root)
        }) || self
            .worktree_reservations
            .values()
            .any(|(other, roots, other_isolated)| {
                roots
                    .iter()
                    .any(|existing| overlaps(other, existing, *other_isolated))
            })
    }
}

fn normalized_root(root: PathBuf) -> PathBuf {
    root.canonicalize().unwrap_or(root)
}

impl RuntimeManager {
    pub fn new(changes: Arc<Changes>, environment: Arc<Environment>) -> Self {
        Self {
            lab_records: std::sync::OnceLock::new(),
            changes,
            environment,
            state: Mutex::new(RuntimeState {
                entries: HashMap::new(),
                controls: HashMap::new(),
                worktree_reservations: HashMap::new(),
                launches: HashMap::new(),
                containers: HashMap::new(),
                cleanup: HashMap::new(),
                releasing: HashSet::new(),
                probes: HashMap::new(),
                next_probe: 1,
                status_warnings: HashSet::new(),
                config_revision: 1,
                definitions: BTreeMap::new(),
            }),
            usage: tokio::sync::Mutex::new(managed_usage::UsageState::default()),
            logs: Mutex::new(LogBuffer {
                lab_floor: HashMap::new(),
                entries: VecDeque::new(),
                bytes: 0,
                next_sequence: 1,
                evicted_through: 0,
            }),
        }
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> Vec<RuntimeEntry> {
        self.state
            .lock()
            .unwrap()
            .entries
            .values()
            .cloned()
            .collect()
    }

    pub fn view<'a>(
        &self,
        ids: impl Iterator<Item = &'a String>,
    ) -> (Vec<RuntimeEntry>, crate::events::Change) {
        self.view_lab(DEFAULT_LAB_ID, ids)
    }

    pub fn view_lab<'a>(
        &self,
        lab_id: &str,
        ids: impl Iterator<Item = &'a String>,
    ) -> (Vec<RuntimeEntry>, crate::events::Change) {
        let state = self.state.lock().unwrap();
        let entries = ids
            .map(|id| {
                let key = InstanceKey::new(lab_id, id);
                state
                    .entries
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| stopped_entry(&key))
            })
            .collect();
        (entries, self.changes.current())
    }

    pub(crate) fn recorded_lab_entries(&self, lab_id: &str) -> Vec<RuntimeEntry> {
        self.state
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|(key, _)| key.lab_id() == lab_id)
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    pub fn log_snapshot(&self) -> Vec<LogEntry> {
        self.logs.lock().unwrap().entries.iter().cloned().collect()
    }

    pub fn clear_logs(&self) -> u64 {
        self.clear_logs_lab(DEFAULT_LAB_ID)
    }

    pub fn clear_logs_lab(&self, lab: &str) -> u64 {
        let mut buffer = self.logs.lock().unwrap();
        buffer.entries.retain(|entry| entry.lab_id != lab);
        buffer.bytes = buffer.entries.iter().map(log_size).sum();
        let boundary = buffer.next_sequence;
        buffer.lab_floor.insert(lab.to_owned(), boundary);
        self.changes.notify();
        boundary
    }

    pub fn next_log_sequence(&self) -> u64 {
        self.logs.lock().unwrap().next_sequence
    }

    #[cfg(test)]
    pub async fn shutdown(self: &Arc<Self>, _config: Config) {
        self.shutdown_with_dependencies(ShutdownDependencies::new())
            .await;
    }

    pub(crate) async fn shutdown_with_dependencies(
        self: &Arc<Self>,
        prerequisites: ShutdownDependencies,
    ) -> bool {
        let mut remaining: HashSet<_> = self
            .state
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|(_, entry)| entry.managed)
            .map(|(key, _)| key.clone())
            .collect();
        let mut protected = HashSet::new();
        let mut successful = true;
        while !remaining.is_empty() {
            let needed: HashSet<_> = remaining
                .iter()
                .filter_map(|key| prerequisites.get(key))
                .flatten()
                .cloned()
                .collect();
            let batch: Vec<_> = remaining.difference(&needed).cloned().collect();
            if batch.is_empty() {
                for key in remaining {
                    self.shutdown_warning(&key, "Shutdown retained a service because dependency order could not be established");
                }
                return false;
            }
            let mut stops = JoinSet::new();
            for key in batch {
                remaining.remove(&key);
                if protected.contains(&key) {
                    successful = false;
                    self.shutdown_warning(
                        &key,
                        "Shutdown retained a prerequisite of a service with unfinished cleanup",
                    );
                    protected.extend(prerequisites.get(&key).into_iter().flatten().cloned());
                    continue;
                }
                let runtime = Arc::clone(self);
                stops.spawn(async move {
                    let result = runtime.release_key(&key, None).await;
                    (key, result)
                });
            }
            let mut lost_worker = false;
            while let Some(result) = stops.join_next().await {
                match result {
                    Ok((key, Err(error))) => {
                        successful = false;
                        self.shutdown_warning(&key, &error);
                        protected.extend(prerequisites.get(&key).into_iter().flatten().cloned());
                    }
                    Ok((_, Ok(_))) => {}
                    Err(_) => lost_worker = true,
                }
            }
            if lost_worker {
                for key in remaining {
                    self.shutdown_warning(
                        &key,
                        "Shutdown retained a prerequisite after a cleanup worker was interrupted",
                    );
                }
                return false;
            }
        }
        successful
    }

    fn shutdown_warning(&self, key: &InstanceKey, detail: &str) {
        let generation = self
            .entry_instance(key)
            .generation_id
            .and_then(|id| Uuid::parse_str(&id).ok());
        self.push_log(key, generation, LogStream::System, detail.to_owned());
    }

    // Configuration edits invalidate any observation in flight before publishing their revision.
    pub fn configuration_changed(&self, revision: u64, invalidated: &[String]) {
        self.configuration_with_definitions(revision, invalidated, BTreeMap::new());
    }

    pub(crate) fn configuration_with_definitions(
        &self,
        revision: u64,
        invalidated: &[String],
        definitions: BTreeMap<String, RuntimeDefinition>,
    ) {
        let mut state = self.state.lock().unwrap();
        state.definitions = definitions;
        state.config_revision = revision;
        let active: HashSet<_> = state
            .launches
            .keys()
            .chain(state.containers.keys())
            .chain(state.releasing.iter())
            .cloned()
            .collect();
        state.entries.retain(|key, _| {
            active.contains(key) || !invalidated.iter().any(|id| id == key.command_id())
        });
        state.status_warnings.retain(|key| {
            active.contains(key) || !invalidated.iter().any(|id| id == key.command_id())
        });
        state.probes.retain(|key, _| {
            active.contains(key) || !invalidated.iter().any(|id| id == key.command_id())
        });
        self.changes.notify();
    }

    pub async fn refresh_statuses(self: &Arc<Self>, config: &Config, revision: u64) {
        let known_probes = {
            let state = self.state.lock().unwrap();
            let known = state
                .entries
                .keys()
                .filter(|key| key.lab_id() != DEFAULT_LAB_ID)
                .cloned()
                .collect::<Vec<_>>();
            known
        };
        let defaults = config
            .commands
            .keys()
            .map(|id| InstanceKey::default_for(id));
        let mut checks = JoinSet::new();
        for key in defaults.chain(known_probes) {
            let Some(command) = config.commands.get(key.command_id()) else {
                continue;
            };
            let Some(project) = config.projects.get(&command.project_id) else {
                continue;
            };
            let runtime = Arc::clone(self);
            let command = command.clone();
            let project = project.clone();
            checks.spawn(async move {
                let _ = runtime
                    .refresh_status(&key, &command, &project, revision)
                    .await;
            });
        }
        while checks.join_next().await.is_some() {}
    }

    pub(crate) async fn probe_generation(
        &self,
        key: &InstanceKey,
        generation: &str,
    ) -> Result<bool, String> {
        let generation = Uuid::parse_str(generation).map_err(|_| "Unknown process generation")?;
        let settings = {
            let state = self.state.lock().unwrap();
            let launch = state
                .launches
                .get(key)
                .filter(|launch| launch.generation == generation)
                .ok_or("Process generation was superseded")?;
            Arc::clone(&launch.settings)
        };
        let invocation = settings
            .status_script
            .as_ref()
            .ok_or("No approved status command")?;
        let ready = Self::check_status(&settings.environment, invocation, settings.cwd.clone())
            .await
            .unwrap_or(false);
        let state = self.state.lock().unwrap();
        if !state
            .launches
            .get(key)
            .is_some_and(|launch| launch.generation == generation)
        {
            return Err("Process generation was superseded".into());
        }
        Ok(ready)
    }

    pub(crate) fn mark_probe_health(&self, key: &InstanceKey, generation: &str, healthy: bool) {
        self.update_probe_health(
            key,
            generation,
            if healthy { "healthy" } else { "unhealthy" },
            false,
        );
    }

    pub(crate) fn reset_probe_health(&self, key: &InstanceKey, generation: &str) {
        self.update_probe_health(key, generation, "unknown", false);
    }

    pub(crate) fn mark_first_probe_failure(&self, key: &InstanceKey, generation: &str) {
        self.update_probe_health(key, generation, "unhealthy", true);
    }

    fn update_probe_health(
        &self,
        key: &InstanceKey,
        generation: &str,
        health: &str,
        only_unknown: bool,
    ) {
        let mut state = self.state.lock().unwrap();
        if let Some(entry) = state.entries.get_mut(key).filter(|entry| {
            entry.generation_id.as_deref() == Some(generation)
                && entry.status == ProcessStatus::Running
                && entry.health != health
                && (!only_unknown || entry.health == "unknown")
        }) {
            entry.health = health.into();
            self.changes.notify();
        }
    }

    async fn check_status(
        environment: &Environment,
        script: &Invocation,
        cwd: PathBuf,
    ) -> Result<bool, &'static str> {
        let mut process = invocation_command(environment, script, cwd);
        process.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = process
            .spawn()
            .map_err(|_| "Status check could not start")?;
        let pid = child.id();
        match timeout(STATUS_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => match status.code() {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => Err("Status unavailable. Expected exit 0 for running or 1 for stopped"),
            },
            Ok(Err(_)) => Err("Status check failed"),
            Err(_) => {
                if let Some(pid) = pid {
                    terminate_tree(pid, true).await;
                }
                let _ = child.wait().await;
                Err("Status check timed out")
            }
        }
    }

    async fn refresh_status(
        &self,
        key: &InstanceKey,
        command: &HandyCommand,
        project: &Project,
        revision: u64,
    ) -> Result<(), String> {
        let (launch, probe, definition) = {
            let mut state = self.state.lock().unwrap();
            if state.containers.contains_key(key) {
                return Ok(());
            }
            let launch = state.launches.get(key).cloned();
            if (launch.is_none() && state.config_revision != revision)
                || launch
                    .as_ref()
                    .is_some_and(|launch| launch.settings.one_shot)
                || state.controls.contains_key(key)
                || state.releasing.contains(key)
            {
                return Ok(());
            }
            let probe = state.next_probe;
            state.next_probe += 1;
            (
                launch,
                probe,
                state.definitions.get(key.command_id()).cloned(),
            )
        };
        let generation = launch.as_ref().map(|launch| launch.generation);
        let current;
        let settings = if let Some(launch) = &launch {
            launch.settings.as_ref()
        } else {
            current = match LaunchSettings::from_definition(
                command,
                project,
                &self.environment,
                definition,
            ) {
                Ok(settings) => settings,
                Err(_) => return Ok(()),
            };
            &current
        };
        let Some(script) = &settings.status_script else {
            return Ok(());
        };
        let result = Self::check_status(&settings.environment, script, settings.cwd.clone()).await;
        let mut state = self.state.lock().unwrap();
        if (generation.is_none() && state.config_revision != revision)
            || state.probes.get(key).is_some_and(|latest| *latest > probe)
            || state.launches.get(key).map(|launch| launch.generation) != generation
            || state.controls.contains_key(key)
            || state.releasing.contains(key)
        {
            return Ok(());
        }
        state.probes.insert(key.clone(), probe);
        match result {
            Ok(running) => {
                state.status_warnings.remove(key);
                let status = if running {
                    ProcessStatus::Running
                } else {
                    ProcessStatus::Stopped
                };
                if state.entries.get(key).is_none_or(|entry| {
                    entry.status_unknown
                        || entry.status != status
                        || entry.generation_id != generation.map(|id| id.to_string())
                }) {
                    self.set_status(&mut state, key, generation, status, None);
                    self.push_log(
                        key,
                        generation,
                        LogStream::System,
                        if running {
                            "Status check detected a running service"
                        } else {
                            "Status check detected that the service stopped"
                        }
                        .into(),
                    );
                }
                Ok(())
            }
            Err(error) => {
                let entry = state
                    .entries
                    .entry(key.clone())
                    .or_insert_with(|| stopped_entry(key));
                entry.status_unknown = true;
                entry.health = "unknown".into();
                if state.status_warnings.insert(key.clone()) {
                    self.changes.notify();
                    self.push_log(key, generation, LogStream::System, error.into());
                }
                Err(format!("STATUS_UNAVAILABLE: {error}"))
            }
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        command: HandyCommand,
        project: Project,
    ) -> Result<StartDisposition, String> {
        self.start_instance(&InstanceKey::default_for(&command.id), command, project)
            .await
    }

    pub async fn start_instance(
        self: &Arc<Self>,
        key: &InstanceKey,
        command: HandyCommand,
        project: Project,
    ) -> Result<StartDisposition, String> {
        let (settings, revision) = self.prepare_process_start(key, &command, &project)?;
        self.start_prepared_process(key, settings, revision, &command, &project)
            .await
    }

    pub(crate) fn prepare_process_start(
        &self,
        key: &InstanceKey,
        command: &HandyCommand,
        project: &Project,
    ) -> Result<(LaunchSettings, u64), String> {
        let (revision, definition) = {
            let state = self.state.lock().unwrap();
            (
                state.config_revision,
                state.definitions.get(key.command_id()).cloned(),
            )
        };
        let settings =
            LaunchSettings::from_definition(command, project, &self.environment, definition)?;
        Ok((settings, revision))
    }

    pub(crate) async fn start_prepared_process(
        self: &Arc<Self>,
        key: &InstanceKey,
        settings: LaunchSettings,
        revision: u64,
        command: &HandyCommand,
        project: &Project,
    ) -> Result<StartDisposition, String> {
        let observe_existing = !settings.one_shot;
        if observe_existing {
            self.refresh_status(key, command, project, revision).await?;
        }
        self.start_with_settings(key, settings, revision, observe_existing)
            .await
    }

    pub(crate) fn frozen_settings(&self, key: &InstanceKey) -> Option<LaunchSettings> {
        self.state
            .lock()
            .unwrap()
            .launches
            .get(key)
            .map(|launch| (*launch.settings).clone())
    }

    fn is_isolated_workspace(&self, key: &InstanceKey) -> bool {
        key.lab_id() != crate::instance::DEFAULT_LAB_ID
            && crate::lab_isolation::lab_records::valid_lab_id(key.lab_id())
    }

    pub(crate) fn pin_worktree_replacement(
        &self,
        key: &InstanceKey,
        previous: &LaunchSettings,
        replacement: &LaunchSettings,
    ) -> Result<WorktreeReplacementClaim<'_>, String> {
        let isolated = self.is_isolated_workspace(key);
        let mut state = self.state.lock().unwrap();
        let roots = vec![
            previous.workspace_root.clone(),
            replacement.workspace_root.clone(),
        ];
        if roots
            .iter()
            .any(|root| state.workspace_conflicts(key, root, isolated))
        {
            return Err(
                "LAB_RESOURCE_CONFLICT: another lab already uses this worktree root".into(),
            );
        }
        let id = Uuid::new_v4();
        state
            .worktree_reservations
            .insert(id, (key.clone(), roots, isolated));
        Ok(WorktreeReplacementClaim { runtime: self, id })
    }

    pub(crate) fn tcp_listener_proof(
        &self,
        key: &InstanceKey,
        generation: &str,
        endpoint: std::net::SocketAddr,
    ) -> Option<Vec<u64>> {
        let generation = Uuid::parse_str(generation).ok()?;
        let process = {
            let state = self.state.lock().unwrap();
            if !state
                .launches
                .get(key)
                .is_some_and(|launch| launch.generation == generation)
            {
                return None;
            }
            state.controls.get(key)?.identity.clone()
        };
        let proof = process.listener_proof(endpoint)?;
        let state = self.state.lock().unwrap();
        state
            .launches
            .get(key)
            .is_some_and(|launch| launch.generation == generation)
            .then_some(proof)
    }

    pub(crate) async fn start_with_settings(
        self: &Arc<Self>,
        key: &InstanceKey,
        settings: LaunchSettings,
        revision: u64,
        observe_existing: bool,
    ) -> Result<StartDisposition, String> {
        // Block known project-wide cleanup forms. Trusted user scripts remain responsible
        // for verifying their own exact external target.
        if settings
            .stop_script
            .as_ref()
            .is_some_and(Invocation::compose_down)
        {
            return Err(
                "COMPOSE_SCOPE_REQUIRED: replace project-wide down with a scoped service command"
                    .into(),
            );
        }
        let mut state = self.state.lock().unwrap();
        if observe_existing && state.status_warnings.contains(key) {
            return Err("STATUS_UNAVAILABLE: check service status before starting".into());
        }
        if state.containers.contains_key(key) {
            return Err("INSTANCE_CONFLICT: the instance already uses the Docker backend".into());
        }
        if state.releasing.contains(key) {
            return Err(
                "CLEANUP_PENDING: wait for the existing release before starting this service"
                    .into(),
            );
        }
        if let Some(launch) = state.launches.get(key) {
            if !launch.settings.matches(&settings) {
                return Err(
                    "INSTANCE_CONFLICT: the running instance uses different launch settings".into(),
                );
            }
            if state.cleanup.get(key).is_some_and(|cleanup| cleanup.failed) {
                return Err(
                    "CLEANUP_PENDING: retry the existing release before starting this service"
                        .into(),
                );
            }
            if state
                .entries
                .get(key)
                .is_some_and(|entry| entry.status == ProcessStatus::Failed)
                && (!settings.one_shot || state.controls.contains_key(key))
            {
                return Err(
                    "STOP_FAILED: retry the existing release before starting this service".into(),
                );
            }
            return Ok(StartDisposition::Managed);
        }
        if state.config_revision != revision {
            return Err(
                "CONFIG_CHANGED: refresh configuration before starting this service".into(),
            );
        }
        if state.cleanup.contains_key(key) {
            return Err(
                "CLEANUP_PENDING: retry the existing desktop release before starting this service"
                    .into(),
            );
        }
        if state
            .entries
            .get(key)
            .is_some_and(|entry| entry.status == ProcessStatus::Running)
        {
            if observe_existing {
                return Ok(StartDisposition::Observed);
            }
            return Err("EXTERNAL_INSTANCE: cannot start over an observed service".into());
        }

        // The state lock also protects process publication below. Distinct
        // per-instance lifecycle locks cannot race a cross-lab root claim.
        let isolated_root = self.is_isolated_workspace(key);
        if state.workspace_conflicts(key, &settings.workspace_root, isolated_root) {
            return Err(
                "LAB_RESOURCE_CONFLICT: another lab already uses this worktree root".into(),
            );
        }
        let settings = Arc::new(settings);
        state.invalidate_probes(key);
        state.status_warnings.remove(key);
        let mut process = invocation_command(
            &settings.environment,
            &settings.command,
            settings.cwd.clone(),
        );
        let generation = Uuid::new_v4();
        if let Some(records) = self.lab_records.get() {
            records.begin_process(key, generation).map_err(|_| {
                "PROCESS_CHECKPOINT_FAILED: check pending process reviews and profile storage"
                    .to_owned()
            })?;
        }
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.finish_process_intent(key, generation);
                self.set_status(&mut state, key, None, ProcessStatus::Failed, None);
                self.push_log(
                    key,
                    None,
                    LogStream::System,
                    format!("Could not start: {error}"),
                );
                return Err(error.to_string());
            }
        };
        let pid = child
            .id()
            .ok_or_else(|| "The process started without a process id".to_string())?;
        let launch = Arc::new(LaunchRecord {
            generation,
            isolated_root,
            settings,
        });
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (stop, mut stop_receiver) = mpsc::channel(1);
        let (terminal, terminal_receiver) = watch::channel(ChildExit::Waiting);
        state.controls.insert(
            key.clone(),
            ProcessControl {
                stop,
                terminal: terminal_receiver,
                identity: tcp_owner::ProcessIdentity::capture(pid),
            },
        );
        if launch.settings.stop_script.is_some() || launch.settings.one_shot {
            state.cleanup.insert(
                key.clone(),
                Cleanup {
                    settings: Arc::clone(&launch.settings),
                    script_completed: false,
                    owned: true,
                    failed: false,
                },
            );
        }
        state.launches.insert(key.clone(), Arc::clone(&launch));
        self.set_status(
            &mut state,
            key,
            Some(generation),
            ProcessStatus::Running,
            None,
        );
        self.push_log(
            key,
            Some(generation),
            LogStream::System,
            format!("Started in {}", launch.settings.cwd.display()),
        );
        drop(state);

        if let Some(stdout) = stdout {
            tokio::spawn(read_output(
                Arc::clone(self),
                key.clone(),
                generation,
                launch.settings.environment.clone(),
                LogStream::Stdout,
                stdout,
            ));
        }
        if let Some(stderr) = stderr {
            tokio::spawn(read_output(
                Arc::clone(self),
                key.clone(),
                generation,
                launch.settings.environment.clone(),
                LogStream::Stderr,
                stderr,
            ));
        }

        let runtime = Arc::clone(self);
        let key = key.clone();
        tokio::spawn(async move {
            let (mut was_stopped, mut result) =
                wait_or_stop(&mut child, pid, &mut stop_receiver).await;
            let status = loop {
                match result {
                    Ok(status) => break status,
                    Err(error) => {
                        {
                            let mut state = runtime.state.lock().unwrap();
                            if !state.is_generation(&key, generation) {
                                return;
                            }
                            if let Some(cleanup) = state.cleanup.get_mut(&key) {
                                cleanup.failed = true;
                            }
                            runtime.set_status(
                                &mut state,
                                &key,
                                Some(generation),
                                ProcessStatus::Failed,
                                None,
                            );
                            terminal.send_replace(ChildExit::WaitFailed);
                            runtime.push_log(
                                &key,
                                Some(generation),
                                LogStream::System,
                                format!("Could not confirm child exit: {error}"),
                            );
                        }
                        if stop_receiver.recv().await.is_none() {
                            return;
                        }
                        was_stopped = true;
                        // Signal only after polling the original child handle.
                        result = match child.try_wait() {
                            Ok(Some(status)) => Ok(status),
                            Ok(None) => stop_child(&mut child, pid).await,
                            Err(error) => Err(error),
                        };
                    }
                }
            };
            runtime.child_exited(&key, generation, was_stopped, status, &terminal);
        });
        Ok(StartDisposition::Managed)
    }

    fn finish_process_intent(&self, key: &InstanceKey, generation: Uuid) {
        if self
            .lab_records
            .get()
            .is_some_and(|records| records.end_process(key, &generation.to_string()).is_err())
        {
            self.push_log(
                key,
                Some(generation),
                LogStream::System,
                "Could not clear the process checkpoint. Review the service on reopen.".into(),
            );
        }
    }

    fn child_exited(
        &self,
        key: &InstanceKey,
        generation: Uuid,
        was_stopped: bool,
        status: ExitStatus,
        terminal: &watch::Sender<ChildExit>,
    ) {
        let mut state = self.state.lock().unwrap();
        if !state.is_generation(key, generation) {
            return;
        }
        let code = status.code();
        let stopping = was_stopped || state.releasing.contains(key);
        let (process_status, message) = if stopping {
            (ProcessStatus::Stopped, "Stopped".into())
        } else if status.success() {
            (ProcessStatus::Completed, "Completed".into())
        } else {
            (
                ProcessStatus::Failed,
                format!(
                    "Exited with code {}",
                    code.map_or_else(|| "unknown".into(), |code| code.to_string())
                ),
            )
        };
        state.controls.remove(key);
        if process_status == ProcessStatus::Failed {
            if let Some(cleanup) = state.cleanup.get_mut(key) {
                if !cleanup.settings.one_shot {
                    cleanup.failed = true;
                }
            }
        }
        if !state.cleanup.contains_key(key) && !stopping {
            self.finish_process_intent(key, generation);
            state.launches.remove(key);
        }
        let status = if stopping && state.cleanup.contains_key(key) {
            ProcessStatus::Stopping
        } else {
            process_status
        };
        self.set_status(&mut state, key, Some(generation), status, code);
        self.push_log(key, Some(generation), LogStream::System, message);
        terminal.send_replace(ChildExit::Confirmed);
    }

    #[cfg(test)]
    async fn stop(&self, command: &HandyCommand, project: &Project) -> Result<(), String> {
        let external = !self.entry(&command.id).managed;
        self.release(command, project, external).await.map(|_| ())
    }

    pub async fn release(
        &self,
        command: &HandyCommand,
        project: &Project,
        explicit_desktop: bool,
    ) -> Result<bool, String> {
        self.release_instance(
            &InstanceKey::default_for(&command.id),
            command,
            project,
            explicit_desktop,
        )
        .await
    }

    pub async fn release_instance(
        &self,
        key: &InstanceKey,
        command: &HandyCommand,
        project: &Project,
        explicit_desktop: bool,
    ) -> Result<bool, String> {
        let desktop = if explicit_desktop {
            let definition = self
                .state
                .lock()
                .unwrap()
                .definitions
                .get(key.command_id())
                .cloned();
            let settings =
                LaunchSettings::from_definition(command, project, &self.environment, definition)?;
            if settings
                .stop_script
                .as_ref()
                .is_some_and(Invocation::compose_down)
            {
                return Err("COMPOSE_SCOPE_REQUIRED: use a scoped stop".into());
            }
            let Some(probe) = settings.status_script.as_ref() else {
                return Err("STATUS_UNAVAILABLE: external stop requires a status command".into());
            };
            if settings.stop_script.is_none()
                || Self::check_status(&settings.environment, probe, settings.cwd.clone()).await
                    != Ok(true)
            {
                return Err(
                    "STATUS_UNAVAILABLE: refresh before stopping an external service".into(),
                );
            }
            Some(settings)
        } else {
            None
        };
        self.release_key(key, desktop).await
    }

    pub(crate) async fn release_managed_instance(&self, key: &InstanceKey) -> Result<bool, String> {
        self.release_key(key, None).await
    }

    async fn release_key(
        &self,
        key: &InstanceKey,
        desktop: Option<LaunchSettings>,
    ) -> Result<bool, String> {
        let container = self.state.lock().unwrap().containers.contains_key(key);
        if container && desktop.is_none() {
            return self.release_container(key).await;
        }
        let (control, cleanup, generation) = {
            let mut state = self.state.lock().unwrap();
            if state.releasing.contains(key) {
                return Err("CLEANUP_PENDING: release is already in progress".into());
            }
            if desktop.is_some()
                && (state.launches.contains_key(key)
                    || state.containers.contains_key(key)
                    || !state.entries.get(key).is_some_and(|entry| {
                        entry.status == ProcessStatus::Running
                            && !entry.status_unknown
                            && !entry.managed
                            && entry.generation_id.is_none()
                    }))
            {
                return Err("STATUS_UNAVAILABLE: external service changed".into());
            }
            if !state.cleanup.contains_key(key)
                && state
                    .entries
                    .get(key)
                    .is_some_and(|entry| entry.status == ProcessStatus::Running && !entry.managed)
            {
                if let Some(settings) = &desktop {
                    if settings.stop_script.is_some() {
                        let settings = Arc::new(settings.clone());
                        state.cleanup.insert(
                            key.clone(),
                            Cleanup {
                                settings,
                                script_completed: false,
                                owned: false,
                                failed: false,
                            },
                        );
                    }
                }
            }
            let control = state.controls.get(key).cloned();
            // A foreground bridge can exit without stopping its service. During a
            // requested release, keep its frozen probe and checkpoint until verified.
            // Retrying this cleanup only probes, it never signals a surviving peer.
            if control.is_some() && !state.cleanup.contains_key(key) {
                if let Some(settings) = state
                    .launches
                    .get(key)
                    .map(|launch| Arc::clone(&launch.settings))
                    .filter(|settings| {
                        settings.status_script.is_some()
                            && settings.stop_script.is_none()
                            && !settings.one_shot
                    })
                {
                    state.cleanup.insert(
                        key.clone(),
                        Cleanup {
                            settings,
                            script_completed: true,
                            owned: true,
                            failed: false,
                        },
                    );
                }
            }
            let cleanup = state
                .cleanup
                .get(key)
                .filter(|cleanup| cleanup.owned || desktop.is_some())
                .cloned();
            if control.is_none() && cleanup.is_none() {
                return Ok(false);
            }
            let generation = state.launches.get(key).map(|launch| launch.generation);
            state.releasing.insert(key.clone());
            state.invalidate_probes(key);
            self.set_status(&mut state, key, generation, ProcessStatus::Stopping, None);
            (control, cleanup, generation)
        };
        let _guard = ReleaseGuard { runtime: self, key };

        let mut cleanup_result = Ok(());
        if let Some(cleanup) = &cleanup {
            if let Some(script) = cleanup
                .settings
                .stop_script
                .as_ref()
                .filter(|_| !cleanup.script_completed)
            {
                self.push_log(
                    key,
                    generation,
                    LogStream::System,
                    "Running configured stop command".into(),
                );
                let mut process = invocation_command(
                    &cleanup.settings.environment,
                    script,
                    cleanup.settings.cwd.clone(),
                );
                cleanup_result = match self
                    .cleanup_output(key, generation, &cleanup.settings.environment, &mut process)
                    .await
                {
                    Ok(output) if output.success() => {
                        self.state
                            .lock()
                            .unwrap()
                            .cleanup
                            .get_mut(key)
                            .unwrap()
                            .script_completed = true;
                        Ok(())
                    }
                    Ok(_) => Err("Configured stop command failed"),
                    Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                        Err("Configured stop command timed out")
                    }
                    Err(_) => Err("Could not run the configured stop command"),
                };
                if cleanup_result.is_err() {
                    self.state
                        .lock()
                        .unwrap()
                        .cleanup
                        .get_mut(key)
                        .unwrap()
                        .failed = true;
                }
            }
        }

        if let Some(mut control) = control {
            let terminal = timeout(Duration::from_secs(5), async {
                if *control.terminal.borrow_and_update() == ChildExit::Confirmed {
                    return Ok(ChildExit::Confirmed);
                }
                let _ = control.stop.send(()).await;
                control.terminal.changed().await?;
                Ok::<_, watch::error::RecvError>(*control.terminal.borrow())
            })
            .await;
            let error = match terminal {
                Ok(Ok(ChildExit::Confirmed)) => None,
                Ok(_) => Some("STOP_FAILED: could not confirm child exit"),
                Err(_) => Some("STOP_TIMEOUT: process did not acknowledge exit"),
            };
            if let Some(error) = error {
                let mut state = self.state.lock().unwrap();
                if let Some(cleanup) = state.cleanup.get_mut(key) {
                    cleanup.failed = true;
                }
                if state.controls.contains_key(key) {
                    self.set_status(&mut state, key, generation, ProcessStatus::Failed, None);
                }
                return Err(error.into());
            }
        }
        if cleanup_result.is_ok() {
            if let Some(cleanup) = &cleanup {
                if let Some(script) = cleanup
                    .settings
                    .status_script
                    .as_ref()
                    .filter(|_| !cleanup.settings.one_shot)
                {
                    cleanup_result = match Self::check_status(
                        &cleanup.settings.environment,
                        script,
                        cleanup.settings.cwd.clone(),
                    )
                    .await
                    {
                        Ok(false) => Ok(()),
                        Ok(true) => Err("Status check still reports a running service"),
                        Err(error) => Err(error),
                    };
                }
            }
        }

        let mut state = self.state.lock().unwrap();
        if let Err(error) = cleanup_result {
            if let Some(cleanup) = state.cleanup.get_mut(key) {
                cleanup.failed = true;
            }
            self.set_status(&mut state, key, generation, ProcessStatus::Failed, None);
            self.push_log(key, generation, LogStream::System, error.into());
            return Err(format!("STOP_FAILED: {error}"));
        }
        state.cleanup.remove(key);
        if let Some(launch) = state.launches.remove(key) {
            self.finish_process_intent(key, launch.generation);
        }
        self.set_status(&mut state, key, generation, ProcessStatus::Stopped, None);
        if cleanup.is_some() {
            self.push_log(
                key,
                generation,
                LogStream::System,
                "Configured cleanup completed".into(),
            );
        }
        Ok(true)
    }

    async fn cleanup_output(
        &self,
        key: &InstanceKey,
        generation: Option<Uuid>,
        environment: &Environment,
        process: &mut tokio::process::Command,
    ) -> std::io::Result<ExitStatus> {
        let mut child = process.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = self.capture_output(key, generation, environment, LogStream::Stdout, stdout);
        let err = self.capture_output(key, generation, environment, LogStream::Stderr, stderr);
        let pid = child.id();
        match timeout(Duration::from_secs(8), async {
            let (status, _, _) = tokio::join!(child.wait(), out, err);
            status
        })
        .await
        {
            Ok(status) => status,
            Err(_) => {
                if let Some(pid) = pid {
                    terminate_tree(pid, true).await;
                }
                let _ = child.wait().await;
                Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
            }
        }
    }

    async fn capture_output<R: AsyncRead + Unpin>(
        &self,
        key: &InstanceKey,
        generation: Option<Uuid>,
        environment: &Environment,
        stream: LogStream,
        output: R,
    ) {
        bounded_lines(output, |line| {
            self.push_log(key, generation, stream, environment.redact(&line))
        })
        .await;
    }

    pub fn is_active(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.releasing.iter().any(|key| key.command_id() == id)
            || state.entries.iter().any(|(key, entry)| {
                key.command_id() == id
                    && (matches!(
                        entry.status,
                        ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping
                    ) || entry.managed
                        || entry.cleanup_pending)
            })
    }

    pub fn entry(&self, id: &str) -> RuntimeEntry {
        self.entry_instance(&InstanceKey::default_for(id))
    }

    pub fn entry_instance(&self, key: &InstanceKey) -> RuntimeEntry {
        self.state
            .lock()
            .unwrap()
            .entries
            .get(key)
            .cloned()
            .unwrap_or_else(|| stopped_entry(key))
    }

    fn set_status(
        &self,
        state: &mut RuntimeState,
        key: &InstanceKey,
        generation: Option<Uuid>,
        status: ProcessStatus,
        exit_code: Option<i32>,
    ) {
        let container = state.containers.get(key).map(ContainerRuntime::evidence);
        let applied_limits = state
            .containers
            .get(key)
            .and_then(ContainerRuntime::applied_limits);
        let cleanup = state.cleanup.get(key);
        let running = state.controls.contains_key(key);
        let worktree = state
            .launches
            .get(key)
            .and_then(|launch| launch.settings.worktree.clone());
        let entry = state
            .entries
            .entry(key.clone())
            .or_insert_with(|| stopped_entry(key));
        if entry.generation_id != generation.map(|id| id.to_string()) {
            entry.started_at = None;
        }
        if status != ProcessStatus::Running
            || entry.generation_id != generation.map(|id| id.to_string())
        {
            entry.health = "unknown".into();
        }
        if (running || container.is_some())
            && status == ProcessStatus::Running
            && entry.started_at.is_none()
        {
            entry.started_at = Some(now());
        }
        entry.generation_id = generation.map(|id| id.to_string());
        entry.worktree = worktree;
        entry.status_unknown = false;
        entry.status = status;
        entry.exit_code = exit_code;
        entry.managed =
            running || container.is_some() || cleanup.is_some_and(|cleanup| cleanup.owned);
        entry.cleanup_pending = container.is_some() || cleanup.is_some();
        entry.container = container;
        entry.applied_limits = applied_limits;
        self.changes.notify();
    }

    pub fn status(&self, command_id: &str) -> Option<ProcessStatus> {
        self.state
            .lock()
            .unwrap()
            .entries
            .get(&InstanceKey::default_for(command_id))
            .map(|entry| entry.status)
    }

    #[cfg(test)]
    pub(crate) fn seed_history_log(&self, lab: &str, command: &str, text: &str) {
        self.push_log(
            &InstanceKey::new(lab, command),
            None,
            LogStream::Stdout,
            text.into(),
        );
    }

    fn push_log(
        &self,
        key: &InstanceKey,
        generation: Option<Uuid>,
        stream: LogStream,
        text: String,
    ) {
        let mut text = self.environment.redact(&text);
        if text.len() > LINE_LIMIT_BYTES {
            let mut boundary = LINE_LIMIT_BYTES;
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
            text.push_str(" … [line truncated]");
        }
        let mut buffer = self.logs.lock().unwrap();
        let entry = LogEntry {
            sequence: buffer.next_sequence,
            timestamp: now(),
            command_id: key.command_id().into(),
            lab_id: key.lab_id().into(),
            instance_id: key.encoded(),
            generation_id: generation.map(|id| id.to_string()),
            stream,
            text,
        };
        buffer.next_sequence += 1;
        buffer.bytes += log_size(&entry);
        buffer.entries.push_back(entry);
        while buffer.bytes > LOG_LIMIT_BYTES {
            if let Some(removed) = buffer.entries.pop_front() {
                buffer.bytes = buffer.bytes.saturating_sub(log_size(&removed));
                buffer.evicted_through = removed.sequence;
            }
        }
        drop(buffer);
        self.changes.notify();
    }

    pub fn log_read_snapshot(&self, after: u64) -> (Vec<LogEntry>, u64, u64) {
        self.log_read_snapshot_lab(DEFAULT_LAB_ID, after)
    }

    pub(crate) fn log_history_snapshot(
        &self,
        lab: &str,
        before: Option<(u64, u64)>,
        command: Option<&str>,
        contains: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> LogHistorySnapshot {
        let buffer = self.logs.lock().unwrap();
        let epoch = *buffer.lab_floor.get(lab).unwrap_or(&1);
        let before = before.filter(|(cursor_epoch, _)| *cursor_epoch == epoch);
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut has_older = false;
        for entry in buffer.entries.iter().rev() {
            if entry.lab_id != lab
                || before.is_some_and(|(_, sequence)| entry.sequence >= sequence)
                || command.is_some_and(|id| id != entry.command_id)
                || contains.is_some_and(|needle| {
                    !entry.text.contains(needle) && !entry.text.to_lowercase().contains(needle)
                })
            {
                continue;
            }
            // Raw text is a lower bound on encoded size. Keep one large entry so the
            // caller can truncate it and advance, while bounding the snapshot allocation.
            if entries.len() == max_entries
                || (!entries.is_empty() && bytes + entry.text.len() > max_bytes)
            {
                has_older = true;
                break;
            }
            bytes += entry.text.len();
            entries.push(entry.clone());
        }
        LogHistorySnapshot {
            entries,
            has_older,
            epoch,
            earliest_sequence: epoch.max(buffer.evicted_through + 1),
            watermark: buffer.next_sequence.saturating_sub(1),
        }
    }

    pub fn log_read_snapshot_lab(&self, lab_id: &str, after: u64) -> (Vec<LogEntry>, u64, u64) {
        let buffer = self.logs.lock().unwrap();
        let oldest = buffer
            .entries
            .front()
            .map_or(buffer.next_sequence, |entry| entry.sequence);
        let earliest = oldest.max(*buffer.lab_floor.get(lab_id).unwrap_or(&1));
        (
            buffer
                .entries
                .iter()
                .filter(|entry| entry.sequence > after && entry.lab_id == lab_id)
                .cloned()
                .collect(),
            earliest,
            buffer.next_sequence.saturating_sub(1),
        )
    }

    pub fn read_logs(
        &self,
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        self.read_logs_lab(DEFAULT_LAB_ID, after, command_id, max_entries, max_bytes)
    }

    pub fn read_logs_lab(
        &self,
        lab_id: &str,
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        let snapshot = self.log_read_snapshot_lab(lab_id, after);
        Self::read_log_snapshot(&snapshot, after, command_id, max_entries, max_bytes)
    }

    pub fn read_log_snapshot(
        snapshot: &(Vec<LogEntry>, u64, u64),
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        let (candidates, earliest, latest) = snapshot;
        let earliest = *earliest;
        let gap = after.saturating_add(1) < earliest;
        let mut next = after.max(earliest.saturating_sub(1));
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for entry in candidates {
            if command_id.is_some_and(|id| id != entry.command_id) {
                next = entry.sequence;
                continue;
            }
            let mut entry = entry.clone();
            let mut size = serde_json::to_vec(&entry).unwrap().len();
            if entries.len() >= max_entries || (!entries.is_empty() && bytes + size > max_bytes) {
                more = true;
                break;
            }
            // Always make cursor progress, even when a single entry exceeds the response budget.
            let mut metadata = entry.clone();
            metadata.text = " [entry truncated for response]".into();
            if size > max_bytes && serde_json::to_vec(&metadata).unwrap().len() > max_bytes {
                // Config IDs are unbounded in v1; fail closed rather than overrun a caller's budget.
                more = true;
                break;
            }
            if size > max_bytes {
                let original = entry.text.clone();
                let marker = " [entry truncated for response]";
                let mut low = 0;
                let mut high = original.chars().count();
                while low < high {
                    let middle = (low + high + 1) / 2;
                    let boundary = original
                        .char_indices()
                        .nth(middle)
                        .map_or(original.len(), |(i, _)| i);
                    entry.text = format!("{}{}", &original[..boundary], marker);
                    if serde_json::to_vec(&entry).unwrap().len() <= max_bytes {
                        low = middle;
                    } else {
                        high = middle - 1;
                    }
                }
                let boundary = original
                    .char_indices()
                    .nth(low)
                    .map_or(original.len(), |(i, _)| i);
                entry.text = format!("{}{}", &original[..boundary], marker);
                size = serde_json::to_vec(&entry).unwrap().len();
            }
            bytes += size + 1;
            next = entry.sequence;
            entries.push(entry);
        }

        if !more {
            next = next.max(*latest);
        }
        (entries, next, earliest, more, gap)
    }
}

fn configured(script: Option<&str>) -> Option<&str> {
    script.filter(|script| !script.trim().is_empty())
}

fn command_directory(command: &HandyCommand, project: &Project) -> PathBuf {
    PathBuf::from(&project.base_dir).join(&command.cwd)
}

fn stopped_entry(key: &InstanceKey) -> RuntimeEntry {
    RuntimeEntry {
        command_id: key.command_id().into(),
        lab_id: key.lab_id().into(),
        instance_id: key.encoded(),
        generation_id: None,
        worktree: None,
        container: None,
        applied_limits: None,
        health: "unknown".into(),
        status: ProcessStatus::Stopped,
        status_unknown: false,
        managed: false,
        cleanup_pending: false,
        exit_code: None,
        started_at: None,
    }
}

async fn read_output<R: AsyncRead + Unpin>(
    runtime: Arc<RuntimeManager>,
    key: InstanceKey,
    generation: Uuid,
    environment: Arc<Environment>,
    stream: LogStream,
    output: R,
) {
    runtime
        .capture_output(&key, Some(generation), &environment, stream, output)
        .await;
}

fn log_size(entry: &LogEntry) -> usize {
    entry.text.len() + entry.command_id.len() + entry.lab_id.len() + entry.instance_id.len() + 192
}

// Discard oversized lines completely: splitting them could split a secret and defeat redaction.
async fn bounded_lines<R: AsyncRead + Unpin>(output: R, mut emit: impl FnMut(String)) {
    let mut reader = BufReader::new(output);
    let mut pending = Vec::new();
    let mut discarding = false;
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) if !chunk.is_empty() => chunk,
            _ => break,
        };
        let consumed = chunk
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        let newline = chunk[consumed - 1] == b'\n';
        if pending.len() + consumed > LINE_LIMIT_BYTES {
            discarding = true;
            pending.clear();
        }
        if !discarding {
            pending.extend_from_slice(&chunk[..consumed]);
        }
        reader.consume(consumed);
        if newline {
            if discarding {
                emit("[oversized log line omitted]".into());
            } else {
                emit(
                    String::from_utf8_lossy(&pending)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned(),
                );
            }
            pending.clear();
            discarding = false;
        }
    }
    if discarding {
        emit("[oversized log line omitted]".into());
    } else if !pending.is_empty() {
        emit(String::from_utf8_lossy(&pending).into_owned());
    }
}

async fn wait_or_stop(
    child: &mut tokio::process::Child,
    pid: u32,
    stop: &mut mpsc::Receiver<()>,
) -> (bool, std::io::Result<ExitStatus>) {
    tokio::select! {
        result = child.wait() => (false, result),
        _ = stop.recv() => (true, stop_child(child, pid).await),
    }
}

async fn stop_child(child: &mut tokio::process::Child, pid: u32) -> std::io::Result<ExitStatus> {
    terminate_tree(pid, false).await;
    match timeout(Duration::from_secs(3), child.wait()).await {
        Ok(result) => result,
        Err(_) => {
            terminate_tree(pid, true).await;
            child.wait().await
        }
    }
}

fn invocation_command(
    environment: &Environment,
    invocation: &Invocation,
    cwd: PathBuf,
) -> tokio::process::Command {
    let mut command = match invocation {
        Invocation::Program(program) => {
            let mut command = std::process::Command::new(&program.executable);
            command.args(&program.args);
            command
        }
        Invocation::Shell(script) => {
            #[cfg(unix)]
            {
                let default_shell = if cfg!(target_os = "macos") {
                    "/bin/zsh"
                } else {
                    "/bin/sh"
                };
                let shell = environment
                    .values
                    .get(std::ffi::OsStr::new("SHELL"))
                    .cloned()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| default_shell.into());
                let mut command = std::process::Command::new(shell);
                command.args(["-lc", script]);
                command
            }
            #[cfg(windows)]
            {
                let mut command = std::process::Command::new("powershell.exe");
                command.args(["-NoLogo", "-NoProfile", "-Command", script]);
                command
            }
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0000_0200);
    }
    command
        .env_clear()
        .envs(environment.values.iter())
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    command
}

#[cfg(unix)]
async fn terminate_tree(pid: u32, force: bool) {
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

#[cfg(windows)]
async fn terminate_tree(pid: u32, _force: bool) {
    let _ = tokio::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_down_is_a_subcommand_not_a_service_or_path() {
        assert!(Invocation::Program(Program {
            executable: "docker".into(),
            args: ["compose", "-f", "/tmp/with space/compose.yaml", "down"]
                .into_iter()
                .map(String::from)
                .collect(),
        })
        .compose_down());
        for script in [
            "docker compose -f /tmp/down/compose.yaml stop api",
            "docker compose stop down",
            "docker compose -p down stop api",
        ] {
            assert!(!Invocation::Shell(script.into()).compose_down(), "{script}");
        }
        for script in [
            "docker --context local compose down",
            "docker compose -p test -f compose.yml down -v",
            "/usr/bin/docker-compose down",
        ] {
            assert!(Invocation::Shell(script.into()).compose_down(), "{script}");
        }
    }

    #[cfg(unix)]
    fn long_running() -> &'static str {
        "sleep 30"
    }

    #[cfg(windows)]
    fn long_running() -> &'static str {
        "Start-Sleep -Seconds 30"
    }

    #[cfg(unix)]
    fn output_and_wait() -> &'static str {
        "printf 'stdout\\n'; printf 'stderr\\n' >&2; sleep 30"
    }

    #[cfg(windows)]
    fn output_and_wait() -> &'static str {
        "Write-Output 'stdout'; [Console]::Error.WriteLine('stderr'); Start-Sleep -Seconds 30"
    }

    #[cfg(unix)]
    fn create_marker(path: &std::path::Path) -> String {
        format!("touch '{}'", path.display())
    }

    #[cfg(windows)]
    fn create_marker(path: &std::path::Path) -> String {
        format!(
            "New-Item -ItemType File -Path '{}' -Force | Out-Null",
            path.display()
        )
    }

    #[cfg(unix)]
    fn remove_marker(path: &std::path::Path) -> String {
        format!("rm '{}'", path.display())
    }

    #[cfg(windows)]
    fn remove_marker(path: &std::path::Path) -> String {
        format!("Remove-Item -Path '{}'", path.display())
    }

    #[cfg(unix)]
    fn marker_status(path: &std::path::Path) -> String {
        format!("test -f '{}'", path.display())
    }

    #[cfg(windows)]
    fn marker_status(path: &std::path::Path) -> String {
        format!(
            "if (Test-Path -Path '{}') {{ exit 0 }} else {{ exit 1 }}",
            path.display()
        )
    }

    #[cfg(unix)]
    fn wait_for_marker(path: &std::path::Path) -> String {
        format!("while [ ! -f '{}' ]; do sleep 0.05; done", path.display())
    }

    #[cfg(windows)]
    fn wait_for_marker(path: &std::path::Path) -> String {
        format!(
            "while (-not (Test-Path -Path '{}')) {{ Start-Sleep -Milliseconds 50 }}",
            path.display()
        )
    }

    #[cfg(unix)]
    fn create_marker_then_wait(path: &std::path::Path) -> String {
        format!("{}; sleep 0.2", create_marker(path))
    }

    #[cfg(windows)]
    fn create_marker_then_wait(path: &std::path::Path) -> String {
        format!("{}; Start-Sleep -Milliseconds 200", create_marker(path))
    }

    #[cfg(unix)]
    fn completed_command() -> &'static str {
        "true"
    }

    #[cfg(windows)]
    fn completed_command() -> &'static str {
        "exit 0"
    }

    #[cfg(unix)]
    fn cleanup_output() -> &'static str {
        "printf 'cleanup\\n'"
    }

    #[cfg(windows)]
    fn cleanup_output() -> &'static str {
        "Write-Output 'cleanup'"
    }

    fn project() -> Project {
        Project {
            id: "project".into(),
            name: "Test project".into(),
            base_dir: std::env::current_dir().unwrap().display().to_string(),
            command_ids: vec![],
        }
    }

    fn command(id: &str, command: &str, stop_command: Option<&str>) -> HandyCommand {
        HandyCommand {
            id: id.into(),
            project_id: "project".into(),
            name: id.into(),
            command: command.into(),
            cwd: ".".into(),
            stop_command: stop_command.map(str::to_owned),
            status_command: None,
        }
    }

    async fn wait_for_status(runtime: &RuntimeManager, id: &str, status: ProcessStatus) {
        for _ in 0..200 {
            if runtime
                .snapshot()
                .iter()
                .any(|entry| entry.command_id == id && entry.status == status)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{id} did not reach {status:?}");
    }

    async fn wait_for_log(runtime: &RuntimeManager, text: &str) {
        for _ in 0..200 {
            if runtime
                .log_snapshot()
                .iter()
                .any(|entry| entry.text == text)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("log entry {text:?} was not captured");
    }

    #[tokio::test]
    async fn starts_stops_and_captures_both_log_streams() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let project = project();
        let command = command("server", output_and_wait(), None);

        runtime
            .start(command.clone(), project.clone())
            .await
            .unwrap();
        wait_for_status(&runtime, "server", ProcessStatus::Running).await;
        wait_for_log(&runtime, "stdout").await;
        wait_for_log(&runtime, "stderr").await;

        runtime.stop(&command, &project).await.unwrap();
        wait_for_status(&runtime, "server", ProcessStatus::Stopped).await;
    }

    #[tokio::test]
    async fn detects_external_status_and_skips_duplicate_start() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let mut project = project();
        let marker = std::env::temp_dir().join(format!("handy-status-{}", now()));
        let launched = std::env::temp_dir().join(format!("handy-launched-{}", now()));
        std::fs::write(&marker, "running").unwrap();
        let mut command = command("api", &create_marker(&launched), None);
        command.status_command = Some(marker_status(&marker));
        project.command_ids = vec![command.id.clone()];
        let config = Config {
            schema_version: 1,
            projects: HashMap::from([(project.id.clone(), project.clone())]),
            commands: HashMap::from([(command.id.clone(), command.clone())]),
            groups: HashMap::new(),
        };

        runtime.refresh_statuses(&config, 1).await;
        assert_eq!(runtime.status("api"), Some(ProcessStatus::Running));
        runtime
            .start(command.clone(), project.clone())
            .await
            .unwrap();
        assert!(!launched.exists());

        std::fs::remove_file(&marker).unwrap();
        runtime.refresh_statuses(&config, 1).await;
        assert_eq!(runtime.status("api"), Some(ProcessStatus::Stopped));

        let _ = std::fs::remove_file(launched);
    }

    #[tokio::test]
    async fn external_service_is_rechecked_but_not_stopped_on_shutdown() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let mut project = project();
        let marker = std::env::temp_dir().join(format!("handy-external-{}", now()));
        std::fs::write(&marker, "running").unwrap();
        let mut command = command(
            "external",
            completed_command(),
            Some(&remove_marker(&marker)),
        );
        command.status_command = Some(marker_status(&marker));
        project.command_ids = vec![command.id.clone()];
        let config = Config {
            schema_version: 1,
            projects: HashMap::from([(project.id.clone(), project.clone())]),
            commands: HashMap::from([(command.id.clone(), command.clone())]),
            groups: HashMap::new(),
        };

        runtime.refresh_statuses(&config, 1).await;
        let entry = runtime
            .snapshot()
            .into_iter()
            .find(|entry| entry.command_id == command.id)
            .unwrap();
        assert_eq!(entry.status, ProcessStatus::Running);
        assert!(!entry.managed);

        runtime.shutdown(config).await;
        assert!(marker.exists());

        runtime.stop(&command, &project).await.unwrap();
        assert!(!marker.exists());
        assert_eq!(runtime.status("external"), Some(ProcessStatus::Stopped));
    }

    #[tokio::test]
    async fn completed_command_runs_its_configured_cleanup() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let project = project();
        let command = command("database", completed_command(), Some(cleanup_output()));

        runtime
            .start(command.clone(), project.clone())
            .await
            .unwrap();
        wait_for_status(&runtime, "database", ProcessStatus::Completed).await;

        runtime.stop(&command, &project).await.unwrap();
        wait_for_status(&runtime, "database", ProcessStatus::Stopped).await;
        wait_for_log(&runtime, "cleanup").await;
        wait_for_log(&runtime, "Configured cleanup completed").await;
    }

    #[tokio::test]
    async fn unconfirmed_child_exit_preserves_control_and_retries_without_repeating_cleanup() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let project = project();
        let command = command("database", long_running(), Some(cleanup_output()));
        let key = InstanceKey::default_for(&command.id);
        let launch = Arc::new(LaunchRecord {
            isolated_root: false,
            generation: Uuid::new_v4(),
            settings: Arc::new(LaunchSettings::resolve(
                &command,
                &project,
                &runtime.environment,
            )),
        });
        let (stop, mut stop_receiver) = mpsc::channel(1);
        let (terminal, terminal_receiver) = watch::channel(ChildExit::Waiting);
        {
            let mut state = runtime.state.lock().unwrap();
            state.controls.insert(
                key.clone(),
                ProcessControl {
                    stop,
                    terminal: terminal_receiver,
                    identity: tcp_owner::ProcessIdentity::capture(0),
                },
            );
            state.cleanup.insert(
                key.clone(),
                Cleanup {
                    settings: Arc::clone(&launch.settings),
                    script_completed: false,
                    owned: true,
                    failed: false,
                },
            );
            state.launches.insert(key.clone(), Arc::clone(&launch));
            runtime.set_status(
                &mut state,
                &key,
                Some(launch.generation),
                ProcessStatus::Running,
                None,
            );
        }
        let fake_runtime = runtime.clone();
        let watcher = tokio::spawn(async move {
            stop_receiver.recv().await.unwrap();
            terminal.send_replace(ChildExit::WaitFailed);
            stop_receiver.recv().await.unwrap();
            fake_runtime.state.lock().unwrap().controls.remove(&key);
            terminal.send_replace(ChildExit::Confirmed);
        });

        assert_eq!(
            runtime.stop(&command, &project).await.unwrap_err(),
            "STOP_FAILED: could not confirm child exit"
        );
        let pending = runtime.entry(&command.id);
        assert_eq!(pending.status, ProcessStatus::Failed);
        assert!(pending.managed);
        assert!(pending.cleanup_pending);
        runtime.stop(&command, &project).await.unwrap();
        watcher.await.unwrap();
        let released = runtime.entry(&command.id);
        assert_eq!(released.status, ProcessStatus::Stopped);
        assert!(!released.managed);
        assert!(!released.cleanup_pending);
        assert_eq!(
            runtime
                .log_snapshot()
                .iter()
                .filter(|entry| entry.text == "Running configured stop command")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn cleanup_that_ends_a_process_finishes_as_stopped() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let project = project();
        let marker = std::env::temp_dir().join(format!("handy-stop-{}", now()));
        let command = command(
            "database",
            &wait_for_marker(&marker),
            Some(&create_marker_then_wait(&marker)),
        );

        runtime
            .start(command.clone(), project.clone())
            .await
            .unwrap();
        wait_for_status(&runtime, "database", ProcessStatus::Running).await;
        runtime.stop(&command, &project).await.unwrap();
        wait_for_status(&runtime, "database", ProcessStatus::Stopped).await;

        let _ = std::fs::remove_file(marker);
    }

    #[tokio::test]
    async fn lab_instances_have_independent_processes_and_logs() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let default = InstanceKey::default_for("api");
        let scoped = InstanceKey::new("fixture-secondary", "api");
        let service = command("api", output_and_wait(), Some(cleanup_output()));
        let project = project();

        runtime
            .start_instance(&scoped, service.clone(), project.clone())
            .await
            .unwrap();
        assert_eq!(runtime.entry("api").status, ProcessStatus::Stopped);
        assert!(runtime.read_logs(0, None, 50, 65536).0.is_empty());
        runtime
            .start_instance(&default, service.clone(), project.clone())
            .await
            .unwrap();
        let default_generation = runtime.entry("api").generation_id.unwrap();
        let scoped_generation = runtime.entry_instance(&scoped).generation_id.unwrap();
        assert_ne!(default_generation, scoped_generation);

        runtime
            .start_instance(&default, service.clone(), project.clone())
            .await
            .unwrap();
        assert_eq!(
            runtime.entry("api").generation_id.as_deref(),
            Some(default_generation.as_str())
        );
        assert_eq!(runtime.state.lock().unwrap().controls.len(), 2);

        let mut edited_service = service.clone();
        edited_service.stop_command = Some(completed_command().into());
        let conflict = runtime
            .start_instance(&default, edited_service.clone(), project.clone())
            .await;
        assert!(matches!(conflict, Err(error) if error.starts_with("INSTANCE_CONFLICT:")));

        runtime
            .release_instance(&default, &edited_service, &project, false)
            .await
            .unwrap();
        assert_eq!(runtime.entry("api").status, ProcessStatus::Stopped);
        assert_eq!(
            runtime.entry_instance(&scoped).status,
            ProcessStatus::Running
        );
        runtime
            .release_instance(&scoped, &service, &project, false)
            .await
            .unwrap();

        for (key, generation) in [(&default, default_generation), (&scoped, scoped_generation)] {
            let entries = runtime
                .read_logs_lab(key.lab_id(), 0, Some("api"), 50, 65536)
                .0;
            assert!(entries.iter().any(|entry| entry.text == "cleanup"));
            assert_eq!(
                entries
                    .iter()
                    .filter(|entry| entry.text.starts_with("Started in "))
                    .count(),
                1
            );
            for entry in entries {
                assert_eq!(entry.instance_id, key.encoded());
                assert_eq!(entry.generation_id.as_deref(), Some(generation.as_str()));
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn obsolete_probe_and_exit_cannot_change_replacement() {
        use std::os::unix::process::ExitStatusExt;

        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let key = InstanceKey::default_for("api");
        let directory = std::env::temp_dir().join(format!("handy-probe-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let started = directory.join("started");
        let finish = directory.join("finish");
        let mut obsolete = command("api", long_running(), None);
        obsolete.status_command = Some(format!(
            "{}; {}; exit 0",
            create_marker(&started),
            wait_for_marker(&finish)
        ));
        let service = command("api", long_running(), None);
        let project = project();
        let status_runtime = runtime.clone();
        let status_key = key.clone();
        let status_project = project.clone();
        let pending_probe = tokio::spawn(async move {
            status_runtime
                .refresh_status(&status_key, &obsolete, &status_project, 1)
                .await
        });
        timeout(Duration::from_secs(3), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        runtime
            .start_instance(&key, service.clone(), project.clone())
            .await
            .unwrap();
        let previous = runtime.state.lock().unwrap().launches[&key].generation;
        runtime
            .release_instance(&key, &service, &project, false)
            .await
            .unwrap();
        runtime
            .start_instance(&key, service.clone(), project.clone())
            .await
            .unwrap();
        let replacement = runtime.state.lock().unwrap().launches[&key].generation;
        assert_ne!(previous, replacement);

        std::fs::write(&finish, "").unwrap();
        pending_probe.await.unwrap().unwrap();
        let (terminal, receiver) = watch::channel(ChildExit::Waiting);
        runtime.child_exited(
            &key,
            previous,
            false,
            ExitStatus::from_raw(1 << 8),
            &terminal,
        );
        assert!(*receiver.borrow() == ChildExit::Waiting);
        assert_eq!(runtime.entry("api").status, ProcessStatus::Running);
        assert!(runtime.entry("api").managed);
        assert_eq!(
            runtime.entry("api").generation_id.as_deref(),
            Some(replacement.to_string().as_str())
        );
        assert!(runtime
            .log_snapshot()
            .iter()
            .all(|entry| !entry.text.starts_with("Status check detected")
                && !entry.text.starts_with("Exited with code")));

        runtime
            .release_instance(&key, &service, &project, false)
            .await
            .unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn long_unicode_entry_is_truncated_once_and_advances() {
        let runtime = RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::from_values(Default::default())),
        );
        let id = InstanceKey::default_for(&"a".repeat(380));
        runtime.push_log(&id, None, LogStream::Stdout, "é\"".repeat(1000));
        let (entries, cursor, _, _, _) = runtime.read_logs(0, None, 1, 1024);
        assert_eq!(cursor, 1);
        assert_eq!(entries.len(), 1);
        assert!(serde_json::to_vec(&entries[0]).unwrap().len() <= 1024);
        assert_eq!(
            entries[0]
                .text
                .matches("[entry truncated for response]")
                .count(),
            1
        );
    }

    #[test]
    fn clearing_logs_returns_the_next_sequence() {
        let runtime =
            RuntimeManager::new(Arc::new(Changes::new()), Arc::new(Environment::capture()));
        runtime.push_log(
            &InstanceKey::default_for("api"),
            None,
            LogStream::Stdout,
            "before".into(),
        );

        let boundary = runtime.clear_logs();
        runtime.push_log(
            &InstanceKey::default_for("api"),
            None,
            LogStream::Stdout,
            "after".into(),
        );

        assert_eq!(boundary, 2);
        assert_eq!(runtime.log_snapshot()[0].sequence, boundary);
    }

    #[tokio::test]
    async fn shutdown_stops_every_running_command() {
        let runtime = Arc::new(RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::capture()),
        ));
        let mut project = project();
        let first = command("api", long_running(), None);
        let second = command("worker", long_running(), None);
        project.command_ids = vec![first.id.clone(), second.id.clone()];

        runtime.start(first.clone(), project.clone()).await.unwrap();
        runtime
            .start(second.clone(), project.clone())
            .await
            .unwrap();
        wait_for_status(&runtime, "api", ProcessStatus::Running).await;
        wait_for_status(&runtime, "worker", ProcessStatus::Running).await;

        let config = Config {
            schema_version: 1,
            projects: HashMap::from([(project.id.clone(), project)]),
            commands: HashMap::from([(first.id.clone(), first), (second.id.clone(), second)]),
            groups: HashMap::new(),
        };
        runtime.shutdown(config).await;

        wait_for_status(&runtime, "api", ProcessStatus::Stopped).await;
        wait_for_status(&runtime, "worker", ProcessStatus::Stopped).await;
    }
}

#[cfg(test)]
mod workspace_claim_tests {
    use super::*;

    #[test]
    fn replacement_reserves_exact_workspace_across_labs_until_drop() {
        let runtime = RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::from_values(std::collections::BTreeMap::new())),
        );
        let project = Project {
            id: "fixture".into(),
            name: "Fixture".into(),
            base_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            command_ids: Vec::new(),
        };
        let command = HandyCommand {
            id: "api".into(),
            project_id: project.id.clone(),
            name: "API".into(),
            command: "fixture".into(),
            cwd: ".".into(),
            stop_command: None,
            status_command: None,
        };
        let settings = LaunchSettings::resolve(&command, &project, &runtime.environment);
        let first = InstanceKey::new("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "api");
        let next = InstanceKey::new("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "api");
        let claim = runtime
            .pin_worktree_replacement(&first, &settings, &settings)
            .unwrap();
        assert!(matches!(
            runtime.pin_worktree_replacement(&next, &settings, &settings),
            Err(error) if error.starts_with("LAB_RESOURCE_CONFLICT")
        ));
        drop(claim);
        assert!(runtime
            .pin_worktree_replacement(&next, &settings, &settings)
            .is_ok());
    }
}
