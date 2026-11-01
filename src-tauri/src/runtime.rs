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
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, Duration};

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

struct ProcessControl {
    stop: mpsc::Sender<()>,
}

pub struct RuntimeManager {
    pub changes: Arc<Changes>,
    pub environment: Arc<Environment>,
    entries: Mutex<HashMap<String, RuntimeEntry>>,
    logs: Mutex<LogBuffer>,
    controls: AsyncMutex<HashMap<String, ProcessControl>>,
    status_warnings: Mutex<HashSet<String>>,
}

impl RuntimeManager {
    pub fn new(changes: Arc<Changes>, environment: Arc<Environment>) -> Self {
        Self {
            changes,
            environment,
            entries: Mutex::new(HashMap::new()),
            logs: Mutex::new(LogBuffer {
                entries: VecDeque::new(),
                bytes: 0,
                next_sequence: 1,
            }),
            controls: AsyncMutex::new(HashMap::new()),
            status_warnings: Mutex::new(HashSet::new()),
        }
    }

    pub fn snapshot(&self) -> Vec<RuntimeEntry> {
        self.entries.lock().unwrap().values().cloned().collect()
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

    pub fn can_stop(&self, command: &HandyCommand) -> bool {
        let entry = self.entries.lock().unwrap().get(&command.id).cloned();
        let has_stop_command = command
            .stop_command
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        entry.is_some_and(|entry| {
            (matches!(
                entry.status,
                ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping
            ) && (entry.managed || has_stop_command))
                || (matches!(
                    entry.status,
                    ProcessStatus::Completed | ProcessStatus::Failed
                ) && has_stop_command
                    && entry.managed)
        })
    }

    pub async fn shutdown(self: &Arc<Self>, config: Config) {
        let mut stops = JoinSet::new();
        for command in config
            .commands
            .values()
            .filter(|command| self.is_managed(&command.id) && self.can_stop(command))
        {
            let Some(project) = config.projects.get(&command.project_id) else {
                continue;
            };
            let runtime = Arc::clone(self);
            let command = command.clone();
            let project = project.clone();
            stops.spawn(async move { runtime.stop(&command, &project).await });
        }
        while stops.join_next().await.is_some() {}
        let _ = timeout(Duration::from_secs(4), async {
            while !self.controls.lock().await.is_empty() {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }

    pub async fn refresh_statuses(self: &Arc<Self>, config: &Config) {
        let mut checks = JoinSet::new();
        for command in config.commands.values().filter(|command| {
            command
                .status_command
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        }) {
            let Some(project) = config.projects.get(&command.project_id) else {
                continue;
            };
            let runtime = Arc::clone(self);
            let command = command.clone();
            let project = project.clone();
            checks.spawn(async move {
                let _ = runtime.refresh_status(&command, &project).await;
            });
        }
        while checks.join_next().await.is_some() {}
    }

    async fn refresh_status(
        &self,
        command: &HandyCommand,
        project: &Project,
    ) -> Result<(), String> {
        if self.controls.lock().await.contains_key(&command.id) {
            return Ok(());
        }
        let Some(status_command) = command.status_command.as_deref() else {
            return Ok(());
        };
        let mut process = shell_command(
            &self.environment,
            status_command,
            PathBuf::from(&project.base_dir).join(&command.cwd),
        );
        process.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = process
            .spawn()
            .map_err(|_| "STATUS_UNAVAILABLE: status check could not start".to_string())?;
        let pid = child.id();
        let checked = timeout(STATUS_TIMEOUT, child.wait()).await;
        if checked.is_err() {
            if let Some(pid) = pid {
                terminate_tree(pid, true).await;
            }
            let _ = child.wait().await;
        }
        match checked {
            Ok(Ok(status)) => {
                self.status_warnings.lock().unwrap().remove(&command.id);
                self.set_external_status(command, status.success());
                Ok(())
            }
            Ok(Err(_)) => {
                self.warn_status_once(command, "Status check failed".into());
                Err("STATUS_UNAVAILABLE: status check failed".into())
            }
            Err(_) => {
                self.warn_status_once(command, "Status check timed out".into());
                Err("STATUS_UNAVAILABLE: status check timed out".into())
            }
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        command: HandyCommand,
        project: Project,
    ) -> Result<(), String> {
        if command
            .status_command
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            self.refresh_status(&command, &project).await?;
        }
        {
            let mut entries = self.entries.lock().unwrap();
            if matches!(
                entries.get(&command.id).map(|entry| entry.status),
                Some(ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping)
            ) {
                return Ok(());
            }
            entries.insert(
                command.id.clone(),
                RuntimeEntry {
                    command_id: command.id.clone(),
                    status: ProcessStatus::Starting,
                    managed: true,
                    health: "unknown".into(),
                    exit_code: None,
                    started_at: Some(now()),
                },
            );
        }
        self.emit_runtime();

        let cwd = PathBuf::from(&project.base_dir).join(&command.cwd);
        let mut process = shell_command(&self.environment, &command.command, cwd);
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.set_status(&command.id, ProcessStatus::Failed, None, false);
                self.push_log(
                    &command.id,
                    LogStream::System,
                    format!("Could not start: {error}"),
                );
                return Err(error.to_string());
            }
        };
        let pid = child
            .id()
            .ok_or_else(|| "The process started without a process id".to_string())?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (stop, stop_receiver) = mpsc::channel(1);
        self.controls
            .lock()
            .await
            .insert(command.id.clone(), ProcessControl { stop });
        self.set_status(&command.id, ProcessStatus::Running, None, true);
        self.push_log(
            &command.id,
            LogStream::System,
            format!("Started in {}", project.base_dir),
        );

        if let Some(stdout) = stdout {
            tokio::spawn(read_output(
                Arc::clone(self),
                command.id.clone(),
                LogStream::Stdout,
                stdout,
            ));
        }
        if let Some(stderr) = stderr {
            tokio::spawn(read_output(
                Arc::clone(self),
                command.id.clone(),
                LogStream::Stderr,
                stderr,
            ));
        }

        let runtime = Arc::clone(self);
        let needs_cleanup = command
            .stop_command
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let command_id = command.id;
        tokio::spawn(async move {
            let (was_stopped, result) = wait_or_stop(&mut child, pid, stop_receiver).await;
            runtime.controls.lock().await.remove(&command_id);
            let was_stopping = runtime.status(&command_id) == Some(ProcessStatus::Stopping);
            match result {
                Ok(status) if was_stopped || was_stopping => {
                    runtime.set_status(&command_id, ProcessStatus::Stopped, status.code(), false);
                    runtime.push_log(&command_id, LogStream::System, "Stopped".into());
                }
                Ok(status) if status.success() => {
                    runtime.set_status(
                        &command_id,
                        ProcessStatus::Completed,
                        status.code(),
                        needs_cleanup,
                    );
                    runtime.push_log(&command_id, LogStream::System, "Completed".into());
                }
                Ok(status) => {
                    runtime.set_status(
                        &command_id,
                        ProcessStatus::Failed,
                        status.code(),
                        needs_cleanup,
                    );
                    runtime.push_log(
                        &command_id,
                        LogStream::System,
                        format!(
                            "Exited with code {}",
                            status
                                .code()
                                .map_or_else(|| "unknown".into(), |code| code.to_string())
                        ),
                    );
                }
                Err(error) => {
                    runtime.set_status(&command_id, ProcessStatus::Failed, None, needs_cleanup);
                    runtime.push_log(
                        &command_id,
                        LogStream::System,
                        format!("Process error: {error}"),
                    );
                }
            }
        });
        Ok(())
    }

    pub async fn stop(&self, command: &HandyCommand, project: &Project) -> Result<(), String> {
        let sender = {
            let controls = self.controls.lock().await;
            let sender = controls
                .get(&command.id)
                .map(|control| control.stop.clone());
            if sender.is_some() {
                self.set_status(&command.id, ProcessStatus::Stopping, None, true);
            }
            sender
        };
        let stop_command = command
            .stop_command
            .as_deref()
            .filter(|value| !value.trim().is_empty());

        if sender.is_none() && stop_command.is_none() {
            return Ok(());
        }
        let mut cleanup_succeeded = true;
        if let Some(stop_command) = stop_command {
            self.push_log(
                &command.id,
                LogStream::System,
                "Running configured stop command".into(),
            );
            let mut process = shell_command(
                &self.environment,
                stop_command,
                PathBuf::from(&project.base_dir).join(&command.cwd),
            );
            match self.cleanup_output(&command.id, &mut process).await {
                Ok(output) => {
                    if !output.success() {
                        cleanup_succeeded = false;
                        self.push_log(
                            &command.id,
                            LogStream::System,
                            "Configured stop command failed".into(),
                        );
                    }
                }
                Err(error) if error.kind() != std::io::ErrorKind::TimedOut => {
                    cleanup_succeeded = false;
                    self.push_log(
                        &command.id,
                        LogStream::System,
                        "Could not start the configured stop command".into(),
                    );
                }
                Err(_) => {
                    cleanup_succeeded = false;
                    self.push_log(
                        &command.id,
                        LogStream::System,
                        "Configured stop command timed out".into(),
                    );
                }
            }
        }
        if let Some(sender) = sender {
            let _ = sender.send(()).await;
        } else if command.status_command.is_some() {
            self.refresh_status(command, project).await?;
            if cleanup_succeeded {
                self.push_log(
                    &command.id,
                    LogStream::System,
                    "Configured cleanup completed".into(),
                );
            }
        } else if cleanup_succeeded {
            self.set_status(&command.id, ProcessStatus::Stopped, None, false);
            self.push_log(
                &command.id,
                LogStream::System,
                "Configured cleanup completed".into(),
            );
        }

        if !cleanup_succeeded {
            return Err("STOP_FAILED: configured cleanup failed or timed out".into());
        }
        timeout(Duration::from_secs(5), async {
            while self.controls.lock().await.contains_key(&command.id) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "STOP_TIMEOUT: process did not exit".to_string())?;
        if self.status(&command.id) == Some(ProcessStatus::Running) {
            return Err("STOP_FAILED: status check still reports a running service".into());
        }
        Ok(())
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
        self.entries.lock().unwrap().get(id).is_some_and(|entry| {
            matches!(
                entry.status,
                ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Stopping
            ) || entry.managed
        })
    }

    pub fn entry(&self, id: &str) -> RuntimeEntry {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or(RuntimeEntry {
                command_id: id.into(),
                health: "unknown".into(),
                status: ProcessStatus::Stopped,
                managed: false,
                exit_code: None,
                started_at: None,
            })
    }

    fn set_status(
        &self,
        command_id: &str,
        status: ProcessStatus,
        exit_code: Option<i32>,
        managed: bool,
    ) {
        let mut entries = self.entries.lock().unwrap();
        let started_at = entries.get(command_id).and_then(|entry| entry.started_at);
        entries.insert(
            command_id.into(),
            RuntimeEntry {
                command_id: command_id.into(),
                status,
                managed,
                health: "unknown".into(),
                exit_code,
                started_at,
            },
        );
        drop(entries);
        self.emit_runtime();
    }

    pub fn status(&self, command_id: &str) -> Option<ProcessStatus> {
        self.entries
            .lock()
            .unwrap()
            .get(command_id)
            .map(|entry| entry.status)
    }

    fn is_managed(&self, command_id: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .get(command_id)
            .is_some_and(|entry| entry.managed)
    }

    fn set_external_status(&self, command: &HandyCommand, running: bool) {
        let status = if running {
            ProcessStatus::Running
        } else {
            ProcessStatus::Stopped
        };
        let mut entries = self.entries.lock().unwrap();
        let current = entries.get(&command.id);
        if current.is_some_and(|entry| {
            entry.managed
                && matches!(
                    entry.status,
                    ProcessStatus::Starting | ProcessStatus::Stopping
                )
        }) || current.is_some_and(|entry| entry.status == status)
        {
            return;
        }
        let managed = running
            && current.is_some_and(|entry| entry.managed)
            && command
                .stop_command
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty());
        entries.insert(
            command.id.clone(),
            RuntimeEntry {
                command_id: command.id.clone(),
                status,
                managed,
                health: "unknown".into(),
                exit_code: None,
                started_at: None,
            },
        );
        drop(entries);
        self.emit_runtime();
        self.push_log(
            &command.id,
            LogStream::System,
            if running {
                "Status check detected a running service"
            } else {
                "Status check detected that the service stopped"
            }
            .into(),
        );
    }

    fn warn_status_once(&self, command: &HandyCommand, warning: String) {
        if self
            .status_warnings
            .lock()
            .unwrap()
            .insert(command.id.clone())
        {
            self.push_log(&command.id, LogStream::System, warning);
        }
    }

    fn emit_runtime(&self) {
        self.changes.notify();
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

    pub fn read_logs(
        &self,
        after: u64,
        command_id: Option<&str>,
        max_entries: usize,
        max_bytes: usize,
    ) -> (Vec<LogEntry>, u64, u64, bool, bool) {
        let buffer = self.logs.lock().unwrap();
        let earliest = buffer
            .entries
            .front()
            .map_or(buffer.next_sequence, |entry| entry.sequence);
        let gap = after.saturating_add(1) < earliest;
        let mut next = after.max(earliest.saturating_sub(1));
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for entry in buffer.entries.iter().filter(|entry| entry.sequence > after) {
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
            while size > max_bytes {
                let mut boundary = entry.text.len() / 2;
                while !entry.text.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                entry.text.truncate(boundary);
                entry.text.push_str(" [entry truncated for response]");
                size = serde_json::to_vec(&entry).unwrap().len();
            }
            bytes += size + 1;
            next = entry.sequence;
            entries.push(entry);
        }

        (entries, next, earliest, more, gap)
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
    mut stop: mpsc::Receiver<()>,
) -> (bool, std::io::Result<ExitStatus>) {
    tokio::select! {
        result = child.wait() => (false, result),
        _ = stop.recv() => {
            terminate_tree(pid, false).await;
            match timeout(Duration::from_secs(3), child.wait()).await {
                Ok(result) => (true, result),
                Err(_) => {
                    terminate_tree(pid, true).await;
                    (true, child.wait().await)
                }
            }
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

        runtime.refresh_statuses(&config).await;
        assert_eq!(runtime.status("api"), Some(ProcessStatus::Running));
        runtime
            .start(command.clone(), project.clone())
            .await
            .unwrap();
        assert!(!launched.exists());

        std::fs::remove_file(&marker).unwrap();
        runtime.refresh_statuses(&config).await;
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

        runtime.refresh_statuses(&config).await;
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
