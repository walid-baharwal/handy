//! Typed local Docker settings. Every backend observation is scoped to an approved local engine.
use super::docker_images::LocalDockerImages;
use crate::instance::InstanceKey;
use crate::lab_isolation::lab_records::valid_lab_id;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const LAB_LABEL: &str = "io.handy.volume.lab";
const SERVICE_LABEL: &str = "io.handy.volume.service";
const OWNER_LABEL: &str = "io.handy.volume.owner";
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DockerSettingsError {
    InvalidSettings,
    GatewayUnsupported,
    GatewayUnreachable,
    PortUnavailable,
    FileChanged,
    UnexpectedMounts,
    UnapprovedMountsRetained,
    VolumeUnverified,
    VolumeOccupied,
    BackendUnavailable,
    Unconfirmed { identity: Option<VolumeIdentity> },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoopbackGateway {
    pub host_port: u16,
    pub container_port: u16,
}

impl LoopbackGateway {
    pub(crate) fn publish_argument(self) -> String {
        format!("127.0.0.1:{}:{}/tcp", self.host_port, self.container_port)
    }

    pub(crate) fn binding_key(self) -> String {
        format!("{}/tcp", self.container_port)
    }

    pub(crate) fn check_available(self) -> Result<(), DockerSettingsError> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, self.host_port))
            .map(|_| ())
            .map_err(|_| DockerSettingsError::PortUnavailable)
    }

    pub(crate) async fn verify_reachable(self) -> Result<(), DockerSettingsError> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let attempt = tokio::time::timeout_at(
                deadline,
                tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, self.host_port)),
            )
            .await;
            if matches!(attempt, Ok(Ok(_))) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(DockerSettingsError::GatewayUnreachable);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeIdentity {
    pub daemon_id: String,
    pub name: String,
    pub lab_id: String,
    pub service_id: String,
    pub owner_token: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeIntent {
    lab_id: String,
    service_id: String,
    owner_token: String,
    name: String,
}

impl VolumeIntent {
    pub fn new(
        lab_id: &str,
        service_id: &str,
        owner_token: &str,
    ) -> Result<Self, DockerSettingsError> {
        let owner =
            Uuid::parse_str(owner_token).map_err(|_| DockerSettingsError::InvalidSettings)?;
        if !valid_lab_id(lab_id)
            || service_id.is_empty()
            || service_id.len() > 128
            || !service_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            || owner.is_nil()
        {
            return Err(DockerSettingsError::InvalidSettings);
        }
        Ok(Self {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
            owner_token: owner.to_string(),
            name: format!("handy-volume-{}", owner.simple()),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeClaim(VolumeIdentity);

impl VolumeClaim {
    pub fn identity(&self) -> &VolumeIdentity {
        &self.0
    }

    pub(super) fn matches_instance(&self, instance: &str) -> bool {
        InstanceKey::new(&self.0.lab_id, &self.0.service_id).encoded() == instance
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeMount {
    pub claim: VolumeClaim,
    pub target: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadOnlyFile {
    root: PathBuf,
    original: PathBuf,
    source: PathBuf,
    target: String,
    fingerprint: [u8; 32],
    #[cfg(unix)]
    identity: (u64, u64),
}

impl ReadOnlyFile {
    pub fn approve(root: &Path, source: &Path, target: &str) -> Result<Self, DockerSettingsError> {
        if !root.is_absolute() || !source.is_absolute() || !valid_mount_target(target) {
            return Err(DockerSettingsError::InvalidSettings);
        }
        let canonical_root = root
            .canonicalize()
            .map_err(|_| DockerSettingsError::FileChanged)?;
        if canonical_root != root || !canonical_root.is_dir() {
            return Err(DockerSettingsError::FileChanged);
        }
        let canonical = source
            .canonicalize()
            .map_err(|_| DockerSettingsError::FileChanged)?;
        if !canonical.starts_with(&canonical_root) || !safe_mount_source(&canonical) {
            return Err(DockerSettingsError::FileChanged);
        }
        let (fingerprint, metadata) = fingerprint_file(&canonical)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(not(unix))]
        let _ = metadata;
        Ok(Self {
            root: canonical_root,
            original: source.into(),
            source: canonical,
            target: target.into(),
            fingerprint,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
        })
    }

    pub fn revalidate(&self) -> Result<(), DockerSettingsError> {
        let current = Self::approve(&self.root, &self.original, &self.target)?;
        if *self == current {
            Ok(())
        } else {
            Err(DockerSettingsError::FileChanged)
        }
    }

    pub(crate) fn source(&self) -> &Path {
        &self.source
    }

    pub(crate) fn target(&self) -> &str {
        &self.target
    }
}

fn fingerprint_file(path: &Path) -> Result<([u8; 32], std::fs::Metadata), DockerSettingsError> {
    if !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(DockerSettingsError::FileChanged);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| DockerSettingsError::FileChanged)?;
    let metadata = file
        .metadata()
        .map_err(|_| DockerSettingsError::FileChanged)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(DockerSettingsError::FileChanged);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DockerSettingsError::FileChanged)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(DockerSettingsError::FileChanged);
    }
    Ok((Sha256::digest(&bytes).into(), metadata))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DockerLocalSettings {
    pub gateway: Option<LoopbackGateway>,
    pub volumes: Vec<VolumeMount>,
    pub files: Vec<ReadOnlyFile>,
    pub environment: BTreeMap<String, String>,
}

impl DockerLocalSettings {
    pub(crate) fn validate(&self) -> Result<(), DockerSettingsError> {
        if self
            .gateway
            .is_some_and(|rule| rule.host_port == 0 || rule.container_port == 0)
            || self.volumes.len() > 8
            || self.files.len() > 32
            || self.environment.len() > 64
            || self.environment.iter().any(|(key, value)| {
                !valid_env_key(key)
                    || crate::security::looks_sensitive_key(key)
                    || value.len() > 4096
                    || value.chars().any(char::is_control)
                    || crate::security::Environment::from_values(BTreeMap::new()).redact(value)
                        != *value
            })
        {
            return Err(DockerSettingsError::InvalidSettings);
        }
        let mut names = BTreeSet::new();
        if self
            .volumes
            .iter()
            .any(|volume| !names.insert(volume.claim.identity().name.as_str()))
        {
            return Err(DockerSettingsError::InvalidSettings);
        }
        validate_targets(self.targets())
    }

    pub(crate) fn targets(&self) -> impl Iterator<Item = &str> {
        self.volumes
            .iter()
            .map(|volume| volume.target.as_str())
            .chain(self.files.iter().map(ReadOnlyFile::target))
    }
}

pub(crate) fn valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_uppercase()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(crate) fn safe_mount_source(source: &Path) -> bool {
    source.to_str().is_some_and(|path| {
        path.len() <= 2048
            && path
                .chars()
                .all(|c| c != ',' && c != '"' && !c.is_control())
    })
}

pub(crate) fn validate_targets<'a>(
    targets: impl Iterator<Item = &'a str>,
) -> Result<(), DockerSettingsError> {
    let mut seen = Vec::<&str>::new();
    for target in targets {
        if !valid_mount_target(target)
            || seen
                .iter()
                .any(|other| ancestor(target, other) || ancestor(other, target))
        {
            return Err(DockerSettingsError::InvalidSettings);
        }
        seen.push(target);
    }
    Ok(())
}

fn ancestor(parent: &str, child: &str) -> bool {
    parent == child
        || child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn valid_mount_target(target: &str) -> bool {
    target.len() <= 512
        && target.strip_prefix('/').is_some_and(|path| {
            path.split('/').all(|part| {
                !part.is_empty()
                    && !matches!(part, "." | "..")
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            })
        })
        && ![
            "/dev",
            "/proc",
            "/sys",
            "/etc/hosts",
            "/etc/hostname",
            "/etc/resolv.conf",
            "/var/run/docker.sock",
        ]
        .into_iter()
        .any(|reserved| ancestor(reserved, target) || ancestor(target, reserved))
}

pub async fn create_volume(
    docker: &LocalDockerImages,
    intent: &VolumeIntent,
) -> Result<VolumeClaim, DockerSettingsError> {
    let daemon = docker
        .daemon_id()
        .await
        .map_err(|_| DockerSettingsError::BackendUnavailable)?;
    let filter = format!("name={}", intent.name());
    let listed = docker
        .run(&["volume", "ls", "--filter", &filter, "--format", "{{.Name}}"])
        .await
        .map_err(|_| DockerSettingsError::BackendUnavailable)?;
    // Docker reports an existing same-name local volume as success. Refuse any
    // preexisting result instead of treating creation as a name lookup.
    if !listed.iter().all(u8::is_ascii_whitespace) {
        return Err(DockerSettingsError::VolumeUnverified);
    }
    let lab = format!("{LAB_LABEL}={}", intent.lab_id);
    let service = format!("{SERVICE_LABEL}={}", intent.service_id);
    let owner = format!("{OWNER_LABEL}={}", intent.owner_token);
    let output = docker
        .run(&[
            "volume",
            "create",
            "--driver",
            "local",
            "--label",
            &lab,
            "--label",
            &service,
            "--label",
            &owner,
            "--",
            intent.name(),
        ])
        .await
        .map_err(|_| DockerSettingsError::Unconfirmed { identity: None })?;
    if std::str::from_utf8(&output).ok().map(str::trim) != Some(intent.name()) {
        return Err(DockerSettingsError::Unconfirmed { identity: None });
    }
    let view = inspect_volume(docker, intent.name())
        .await
        .map_err(|_| DockerSettingsError::Unconfirmed { identity: None })?;
    let identity = VolumeIdentity {
        daemon_id: daemon,
        name: intent.name.clone(),
        lab_id: intent.lab_id.clone(),
        service_id: intent.service_id.clone(),
        owner_token: intent.owner_token.clone(),
        created_at: view.created_at.clone(),
    };
    if !view.matches(&identity) {
        return Err(DockerSettingsError::Unconfirmed { identity: None });
    }
    if docker.daemon_id().await.as_deref() != Ok(identity.daemon_id.as_str()) {
        return Err(DockerSettingsError::Unconfirmed {
            identity: Some(identity),
        });
    }
    Ok(VolumeClaim(identity))
}

pub async fn verify_volume(
    docker: &LocalDockerImages,
    identity: &VolumeIdentity,
) -> Result<VolumeClaim, DockerSettingsError> {
    let intent = VolumeIntent::new(
        &identity.lab_id,
        &identity.service_id,
        &identity.owner_token,
    )?;
    if identity.name != intent.name
        || identity.owner_token != intent.owner_token
        || docker.daemon_id().await.as_deref() != Ok(identity.daemon_id.as_str())
    {
        return Err(DockerSettingsError::VolumeUnverified);
    }
    if !inspect_volume(docker, &identity.name)
        .await?
        .matches(identity)
    {
        return Err(DockerSettingsError::VolumeUnverified);
    }
    Ok(VolumeClaim(identity.clone()))
}

pub async fn verify_volume_writers(
    docker: &LocalDockerImages,
    claim: &VolumeClaim,
    previous_container_id: Option<&str>,
) -> Result<(), DockerSettingsError> {
    if previous_container_id.is_some_and(|id| !container_id(id)) {
        return Err(DockerSettingsError::VolumeUnverified);
    }
    verify_volume(docker, claim.identity()).await?;
    let filter = format!("volume={}", claim.identity().name);
    let output = docker
        .run(&[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{.ID}}",
        ])
        .await
        .map_err(|_| DockerSettingsError::BackendUnavailable)?;
    let output = std::str::from_utf8(&output).map_err(|_| DockerSettingsError::VolumeUnverified)?;
    if output
        .lines()
        .any(|line| !container_id(line) || Some(line) != previous_container_id)
    {
        return Err(DockerSettingsError::VolumeOccupied);
    }
    Ok(())
}

fn container_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeView {
    name: String,
    driver: String,
    scope: String,
    labels: BTreeMap<String, String>,
    options: Option<BTreeMap<String, String>>,
    created_at: String,
}

impl VolumeView {
    fn matches(&self, identity: &VolumeIdentity) -> bool {
        self.name == identity.name
            && self.driver == "local"
            && self.scope == "local"
            && self.options.as_ref().is_none_or(BTreeMap::is_empty)
            && self.created_at == identity.created_at
            && chrono::DateTime::parse_from_rfc3339(&self.created_at).is_ok()
            && self.labels.get(OWNER_LABEL) == Some(&identity.owner_token)
            && self.labels.get(LAB_LABEL) == Some(&identity.lab_id)
            && self.labels.get(SERVICE_LABEL) == Some(&identity.service_id)
    }
}

async fn inspect_volume(
    docker: &LocalDockerImages,
    name: &str,
) -> Result<VolumeView, DockerSettingsError> {
    let output = docker
        .run(&["volume", "inspect", "--", name])
        .await
        .map_err(|_| DockerSettingsError::VolumeUnverified)?;
    let [volume]: [VolumeView; 1] =
        serde_json::from_slice(&output).map_err(|_| DockerSettingsError::VolumeUnverified)?;
    Ok(volume)
}

pub(crate) async fn supports_loopback_publish(
    docker: &LocalDockerImages,
) -> Result<(), DockerSettingsError> {
    // Older versions can expose a loopback publish to hosts on the same L2 network.
    let output = docker
        .run(&["version", "--format", "{{.Server.Version}}"])
        .await
        .map_err(|_| DockerSettingsError::GatewayUnsupported)?;
    let output =
        std::str::from_utf8(&output).map_err(|_| DockerSettingsError::GatewayUnsupported)?;
    let major = output
        .trim()
        .trim_start_matches('v')
        .split_once('.')
        .and_then(|(major, _)| major.parse::<u32>().ok());
    if major.is_some_and(|major| major >= 28) {
        Ok(())
    } else {
        Err(DockerSettingsError::GatewayUnsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_overlapping_and_reserved_mount_targets() {
        assert!(validate_targets(["/var/lib/data", "/etc/handy.conf"].into_iter()).is_ok());
        assert!(validate_targets(["/var/lib/data", "/var/lib/data/db"].into_iter()).is_err());
        for target in [
            "/",
            "/data/../etc",
            "/data/one,readonly",
            "/etc",
            "/proc/self",
            "/var/run/docker.sock",
        ] {
            assert!(validate_targets([target].into_iter()).is_err());
        }
    }

    #[test]
    fn file_content_changes_invalidate_approval() {
        let root = std::env::temp_dir().join(format!("handy-mount-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let path = root.join("approved.txt");
        std::fs::write(&path, "original").unwrap();
        let approved = ReadOnlyFile::approve(&root, &path, "/app/approved.txt").unwrap();
        assert!(approved.revalidate().is_ok());
        std::fs::write(&path, "modified").unwrap();
        assert_eq!(approved.revalidate(), Err(DockerSettingsError::FileChanged));
        std::fs::remove_dir_all(root).unwrap();
    }
}
