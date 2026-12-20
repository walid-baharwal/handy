use crate::agent_control_quit::AgentQuit;
use crate::application::{Actor, AppError, HandyApplication};
use crate::mcp::HandyMcp;
#[path = "ipc_activation.rs"]
mod launcher_activation;
#[path = "ipc_preferences.rs"]
mod preferences;
use fs2::FileExt;
use interprocess::local_socket::{
    tokio::{prelude::*, Stream},
    ListenerOptions,
};
use preferences::{trusted_directory, AccessPreferences, PreferencesFile};
use rmcp::{transport::async_rw::AsyncRwTransport, ServiceExt};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{timeout, Duration};
use uuid::Uuid;

pub fn data_directory() -> Result<PathBuf, String> {
    dirs::data_dir()
        .map(|path| path.join("app.handy.desktop"))
        .ok_or_else(|| "Could not locate Handy's application data directory".into())
}

/// Held for the entire desktop lifetime, before opening either persistence or the runtime.
pub struct InstanceGuard {
    _file: File,
}

pub(crate) const ALREADY_RUNNING: &str =
    "HANDY_ALREADY_RUNNING: use the existing desktop/tray instance";

#[cfg(feature = "desktop")]
pub(crate) async fn activate_running_profile(directory: &Path) -> Result<(), String> {
    launcher_activation::request(directory).await
}

impl InstanceGuard {
    pub fn acquire(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("instance.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                ALREADY_RUNNING.to_owned()
            } else {
                error.to_string()
            }
        })?;
        Ok(Self { _file: file })
    }
}

#[derive(Clone, Default)]
pub struct Access(Arc<Mutex<AutomationAccess>>, AgentQuit);

#[derive(Default)]
struct AutomationAccess {
    token: Option<String>,
    preferences: AccessPreferences,
}

impl AutomationAccess {
    fn authorized(&self, token: &str) -> bool {
        self.token.as_ref().is_some_and(|expected| {
            let difference = expected
                .as_bytes()
                .iter()
                .zip(token.as_bytes())
                .fold(0, |acc, (a, b)| acc | (a ^ b));
            expected.len() == token.len() && difference == 0
        })
    }

    fn permits_definition_edits(&self) -> bool {
        self.preferences.definition_edits || self.preferences.full_agent_control
    }
}

impl Access {
    pub fn authorized(&self, token: &str) -> bool {
        self.0.lock().unwrap().authorized(token)
    }

    pub(crate) fn require_full_agent_control(&self, token: &str) -> Result<(), AppError> {
        self.with_full_agent_control(token, || Ok(()))
    }

    pub(crate) fn request_graceful_quit(
        &self,
        token: &str,
        confirmed: bool,
    ) -> Result<(), AppError> {
        self.with_full_agent_control(token, || self.1.request(confirmed))
    }

    pub(crate) fn with_full_agent_control<T>(
        &self,
        token: &str,
        action: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        self.with_current_token(token, |access| {
            if !access.preferences.full_agent_control {
                return Err(AppError::new(
                    "FULL_AGENT_CONTROL_DISABLED",
                    "Enable Full agent control in Handy",
                ));
            }
            action()
        })
    }

    pub(crate) fn with_authorized<T>(
        &self,
        token: &str,
        action: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        self.with_current_token(token, |_| action())
    }

    pub(crate) fn with_definition_edits<T>(
        &self,
        token: &str,
        action: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        self.with_current_token(token, |access| {
            if !access.permits_definition_edits() {
                return Err(AppError::new(
                    "DEFINITION_EDITS_DISABLED",
                    "Enable Allow definition edits in Handy before applying definitions",
                ));
            }
            action()
        })
    }

