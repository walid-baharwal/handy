use crate::events::Changes;
use crate::model::{Config, HandyCommand, Project};
use crate::security::Environment;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{timeout, Duration};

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
    pub status: ProcessStatus,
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
    entries: VecDeque<LogEntry>,
    bytes: usize,
    next_sequence: u64,
}

#[derive(Clone)]
struct ProcessControl {
    stop: mpsc::Sender<()>,
    terminal: watch::Receiver<ChildExit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildExit {
    Waiting,
    WaitFailed,
    Confirmed,
}

#[derive(Clone)]
struct Cleanup {
    cwd: PathBuf,
    script: Option<String>,
    status_script: Option<String>,
    owned: bool,
    failed: bool,
}

struct RuntimeState {
    entries: HashMap<String, RuntimeEntry>,
    controls: HashMap<String, ProcessControl>,
    cleanup: HashMap<String, Cleanup>,
    status_warnings: HashSet<String>,
    config_revision: u64,
}

#[derive(PartialEq, Eq)]
pub enum StartDisposition {
    Managed,
    Observed,
}

pub struct RuntimeManager {
    pub changes: Arc<Changes>,
    pub environment: Arc<Environment>,
    state: Mutex<RuntimeState>,
    logs: Mutex<LogBuffer>,
}

impl RuntimeManager {
    pub fn new(changes: Arc<Changes>, environment: Arc<Environment>) -> Self {
        Self {
            changes,
            environment,
            state: Mutex::new(RuntimeState {
                entries: HashMap::new(),
                controls: HashMap::new(),
                cleanup: HashMap::new(),
                status_warnings: HashSet::new(),
                config_revision: 1,
            }),
            logs: Mutex::new(LogBuffer {
                entries: VecDeque::new(),
                bytes: 0,
                next_sequence: 1,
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
        let state = self.state.lock().unwrap();
        let entries = ids
            .map(|id| {
                state
                    .entries
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| stopped_entry(id))
            })
            .collect();
        (entries, self.changes.current())
    }

    pub fn log_snapshot(&self) -> Vec<LogEntry> {
        self.logs.lock().unwrap().entries.iter().cloned().collect()
    }

    pub fn clear_logs(&self) -> u64 {
        let mut buffer = self.logs.lock().unwrap();
        buffer.entries.clear();
        buffer.bytes = 0;
        let boundary = buffer.next_sequence;
        self.changes.notify();
        boundary
    }

    pub fn next_log_sequence(&self) -> u64 {
        self.logs.lock().unwrap().next_sequence
    }

    pub async fn shutdown(self: &Arc<Self>, config: Config) {
        let mut stops = JoinSet::new();
        for command in config
            .commands
            .values()
            .filter(|command| self.entry(&command.id).managed)
        {
            let Some(project) = config.projects.get(&command.project_id) else {
                continue;
            };
            let runtime = Arc::clone(self);
            let command = command.clone();
            let project = project.clone();
            stops.spawn(async move { runtime.release(&command, &project, false).await });
        }
        while stops.join_next().await.is_some() {}
    }

    // Configuration edits invalidate any probes in flight before publishing their revision.
    pub fn configuration_changed(&self, revision: u64, invalidated: &[String]) {
        let mut state = self.state.lock().unwrap();
        state.config_revision = revision;
        for id in invalidated {
            state.entries.remove(id);
            state.status_warnings.remove(id);
        }
        self.changes.notify();
    }

    pub async fn refresh_statuses(self: &Arc<Self>, config: &Config, revision: u64) {
        let mut checks = JoinSet::new();
        for command in config
            .commands
            .values()
            .filter(|command| configured(command.status_command.as_deref()).is_some())
        {
            let Some(project) = config.projects.get(&command.project_id) else {
                continue;
            };
            let runtime = Arc::clone(self);
            let command = command.clone();
            let project = project.clone();
            checks.spawn(async move {
                let _ = runtime.refresh_status(&command, &project, revision).await;
            });
        }
        while checks.join_next().await.is_some() {}
    }

    async fn check_status(&self, script: &str, cwd: PathBuf) -> Result<bool, &'static str> {
        let mut process = shell_command(&self.environment, script, cwd);
        process.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = process
            .spawn()
            .map_err(|_| "Status check could not start")?;
        let pid = child.id();
        match timeout(STATUS_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => Ok(status.success()),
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
        command: &HandyCommand,
        project: &Project,
        revision: u64,
    ) -> Result<(), String> {
        let id = &command.id;
        let Some(script) = configured(command.status_command.as_deref()) else {
            return Ok(());
        };
        {
            let state = self.state.lock().unwrap();
            if state.config_revision != revision || state.controls.contains_key(id) {
                return Ok(());
            }
        }
        let result = self
            .check_status(script, command_directory(command, project))
            .await;
        let mut state = self.state.lock().unwrap();
        if state.config_revision != revision || state.controls.contains_key(id) {
            return Ok(());
        }
        match result {
            Ok(running) => {
                state.status_warnings.remove(id);
                let status = if running {
                    ProcessStatus::Running
                } else {
                    ProcessStatus::Stopped
                };
                if state
                    .entries
                    .get(id)
                    .is_none_or(|entry| entry.status != status)
                {
                    self.set_status(&mut state, id, status, None);
                    self.push_log(
                        id,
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
                if state.status_warnings.insert(id.clone()) {
                    self.push_log(id, LogStream::System, error.into());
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
        let revision = self.state.lock().unwrap().config_revision;
        self.refresh_status(&command, &project, revision).await?;
        let mut state = self.state.lock().unwrap();
        let id = &command.id;
        if let Some(cleanup) = state.cleanup.get(id) {
            if cleanup.failed {
                return Err(
                    "CLEANUP_PENDING: retry the existing release before starting this service"
                        .into(),
                );
            }
            return Ok(StartDisposition::Managed);
        }
        if state.controls.contains_key(id) {
            if state
                .entries
                .get(id)
                .is_some_and(|entry| entry.status == ProcessStatus::Failed)
            {
                return Err(
                    "STOP_FAILED: retry the existing release before starting this service".into(),
                );
            }
            return Ok(StartDisposition::Managed);
        }
        if state
            .entries
            .get(id)
            .is_some_and(|entry| entry.status == ProcessStatus::Running)
        {
            return Ok(StartDisposition::Observed);
        }

        let cwd = command_directory(&command, &project);
        let mut process = shell_command(&self.environment, &command.command, cwd.clone());
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.set_status(&mut state, id, ProcessStatus::Failed, None);
                self.push_log(id, LogStream::System, format!("Could not start: {error}"));
                return Err(error.to_string());
            }
        };
        let pid = child
            .id()
            .ok_or_else(|| "The process started without a process id".to_string())?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (stop, stop_receiver) = mpsc::channel(1);
        let (terminal, terminal_receiver) = tokio::sync::watch::channel(ChildExit::Waiting);
        state.controls.insert(
            id.clone(),
            ProcessControl {
                stop,
                terminal: terminal_receiver,
            },
        );
        if let Some(script) = configured(command.stop_command.as_deref()) {
            state.cleanup.insert(
                id.clone(),
                Cleanup {
                    cwd,
                    script: Some(script.into()),
                    status_script: configured(command.status_command.as_deref()).map(str::to_owned),
                    owned: true,
                    failed: false,
                },
            );
        }
        self.set_status(&mut state, id, ProcessStatus::Running, None);
        drop(state);
        self.push_log(
            id,
            LogStream::System,
            format!("Started in {}", project.base_dir),
        );

        if let Some(stdout) = stdout {
            tokio::spawn(read_output(
                Arc::clone(self),
                id.clone(),
                LogStream::Stdout,
                stdout,
            ));
        }
        if let Some(stderr) = stderr {
            tokio::spawn(read_output(
                Arc::clone(self),
                id.clone(),
                LogStream::Stderr,
                stderr,
            ));
        }

        let runtime = Arc::clone(self);
        let command_id = command.id;
        tokio::spawn(async move {
            let mut stop_receiver = stop_receiver;
            let (mut was_stopped, mut result) =
                wait_or_stop(&mut child, pid, &mut stop_receiver).await;
            let status = loop {
                match result {
                    Ok(status) => break status,
                    Err(error) => {
                        {
                            let mut state = runtime.state.lock().unwrap();
                            if let Some(cleanup) = state.cleanup.get_mut(&command_id) {
                                cleanup.failed = true;
                            }
                            runtime.set_status(
                                &mut state,
                                &command_id,
                                ProcessStatus::Failed,
                                None,
                            );
                            terminal.send_replace(ChildExit::WaitFailed);
                        }
                        runtime.push_log(
                            &command_id,
                            LogStream::System,
                            format!("Could not confirm child exit: {error}"),
                        );
                        if stop_receiver.recv().await.is_none() {
                            return;
                        }
                        was_stopped = true;
                        // Reuse the child handle. Signal the process tree only after polling
                        // the handle confirms the child has not exited.
                        result = match child.try_wait() {
                            Ok(Some(status)) => Ok(status),
                            Ok(None) => stop_child(&mut child, pid).await,
                            Err(error) => Err(error),
                        };
                    }
                }
            };
            let mut state = runtime.state.lock().unwrap();
            let was_stopping = state
                .entries
                .get(&command_id)
                .is_some_and(|entry| entry.status == ProcessStatus::Stopping);
            let (process_status, code, message) = if was_stopped || was_stopping {
                (ProcessStatus::Stopped, status.code(), "Stopped".into())
            } else if status.success() {
                (ProcessStatus::Completed, status.code(), "Completed".into())
            } else {
                (
                    ProcessStatus::Failed,
                    status.code(),
                    format!(
                        "Exited with code {}",
                        status
                            .code()
                            .map_or_else(|| "unknown".into(), |code| code.to_string())
                    ),
                )
            };
            state.controls.remove(&command_id);
            if process_status == ProcessStatus::Failed {
                if let Some(cleanup) = state.cleanup.get_mut(&command_id) {
                    cleanup.failed = true;
                }
            }
            let status = if process_status == ProcessStatus::Stopped
                && state.cleanup.contains_key(&command_id)
            {
                ProcessStatus::Stopping
            } else {
                process_status
            };
            runtime.set_status(&mut state, &command_id, status, code);
            terminal.send_replace(ChildExit::Confirmed);
            drop(state);
            runtime.push_log(&command_id, LogStream::System, message);
        });
        Ok(StartDisposition::Managed)
    }

    #[cfg(test)]
    async fn stop(&self, command: &HandyCommand, project: &Project) -> Result<(), String> {
        self.release(command, project, true).await.map(|_| ())
    }

    pub async fn release(
        &self,
        command: &HandyCommand,
        project: &Project,
        explicit_desktop: bool,
    ) -> Result<bool, String> {
        let id = &command.id;
        let (control, cleanup) = {
            let mut state = self.state.lock().unwrap();
            if !state.cleanup.contains_key(id)
                && explicit_desktop
                && state
                    .entries
                    .get(id)
                    .is_some_and(|entry| entry.status == ProcessStatus::Running && !entry.managed)
            {
                if let Some(script) = configured(command.stop_command.as_deref()) {
                    state.cleanup.insert(
                        id.clone(),
                        Cleanup {
                            cwd: command_directory(command, project),
                            script: Some(script.into()),
                            status_script: configured(command.status_command.as_deref())
                                .map(str::to_owned),
                            owned: false,
                            failed: false,
                        },
                    );
                }
            }
            let control = state.controls.get(id).cloned();
            let cleanup = state
                .cleanup
                .get(id)
                .filter(|cleanup| cleanup.owned || explicit_desktop)
                .cloned();
            if control.is_none() && cleanup.is_none() {
                return Ok(false);
            }
            self.set_status(&mut state, id, ProcessStatus::Stopping, None);
            (control, cleanup)
        };

        let mut cleanup_result = Ok(());
        if let Some(cleanup) = &cleanup {
            if let Some(script) = &cleanup.script {
                self.push_log(
                    id,
                    LogStream::System,
                    "Running configured stop command".into(),
                );
                let mut process = shell_command(&self.environment, script, cleanup.cwd.clone());
                cleanup_result = match self.cleanup_output(id, &mut process).await {
                    Ok(output) if output.success() => {
                        self.state
                            .lock()
                            .unwrap()
                            .cleanup
                            .get_mut(id)
                            .unwrap()
                            .script = None;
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
                        .get_mut(id)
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
                if let Some(cleanup) = state.cleanup.get_mut(id) {
                    cleanup.failed = true;
                }
                if state.controls.contains_key(id) {
                    self.set_status(&mut state, id, ProcessStatus::Failed, None);
                }
                return Err(error.into());
            }
        }
        if cleanup_result.is_ok() {
            if let Some(cleanup) = &cleanup {
                if let Some(script) = &cleanup.status_script {
                    cleanup_result = match self.check_status(script, cleanup.cwd.clone()).await {
                        Ok(false) => Ok(()),
                        Ok(true) => Err("Status check still reports a running service"),
                        Err(error) => Err(error),
                    };
                }
            }
        }

        let mut state = self.state.lock().unwrap();
        if let Err(error) = cleanup_result {
            if let Some(cleanup) = state.cleanup.get_mut(id) {
                cleanup.failed = true;
            }
            self.set_status(&mut state, id, ProcessStatus::Failed, None);
            self.push_log(id, LogStream::System, error.into());
            return Err(format!("STOP_FAILED: {error}"));
        }
        state.cleanup.remove(id);
        self.set_status(&mut state, id, ProcessStatus::Stopped, None);
        if cleanup.is_some() {
            self.push_log(id, LogStream::System, "Configured cleanup completed".into());
        }
        Ok(true)
    }

    async fn cleanup_output(
        &self,
        command_id: &str,
        process: &mut tokio::process::Command,
    ) -> std::io::Result<ExitStatus> {
        let mut child = process.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = self.capture_output(command_id, LogStream::Stdout, stdout);
        let err = self.capture_output(command_id, LogStream::Stderr, stderr);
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

    async fn capture_output<R: AsyncRead + Unpin>(&self, id: &str, stream: LogStream, output: R) {
        bounded_lines(output, |line| self.push_log(id, stream, line)).await;
    }

    pub fn is_active(&self, id: &str) -> bool {
        let entry = self.entry(id);
        matches!(
            entry.status,
            ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping
        ) || entry.managed
            || entry.cleanup_pending
    }

    pub fn entry(&self, id: &str) -> RuntimeEntry {
        self.state
            .lock()
            .unwrap()
            .entries
            .get(id)
            .cloned()
            .unwrap_or_else(|| stopped_entry(id))
    }

    fn set_status(
        &self,
        state: &mut RuntimeState,
        id: &str,
        status: ProcessStatus,
        exit_code: Option<i32>,
    ) {
        let cleanup = state.cleanup.get(id);
        let running = state.controls.contains_key(id);
        let entry = state
            .entries
            .entry(id.into())
            .or_insert_with(|| stopped_entry(id));
        if running && status == ProcessStatus::Running {
            entry.started_at = Some(now());
        }
        entry.status = status;
        entry.exit_code = exit_code;
        entry.managed = running || cleanup.is_some_and(|cleanup| cleanup.owned);
        entry.cleanup_pending = cleanup.is_some();
        self.changes.notify();
    }

    pub fn status(&self, command_id: &str) -> Option<ProcessStatus> {
        self.state
            .lock()
            .unwrap()
            .entries
            .get(command_id)
            .map(|entry| entry.status)
    }

    fn push_log(&self, command_id: &str, stream: LogStream, text: String) {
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
            command_id: command_id.into(),
            stream,
            text,
        };
        buffer.next_sequence += 1;
        buffer.bytes += entry.text.len() + entry.command_id.len() + 128;
        buffer.entries.push_back(entry.clone());
        while buffer.bytes > LOG_LIMIT_BYTES {
            if let Some(removed) = buffer.entries.pop_front() {
                buffer.bytes = buffer
                    .bytes
                    .saturating_sub(removed.text.len() + removed.command_id.len() + 128);
            }
        }
        drop(buffer);
        self.changes.notify();
    }

    pub fn log_read_snapshot(&self, after: u64) -> (Vec<LogEntry>, u64) {
        let buffer = self.logs.lock().unwrap();
        let earliest = buffer
            .entries
            .front()
            .map_or(buffer.next_sequence, |entry| entry.sequence);
        (
            buffer
                .entries
                .iter()
                .filter(|entry| entry.sequence > after)
                .cloned()
                .collect(),
            earliest,
        )
    }

    pub fn read_logs(
        &self,
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        let snapshot = self.log_read_snapshot(after);
        Self::read_log_snapshot(&snapshot, after, command_id, max_entries, max_bytes)
    }

    pub fn read_log_snapshot(
        snapshot: &(Vec<LogEntry>, u64),
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        let (candidates, earliest) = snapshot;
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

        (entries, next, earliest, more, gap)
    }
}

fn configured(script: Option<&str>) -> Option<&str> {
    script.filter(|script| !script.trim().is_empty())
}

fn command_directory(command: &HandyCommand, project: &Project) -> PathBuf {
    PathBuf::from(&project.base_dir).join(&command.cwd)
}

fn stopped_entry(id: &str) -> RuntimeEntry {
    RuntimeEntry {
        command_id: id.into(),
        health: "unknown".into(),
        status: ProcessStatus::Stopped,
        managed: false,
        cleanup_pending: false,
        exit_code: None,
        started_at: None,
    }
}

async fn read_output<R: AsyncRead + Unpin>(
    runtime: Arc<RuntimeManager>,
    command_id: String,
    stream: LogStream,
    output: R,
) {
    runtime.capture_output(&command_id, stream, output).await;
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

fn shell_command(environment: &Environment, script: &str, cwd: PathBuf) -> tokio::process::Command {
    #[cfg(unix)]
    let mut command = {
        use std::os::unix::process::CommandExt;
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
        command.args(["-lc", script]).process_group(0);
        command
    };

    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("powershell.exe");
        command
            .args(["-NoLogo", "-NoProfile", "-Command", script])
            .creation_flags(0x0000_0200);
        command
    };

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
        let (stop, mut stop_receiver) = mpsc::channel(1);
        let (terminal, terminal_receiver) = watch::channel(ChildExit::Waiting);
        {
            let mut state = runtime.state.lock().unwrap();
            state.controls.insert(
                command.id.clone(),
                ProcessControl {
                    stop,
                    terminal: terminal_receiver,
                },
            );
            state.cleanup.insert(
                command.id.clone(),
                Cleanup {
                    cwd: command_directory(&command, &project),
                    script: command.stop_command.clone(),
                    status_script: None,
                    owned: true,
                    failed: false,
                },
            );
            runtime.set_status(&mut state, &command.id, ProcessStatus::Running, None);
        }
        let fake_runtime = runtime.clone();
        let id = command.id.clone();
        let watcher = tokio::spawn(async move {
            stop_receiver.recv().await.unwrap();
            terminal.send_replace(ChildExit::WaitFailed);
            stop_receiver.recv().await.unwrap();
            fake_runtime.state.lock().unwrap().controls.remove(&id);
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

    #[test]
    fn long_unicode_entry_is_truncated_once_and_advances() {
        let runtime = RuntimeManager::new(
            Arc::new(Changes::new()),
            Arc::new(Environment::from_values(Default::default())),
        );
        let id = "a".repeat(380);
        runtime.push_log(&id, LogStream::Stdout, "é\"".repeat(1000));
        let (entries, cursor, _, _, _) = runtime.read_logs(0, None, 1, 512);
        assert_eq!(cursor, 1);
        assert_eq!(entries.len(), 1);
        assert!(serde_json::to_vec(&entries[0]).unwrap().len() <= 512);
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
        runtime.push_log("api", LogStream::Stdout, "before".into());

        let boundary = runtime.clear_logs();
        runtime.push_log("api", LogStream::Stdout, "after".into());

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