    fn with_current_token<T>(
        &self,
        token: &str,
        action: impl FnOnce(&AutomationAccess) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        // Serialize synchronous admission or commit against permission changes.
        let access = self.0.lock().unwrap();
        if !access.authorized(token) {
            return Err(AppError::new(
                "ACCESS_REVOKED",
                "Local automation access was revoked",
            ));
        }
        action(&access)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    endpoint: String,
    token: String,
    runtime_session_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStatus {
    pub enabled: bool,
    pub definition_edits_enabled: bool,
    pub full_agent_control_enabled: bool,
    pub connection_file: String,
}

pub struct LocalEndpoint {
    pub access: Access,
    connection_file: PathBuf,
    preferences_file: PreferencesFile,
    startup_warning: Option<String>,
    endpoint: String,
    session_id: String,
    task: JoinHandle<()>,
    _activation: Option<launcher_activation::Publication>,
    _owner: Arc<HandyApplication>,
    #[cfg(unix)]
    _socket_directory: Option<SocketDirectory>,
}

#[cfg(unix)]
struct SocketDirectory(PathBuf);

#[cfg(unix)]
impl Drop for SocketDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("runtime.sock"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(unix)]
fn unix_endpoint(directory: &Path) -> Result<(String, Option<SocketDirectory>), String> {
    use std::os::unix::fs::DirBuilderExt;

    let socket = directory.join("runtime.sock");
    // The kernel needs space for the terminating NUL in sockaddr_un.sun_path.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if let Some(path) = socket
        .to_str()
        .filter(|path| path.len() < address.sun_path.len())
    {
        return Ok((path.into(), None));
    }

    // TMPDIR may be nested under the same long home path. Create a new private
    // directory atomically in the system's short, sticky temporary directory.
    let directory = Path::new("/tmp").join(format!("handy-ipc-{}", Uuid::new_v4().simple()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .map_err(|error| format!("Could not create private IPC socket directory: {error}"))?;
    let private = SocketDirectory(directory);
    private_directory(&private.0)?;
    let socket = private.0.join("runtime.sock").to_str().unwrap().to_owned();
    Ok((socket, Some(private)))
}

fn private_directory(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if metadata.file_type().is_symlink() || metadata.uid() != unsafe { libc::geteuid() } {
            return Err("Refusing IPC directory not owned by the current user".into());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use std::process::{Command, Stdio};
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("Refusing a redirected IPC directory".into());
        }
        let output = Command::new("whoami.exe")
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .map_err(|_| "Cannot identify Windows user")?;
        let output = String::from_utf8_lossy(&output.stdout);
        let sid = output
            .split('"')
            .find(|part| part.starts_with("S-1-"))
            .ok_or("Cannot identify Windows user SID")?;
        let status = Command::new("icacls.exe")
            .arg(path)
            .args(["/inheritance:r", "/grant:r", &format!("*{sid}:(OI)(CI)F")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "Cannot restrict IPC permissions")?;
        if !status.success() {
            return Err("Cannot restrict IPC permissions".into());
        }
    }
    Ok(())
}

fn socket_name(endpoint: &str) -> io::Result<interprocess::local_socket::Name<'_>> {
    #[cfg(unix)]
    {
        endpoint.to_fs_name::<interprocess::local_socket::GenericFilePath>()
    }
    #[cfg(windows)]
    {
        endpoint.to_ns_name::<interprocess::local_socket::GenericNamespaced>()
    }
}

fn check_peer(stream: &Stream) -> io::Result<()> {
    #[cfg(unix)]
    if stream.peer_creds()?.euid() != Some(unsafe { libc::geteuid() }) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

impl LocalEndpoint {
    pub fn start(app: Arc<HandyApplication>, directory: &Path) -> Result<Self, String> {
        Self::start_with_agent_quit(app, directory, None)
    }

    pub(crate) fn start_with_agent_quit(
        app: Arc<HandyApplication>,
        directory: &Path,
        agent_quit: Option<mpsc::Sender<()>>,
    ) -> Result<Self, String> {
        Self::start_with_desktop_controls(app, directory, agent_quit, None)
    }

    pub(crate) fn start_with_desktop_controls(
        app: Arc<HandyApplication>,
        directory: &Path,
        agent_quit: Option<mpsc::Sender<()>>,
        activate: Option<mpsc::Sender<()>>,
    ) -> Result<Self, String> {
        let directory = directory.join("ipc");
        private_directory(&directory)?;
        let connection_file = directory.join("connection.json");
        let preferences_file = PreferencesFile::new(&directory);
        let (preferences, mut startup_warning) = match preferences_file.load() {
            Ok(preferences) => (preferences, None),
            Err(warning) => (AccessPreferences::default(), Some(warning)),
        };
        let old_credential_removed = remove_credential(&connection_file);
        if let Err(warning) = &old_credential_removed {
            startup_warning.get_or_insert_with(|| {
                let retry = if preferences.enabled {
                    " A successful enable will restore the saved access levels."
                } else {
                    ""
                };
                format!("{warning}. Local automation was left off.{retry}")
            });
        }
        #[cfg(unix)]
        let (endpoint, socket_directory) = unix_endpoint(&directory)?;
        #[cfg(windows)]
        let endpoint = format!("handy-{}", Uuid::new_v4());
        #[cfg(unix)]
        if Path::new(&endpoint).exists() {
            use std::os::unix::fs::FileTypeExt;
            if !fs::symlink_metadata(&endpoint)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_socket()
            {
                return Err("IPC path is occupied by a non-socket file".into());
            }
            fs::remove_file(&endpoint).map_err(|error| error.to_string())?;
        }
        let options =
            ListenerOptions::new().name(socket_name(&endpoint).map_err(|error| error.to_string())?);
        #[cfg(windows)]
        let options = {
            use interprocess::os::windows::{
                local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
            };
            let sddl = widestring::U16CString::from_str("D:P(D;;GA;;;NU)(A;;GA;;;OW)").unwrap();
            options.security_descriptor(
                SecurityDescriptor::deserialize(&sddl).map_err(|error| error.to_string())?,
            )
        };
        let listener = options.create_tokio().map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The owner-only directory protects the socket from bind until chmod.
            // macOS cannot set the mode on an unbound socket descriptor.
            fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600))
                .map_err(|error| error.to_string())?;
        }
        let session_id = app.changes.session_id.clone();
        // The saved choice may enable access, but only a newly issued token works.
        let token = if preferences.enabled && old_credential_removed.is_ok() {
            match publish_credential(&connection_file, &endpoint, &session_id) {
                Ok(token) => Some(token),
                Err(warning) => {
                    startup_warning.get_or_insert_with(|| {
                        format!("{warning}. Local automation was left off. A successful enable will restore the saved access levels.")
                    });
                    None
                }
            }
        } else {
            None
        };
        let (activation, publication) = match activate
            .map(|sender| launcher_activation::Activation::publish(&directory, &endpoint, sender))
        {
            Some(Ok((activation, publication))) => (Some(activation), Some(publication)),
            Some(Err(warning)) => {
                startup_warning.get_or_insert(warning);
                (None, None)
            }
            None => (None, None),
        };
        let owner = app.clone();
        let access = Access(
            Arc::new(Mutex::new(AutomationAccess { token, preferences })),
            AgentQuit(agent_quit),
        );
        let server_access = access.clone();
        let pending_handshakes = Arc::new(Semaphore::new(32));
        let mcp_connections = Arc::new(Semaphore::new(32));
        let task = tokio::spawn(async move {
            loop {
                let Ok(stream) = listener.accept().await else {
                    break;
                };
                let Ok(handshake) = pending_handshakes.clone().try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let app = app.clone();
                let access = server_access.clone();
                let activation = activation.clone();
                let mcp_connections = mcp_connections.clone();
                tokio::spawn(async move {
                    let _ = serve_connection(
                        stream,
                        app,
                        access,
                        activation,
                        handshake,
                        mcp_connections,
                    )
                    .await;
                });
            }
        });
        Ok(Self {
            access,
            connection_file,
            preferences_file,
            startup_warning,
            endpoint,
            session_id,
            task,
            _activation: publication,
            _owner: owner,
            #[cfg(unix)]
            _socket_directory: socket_directory,
        })
    }

    fn status_for(&self, access: &AutomationAccess) -> ConnectionStatus {
        let enabled = access.token.is_some();
        ConnectionStatus {
            enabled,
            definition_edits_enabled: enabled && access.permits_definition_edits(),
            full_agent_control_enabled: enabled && access.preferences.full_agent_control,
            connection_file: self.connection_file.display().to_string(),
        }
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status_for(&self.access.0.lock().unwrap())
    }

    pub fn startup_warning(&self) -> Option<&str> {
        self.startup_warning.as_deref()
    }

    pub fn set_definition_edits(&self, enabled: bool) -> Result<ConnectionStatus, String> {
        self.set_tier(
            enabled,
            "Enable local automation before allowing definition edits",
            |preferences| preferences.definition_edits = enabled,
        )
    }

    pub fn set_full_agent_control(&self, enabled: bool) -> Result<ConnectionStatus, String> {
        self.set_tier(
            enabled,
            "Enable local automation before allowing full agent control",
            |preferences| preferences.full_agent_control = enabled,
        )
    }

    fn set_tier(
        &self,
        enabled: bool,
        unavailable: &str,
        update: impl FnOnce(&mut AccessPreferences),
    ) -> Result<ConnectionStatus, String> {
        let mut access = self.access.0.lock().unwrap();
        if enabled && access.token.is_none() {
            return Err(unavailable.into());
        }
        let mut next = access.preferences;
        update(&mut next);
        if next != access.preferences {
            self.persist_preferences(&mut access, next)?;
        }
        Ok(self.status_for(&access))
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<ConnectionStatus, String> {
        let mut access = self.access.0.lock().unwrap();
        access.token = None;
        let removed = remove_credential(&self.connection_file);
        if !enabled {
            access.preferences = AccessPreferences::default();
            self.preferences_file
                .save(&access.preferences)
                .or_else(|_| self.preferences_file.clear())
                .map_err(|_| preference_storage_failure(false))?;
            removed?;
            return Ok(self.status_for(&access));
        }
        removed?;
        // Publish the file first with no accepted token. The access lock keeps
        // any connecting client behind the owner's consent transaction.
        let token = publish_credential(&self.connection_file, &self.endpoint, &self.session_id)?;
        if !access.preferences.enabled {
            self.persist_preferences(
                &mut access,
                AccessPreferences {
                    enabled: true,
                    ..AccessPreferences::default()
                },
            )?;
        }
        access.token = Some(token);
        Ok(self.status_for(&access))
    }

    pub fn revoke_for_shutdown(&self) -> Result<ConnectionStatus, String> {
        let mut access = self.access.0.lock().unwrap();
        access.token = None;
        remove_credential(&self.connection_file)?;
        Ok(self.status_for(&access))
    }

    fn persist_preferences(
        &self,
        access: &mut AutomationAccess,
        next: AccessPreferences,
    ) -> Result<(), String> {
        if self.preferences_file.save(&next).is_err() {
            // A replace might have happened before sync failed. Do not keep
            // either an uncertain policy or an accepted session.
            *access = AutomationAccess::default();
            let cleared = self.preferences_file.clear().is_ok();
            let _ = remove_credential(&self.connection_file);
            return Err(preference_storage_failure(cleared));
        }
        access.preferences = next;
        Ok(())
    }
}

fn preference_storage_failure(cleared: bool) -> String {
    if cleared {
        "Could not save automation settings. Local automation is disabled.".into()
    } else {
        "Local automation is revoked for this session, but the saved settings could not be cleared. Restore profile write access and disable automation before restarting.".into()
    }
}

fn remove_credential(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Could not remove MCP credentials".into()),
    }
}

fn publish_credential(path: &Path, endpoint: &str, session_id: &str) -> Result<String, String> {
    if !path.parent().is_some_and(trusted_directory) {
        return Err("Automation settings directory is not private".into());
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let connection = Connection {
        endpoint: endpoint.into(),
        token: token.clone(),
        runtime_session_id: session_id.into(),
    };
    if crate::store::replace_private_json_unique(path, &connection).is_err() {
        let _ = remove_credential(path);
        return Err("Could not publish MCP credentials".into());
    }
    Ok(token)
}

impl Drop for LocalEndpoint {
    fn drop(&mut self) {
        *self.access.0.lock().unwrap() = AutomationAccess::default();
        self.task.abort();
        let _ = fs::remove_file(&self.connection_file);
    }
}

async fn serve_connection(
    stream: Stream,
    app: Arc<HandyApplication>,
    access: Access,
    activation: Option<launcher_activation::Activation>,
    handshake: OwnedSemaphorePermit,
    mcp_connections: Arc<Semaphore>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    check_peer(&stream)?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut token = Vec::new();
    timeout(
        Duration::from_secs(5),
        (&mut reader).take(1025).read_until(b'\n', &mut token),
    )
    .await??;
    if token.len() > 1024 || token.last() != Some(&b'\n') {
        return Err("Invalid IPC authentication".into());
    }
    let token = String::from_utf8(token)?.trim_end().to_owned();
    if token.starts_with(launcher_activation::PREFIX) {
        let reply = if activation.is_some_and(|activation| activation.request_window(&token)) {
            launcher_activation::ACK
        } else {
            b"DENIED\n"
        };
        writer.write_all(reply).await?;
        writer.flush().await?;
        return Ok(());
    }
    if !access.authorized(&token) {
        writer.write_all(b"DENIED\n").await?;
        return Err("MCP access denied".into());
    }
    let _connection = mcp_connections.try_acquire_owned()?;
    drop(handshake);
    writer.write_all(b"OK\n").await?;
    writer.flush().await?;
    let handler = HandyMcp {
        app,
        actor: Actor::agent(),
        access: access.clone(),
        generation: token.clone(),
    };
    let transport = AsyncRwTransport::new(reader, writer).with_max_line_length(1024 * 1024);
    let service = timeout(Duration::from_secs(10), handler.serve(transport)).await??;
    let cancellation = service.cancellation_token();
    tokio::select! {
        result = service.waiting() => { result?; }
        _ = async {
            while access.authorized(&token) { tokio::time::sleep(Duration::from_millis(250)).await; }
        } => { cancellation.cancel(); }
    }
    Ok(())
}

/// Opens only an existing endpoint. There is deliberately no application/runtime constructor here.
pub async fn connect(
    path: &Path,
) -> Result<
    (
        BufReader<tokio::io::ReadHalf<Stream>>,
        tokio::io::WriteHalf<Stream>,
    ),
    String,
> {
    let unavailable = || {
        "HANDY_UNAVAILABLE: open Handy and enable MCP access in the desktop application".to_owned()
    };
    let bytes = fs::read(path).map_err(|_| unavailable())?;
    let connection: Connection = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let stream = timeout(
        Duration::from_secs(3),
        Stream::connect(socket_name(&connection.endpoint).map_err(|_| unavailable())?),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    check_peer(&stream).map_err(|_| "MCP_ACCESS_DENIED: endpoint belongs to another user")?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    writer
        .write_all(format!("{}\n", connection.token).as_bytes())
        .await
        .map_err(|_| unavailable())?;
    writer.flush().await.map_err(|_| unavailable())?;
    let mut response = Vec::new();
    timeout(
        Duration::from_secs(3),
        (&mut reader).take(128).read_until(b'\n', &mut response),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    if response != b"OK\n" {
        return Err("MCP_ACCESS_DENIED: enable or rotate MCP access in Handy".into());
    }
    Ok((reader, writer))
}

pub async fn bridge(connection: PathBuf) -> Result<(), String> {
    let (mut reader, mut writer) = connect(&connection).await?;
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    tokio::select! {
        result = tokio::io::copy(&mut stdin, &mut writer) => { result.map_err(|_| "MCP input forwarding failed")?; }
        result = tokio::io::copy(&mut reader, &mut stdout) => {
            result.map_err(|_| "HANDY_UNAVAILABLE: desktop connection was lost; reconnect and read a fresh snapshot")?;
            return Err("HANDY_UNAVAILABLE: Handy closed the MCP connection; reconnect and read a fresh snapshot".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_token(status: ConnectionStatus) -> String {
        let bytes = fs::read(status.connection_file).unwrap();
        serde_json::from_slice::<Connection>(&bytes).unwrap().token
    }

    #[tokio::test]
    async fn explicit_full_agent_control_survives_rotation_but_not_revocation() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let endpoint = LocalEndpoint::start(app.clone(), &directory).unwrap();
        let access = endpoint.access.clone();
        assert!(endpoint.set_full_agent_control(true).is_err());
        let first = live_token(endpoint.set_enabled(true).unwrap());
        assert_eq!(
            access.require_full_agent_control(&first).unwrap_err().code,
            "FULL_AGENT_CONTROL_DISABLED"
        );

        let granted = endpoint.set_full_agent_control(true).unwrap();
        assert!(granted.full_agent_control_enabled && granted.definition_edits_enabled);
        assert_eq!(
            access.with_full_agent_control(&first, || Ok(42)).unwrap(),
            42
        );
        assert!(access.with_definition_edits(&first, || Ok(())).is_ok());
        endpoint.set_definition_edits(false).unwrap();
        assert!(access.with_definition_edits(&first, || Ok(())).is_ok());

        let revoked = endpoint.set_full_agent_control(false).unwrap();
        assert!(!revoked.full_agent_control_enabled && !revoked.definition_edits_enabled);
        assert_eq!(
            access
                .with_full_agent_control(&first, || -> Result<(), _> {
                    panic!("a revoked action must not run")
                })
                .unwrap_err()
                .code,
            "FULL_AGENT_CONTROL_DISABLED"
        );
        assert!(access.authorized(&first));

        endpoint.set_full_agent_control(true).unwrap();
        let rotated = endpoint.set_enabled(true).unwrap();
        assert!(rotated.full_agent_control_enabled && rotated.definition_edits_enabled);
        let second = live_token(rotated);
        assert_eq!(
            access.require_full_agent_control(&first).unwrap_err().code,
            "ACCESS_REVOKED"
        );
        assert!(access.require_full_agent_control(&second).is_ok());

        endpoint.set_definition_edits(true).unwrap();
        endpoint.set_full_agent_control(true).unwrap();
        let narrowed = endpoint.set_full_agent_control(false).unwrap();
        assert!(!narrowed.full_agent_control_enabled && narrowed.definition_edits_enabled);
        assert!(access.with_definition_edits(&second, || Ok(())).is_ok());
        endpoint.set_full_agent_control(true).unwrap();
        let disabled = endpoint.set_enabled(false).unwrap();
        assert!(!disabled.enabled && !disabled.full_agent_control_enabled);
        assert!(!disabled.definition_edits_enabled);
        assert_eq!(
            access.require_full_agent_control(&second).unwrap_err().code,
            "ACCESS_REVOKED"
        );

        let before_restart = live_token(endpoint.set_enabled(true).unwrap());
        endpoint.set_full_agent_control(true).unwrap();
        let stopped = endpoint.revoke_for_shutdown().unwrap();
        assert!(!stopped.enabled && !stopped.full_agent_control_enabled);
        assert!(!Path::new(&stopped.connection_file).exists());
        assert_eq!(
            access
                .require_full_agent_control(&before_restart)
                .unwrap_err()
                .code,
            "ACCESS_REVOKED"
        );
        drop(endpoint);
        assert_eq!(
            access
                .require_full_agent_control(&before_restart)
                .unwrap_err()
                .code,
            "ACCESS_REVOKED"
        );
        crate::core_tests::shutdown_owner(app, &directory).await;
        let reopened = HandyApplication::open(directory.clone()).unwrap();
        let endpoint = LocalEndpoint::start(reopened.clone(), &directory).unwrap();
        let status = endpoint.status();
        assert!(status.enabled && status.full_agent_control_enabled);
        assert!(status.definition_edits_enabled);
        assert!(endpoint
            .access
            .require_full_agent_control(&live_token(status))
            .is_ok());
        let narrowed = endpoint.set_full_agent_control(false).unwrap();
        assert!(narrowed.enabled && !narrowed.definition_edits_enabled);
        let disabled = endpoint.set_enabled(false).unwrap();
        assert!(!disabled.enabled && !disabled.full_agent_control_enabled);
        drop(endpoint);
        crate::core_tests::shutdown_owner(reopened, &directory).await;
        let reopened = HandyApplication::open(directory.clone()).unwrap();
        let endpoint = LocalEndpoint::start(reopened.clone(), &directory).unwrap();
        let status = endpoint.status();
        assert!(
            !status.enabled
                && !status.definition_edits_enabled
                && !status.full_agent_control_enabled
        );
        assert!(!Path::new(&status.connection_file).exists());
        drop(endpoint);
        crate::core_tests::close_profile(reopened, &directory).await;
    }
}
