use super::image_source::{valid_platform, valid_repository, valid_sha256, LocalImage};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const COMMAND_DEADLINE: Duration = Duration::from_secs(5);
const OUTPUT_LIMIT: usize = 1024 * 1024;
const PAGE_LIMIT: usize = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DockerReadError {
    InvalidConfiguration,
    NonlocalContext,
    InvalidImageId,
    InvalidPageSize,
    LaunchFailed,
    CommandFailed,
    Timeout,
    OutputLimit,
    InvalidResponse,
}

/// Only immutable IDs and normalized Docker metadata leave this adapter.
#[derive(Debug, Eq, PartialEq)]
pub struct DockerImage {
    pub image_id: String,
    pub platform: String,
    pub repo_digests: Vec<String>,
}

pub struct SelectorCache<'a> {
    images: &'a [DockerImage],
    repo_digests: Vec<Vec<&'a str>>,
}

impl<'a> SelectorCache<'a> {
    pub fn new(images: &'a [DockerImage]) -> Self {
        let repo_digests = images
            .iter()
            .map(|image| image.repo_digests.iter().map(String::as_str).collect())
            .collect();
        Self {
            images,
            repo_digests,
        }
    }

    pub fn views(&self) -> Vec<LocalImage<'_>> {
        self.images
            .iter()
            .zip(&self.repo_digests)
            .map(|(image, repo_digests)| LocalImage {
                image_id: &image.image_id,
                platform: &image.platform,
                repo_digests,
            })
            .collect()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct DockerImagePage {
    pub images: Vec<DockerImage>,
    pub next_cursor: Option<String>,
}

struct DockerCli {
    executable: PathBuf,
    config: PathBuf,
    deadline: Duration,
}

/// Resolve the configured context once and pin each command to that local
/// socket. A later change to the default context cannot reroute reads.
pub struct LocalDockerImages {
    cli: DockerCli,
    endpoint: String,
    session_id: u64,
}

impl LocalDockerImages {
    pub async fn open(
        executable: PathBuf,
        config: PathBuf,
        context: &str,
    ) -> Result<Self, DockerReadError> {
        Self::open_with_deadline(executable, config, context, COMMAND_DEADLINE).await
    }

    pub(super) async fn open_with_deadline(
        executable: PathBuf,
        config: PathBuf,
        context: &str,
        deadline: Duration,
    ) -> Result<Self, DockerReadError> {
        if !executable.is_absolute()
            || executable.file_name().is_none()
            || !config.is_absolute()
            || !valid_context_name(context)
        {
            return Err(DockerReadError::InvalidConfiguration);
        }
        let cli = DockerCli {
            executable,
            config,
            deadline,
        };
        let output = cli
            .run(
                ["context", "inspect", "--", context]
                    .into_iter()
                    .map(OsString::from),
            )
            .await?;
        let mut result: Vec<ContextInfo> = decode(&output)?;
        if result.len() != 1 {
            return Err(DockerReadError::InvalidResponse);
        }
        let context_info = result.pop().unwrap();
        let endpoint = context_info.endpoints.docker.host;
        if context_info.name != context {
            return Err(DockerReadError::InvalidResponse);
        }
        if !is_local_endpoint(&endpoint) {
            return Err(DockerReadError::NonlocalContext);
        }
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
        Ok(Self {
            cli,
            endpoint,
            session_id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        })
    }

    pub(crate) fn session_id(&self) -> u64 {
        self.session_id
    }

    pub async fn inspect(&self, image_id: &str) -> Result<DockerImage, DockerReadError> {
        if !valid_sha256(image_id) {
            return Err(DockerReadError::InvalidImageId);
        }
        let mut images = self.inspect_ids(&[image_id]).await?;
        images.pop().ok_or(DockerReadError::InvalidResponse)
    }

    pub async fn list(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<DockerImagePage, DockerReadError> {
        if !(1..=PAGE_LIMIT).contains(&limit) {
            return Err(DockerReadError::InvalidPageSize);
        }
        if after.is_some_and(|id| !valid_sha256(id)) {
            return Err(DockerReadError::InvalidImageId);
        }
        let output = self
            .run(&["image", "ls", "--all", "--no-trunc", "--format", "{{.ID}}"])
            .await?;
        let output = std::str::from_utf8(&output).map_err(|_| DockerReadError::InvalidResponse)?;
        let mut identities = BTreeSet::new();
        for image_id in output.lines() {
            if !valid_sha256(image_id) {
                return Err(DockerReadError::InvalidResponse);
            }
            if after.is_none_or(|cursor| image_id > cursor) {
                identities.insert(image_id);
            }
        }
        let more = identities.len() > limit;
        let identities: Vec<_> = identities.into_iter().take(limit).collect();
        let next_cursor = more.then(|| identities.last().unwrap().to_string());
        let images = self.inspect_ids(&identities).await?;
        Ok(DockerImagePage {
            images,
            next_cursor,
        })
    }

    async fn inspect_ids(&self, image_ids: &[&str]) -> Result<Vec<DockerImage>, DockerReadError> {
        if image_ids.is_empty() {
            return Ok(Vec::new());
        }
        let arguments: Vec<_> = ["image", "inspect", "--"]
            .into_iter()
            .chain(image_ids.iter().copied())
            .collect();
        let output = self.run(&arguments).await?;
        let metadata: Vec<ImageInfo> = decode(&output)?;
        if metadata.len() != image_ids.len() {
            return Err(DockerReadError::InvalidResponse);
        }
        let mut by_id = HashMap::new();
        for record in metadata {
            let image = record.into_image()?;
            let key = image.image_id.clone();
            if by_id.insert(key, image).is_some() {
                return Err(DockerReadError::InvalidResponse);
            }
        }
        image_ids
            .iter()
            .map(|id| by_id.remove(*id).ok_or(DockerReadError::InvalidResponse))
            .collect()
    }

    pub(crate) async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, DockerReadError> {
        self.run_with_deadline(arguments, self.cli.deadline).await
    }

    pub(crate) async fn run_with_deadline(
        &self,
        arguments: &[&str],
        deadline: Duration,
    ) -> Result<Vec<u8>, DockerReadError> {
        self.cli
            .run_with_deadline(
                ["--host", self.endpoint.as_str()]
                    .into_iter()
                    .chain(arguments.iter().copied())
                    .map(OsString::from),
                deadline,
            )
            .await
    }

    pub(crate) async fn run_capture_streams(
        &self,
        arguments: &[&str],
    ) -> Result<(Vec<u8>, Vec<u8>), DockerReadError> {
        self.cli
            .capture(
                ["--host", self.endpoint.as_str()]
                    .into_iter()
                    .chain(arguments.iter().copied())
                    .map(OsString::from),
                self.cli.deadline,
                true,
            )
            .await
    }

    /// Private typed-build transport. The caller preflights the archive and
    /// Dockerfile before using this bounded local-engine command.
    pub(crate) async fn build_reviewed_archive(
        &self,
        arguments: Vec<OsString>,
        archive: Vec<u8>,
        private_config: &Path,
    ) -> Result<(), DockerReadError> {
        if !private_config.is_absolute() || !private_config.is_dir() {
            return Err(DockerReadError::InvalidConfiguration);
        }
        let mut command = Command::new(&self.cli.executable);
        command
            .current_dir(
                self.cli
                    .executable
                    .parent()
                    .expect("absolute executable path"),
            )
            .env_clear()
            .env("DOCKER_BUILDKIT", "0")
            // Never inherit the user's Docker proxy defaults or credentials for this build.
            .arg("--config")
            .arg(private_config)
            .args(["--host", &self.endpoint])
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        tokio::time::timeout(Duration::from_secs(300), async {
            let mut child = command.spawn().map_err(|_| DockerReadError::LaunchFailed)?;
            let mut stdin = child.stdin.take().ok_or(DockerReadError::LaunchFailed)?;
            let stdout = child.stdout.take().ok_or(DockerReadError::LaunchFailed)?;
            let stderr = child.stderr.take().ok_or(DockerReadError::LaunchFailed)?;
            // The builder reads its archive through EOF. Move the pipe into this
            // future so it closes before we wait for Docker to finish its output.
            let upload = async move {
                stdin
                    .write_all(&archive)
                    .await
                    .map_err(|_| DockerReadError::CommandFailed)?;
                stdin
                    .shutdown()
                    .await
                    .map_err(|_| DockerReadError::CommandFailed)
            };
            let (_, stdout, stderr) = tokio::try_join!(
                upload,
                read_cli_output(Some(stdout)),
                read_cli_output(Some(stderr)),
            )?;
            if stdout.len() + stderr.len() > OUTPUT_LIMIT {
                return Err(DockerReadError::OutputLimit);
            }
            let status = child
                .wait()
                .await
                .map_err(|_| DockerReadError::CommandFailed)?;
            if status.success() {
                Ok(())
            } else {
                Err(DockerReadError::CommandFailed)
            }
        })
        .await
        .map_err(|_| DockerReadError::Timeout)?
    }

    pub(crate) async fn inspect_reference(
        &self,
        reference: &str,
    ) -> Result<DockerImage, DockerReadError> {
        let output = self.run(&["image", "inspect", "--", reference]).await?;
        let mut records: Vec<ImageInfo> = decode(&output)?;
        if records.len() != 1 {
            return Err(DockerReadError::InvalidResponse);
        }
        records.pop().unwrap().into_image()
    }
}

impl DockerCli {
    async fn run(
        &self,
        arguments: impl IntoIterator<Item = OsString>,
    ) -> Result<Vec<u8>, DockerReadError> {
        self.run_with_deadline(arguments, self.deadline).await
    }

    async fn run_with_deadline(
        &self,
        arguments: impl IntoIterator<Item = OsString>,
        deadline: Duration,
    ) -> Result<Vec<u8>, DockerReadError> {
        self.capture(arguments, deadline, false)
            .await
            .map(|(stdout, _)| stdout)
    }

    async fn capture(
        &self,
        arguments: impl IntoIterator<Item = OsString>,
        deadline: Duration,
        capture_stderr: bool,
    ) -> Result<(Vec<u8>, Vec<u8>), DockerReadError> {
        let mut command = Command::new(&self.executable);
        command
            .current_dir(self.executable.parent().expect("absolute executable path"))
            .env_clear()
            .arg("--config")
            .arg(&self.config)
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(if capture_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        // Keep the child in the timed future so timeout cancels the native
        // process and closes the output pipe, even if a wrapper leaves it open.
        tokio::time::timeout(deadline, async {
            let mut child = command.spawn().map_err(|_| DockerReadError::LaunchFailed)?;
            let stdout = child.stdout.take().ok_or(DockerReadError::LaunchFailed)?;
            let stderr = child.stderr.take();
            let (stdout, stderr) =
                tokio::try_join!(read_cli_output(Some(stdout)), read_cli_output(stderr))?;
            if stdout.len() + stderr.len() > OUTPUT_LIMIT {
                return Err(DockerReadError::OutputLimit);
            }
            let status = child
                .wait()
                .await
                .map_err(|_| DockerReadError::CommandFailed)?;
            if !status.success() {
                return Err(DockerReadError::CommandFailed);
            }
            Ok((stdout, stderr))
        })
        .await
        .map_err(|_| DockerReadError::Timeout)?
    }
}

async fn read_cli_output(
    stream: Option<impl AsyncRead + Unpin>,
) -> Result<Vec<u8>, DockerReadError> {
    let Some(stream) = stream else {
        return Ok(Vec::new());
    };
    let mut stream = stream.take((OUTPUT_LIMIT + 1) as u64);
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| DockerReadError::CommandFailed)?;
    if bytes.len() > OUTPUT_LIMIT {
        return Err(DockerReadError::OutputLimit);
    }
    Ok(bytes)
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, DockerReadError> {
    serde_json::from_slice(bytes).map_err(|_| DockerReadError::InvalidResponse)
}

fn valid_context_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn is_local_endpoint(endpoint: &str) -> bool {
    if let Some(path) = endpoint.strip_prefix("unix://") {
        return path.starts_with('/')
            && !path.starts_with("//")
            && path.len() > 1
            && !path.contains(['?', '#'])
            && !path.chars().any(char::is_control);
    }
    endpoint
        .strip_prefix("npipe:////./pipe/")
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContextInfo {
    name: String,
    endpoints: ContextEndpoints,
}

#[derive(Deserialize)]
struct ContextEndpoints {
    docker: DockerEndpoint,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerEndpoint {
    host: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ImageInfo {
    id: String,
    os: String,
    architecture: String,
    variant: Option<String>,
    repo_digests: Option<Vec<String>>,
}

impl ImageInfo {
    fn into_image(self) -> Result<DockerImage, DockerReadError> {
        let mut platform = format!("{}/{}", self.os, self.architecture);
        if let Some(variant) = self.variant.as_deref().filter(|value| !value.is_empty()) {
            platform.push('/');
            platform.push_str(variant);
        }
        if !valid_sha256(&self.id) || !valid_platform(&platform) {
            return Err(DockerReadError::InvalidResponse);
        }
        let repo_digests: BTreeSet<_> = self
            .repo_digests
            .unwrap_or_default()
            .iter()
            .filter_map(|value| normalize_repo_digest(value))
            .collect();
        Ok(DockerImage {
            image_id: self.id,
            platform,
            repo_digests: repo_digests.into_iter().collect(),
        })
    }
}

fn normalize_repo_digest(reference: &str) -> Option<String> {
    let (repository, digest) = reference.split_once('@')?;
    if !valid_sha256(digest) {
        return None;
    }
    let repository = match repository.split_once('/') {
        None => format!("docker.io/library/{repository}"),
        Some((host, path))
            if matches!(
                host,
                "docker.io" | "index.docker.io" | "registry-1.docker.io"
            ) =>
        {
            if path.contains('/') {
                format!("docker.io/{path}")
            } else {
                format!("docker.io/library/{path}")
            }
        }
        Some((host, _)) if host.contains(['.', ':']) || host == "localhost" => repository.into(),
        Some(_) => format!("docker.io/{repository}"),
    };
    valid_repository(&repository).then(|| format!("{repository}@{digest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_uses_only_explicit_local_socket_protocols() {
        assert!(is_local_endpoint("unix:///tmp/docker.sock"));
        assert!(is_local_endpoint("npipe:////./pipe/docker_engine"));
        assert!(!is_local_endpoint("ssh://fixture@host"));
        assert!(!is_local_endpoint("tcp://127.0.0.1:2375"));
        assert!(!is_local_endpoint("npipe:////remote/pipe/docker_engine"));
        assert!(!is_local_endpoint("unix://remote/docker.sock"));
        assert!(!is_local_endpoint("unix:////network/docker.sock"));
    }

    #[cfg(unix)]
    mod fixtures {
        use super::*;
        use crate::execution_bindings::image_source::{
            resolve_selected, ImageSelection, LaunchImage, Provenance,
        };
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        const FIRST: &str =
            "sha256:1111111111111111111111111111111111111111111111111111111111111111";
        const SECOND: &str =
            "sha256:2222222222222222222222222222222222222222222222222222222222222222";
        const MANIFEST: &str =
            "sha256:3333333333333333333333333333333333333333333333333333333333333333";
        const SOCKET: &str = "unix:///tmp/handy-fixture-fake-docker.sock";

        struct Fixture {
            directory: PathBuf,
            executable: PathBuf,
        }

        impl Fixture {
            fn new(endpoint: &str, socket_commands: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let directory = std::env::temp_dir().join(format!(
                    "handy-fake-docker-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir(&directory).unwrap();
                let executable = directory.join("docker-fixture");
                let context = serde_json::json!([{"Name":"fixture","Endpoints":{"docker":{"Host":endpoint}}}]);
                let source = format!(
                    "#!/bin/sh\n[ \"$1\" = --config ] || exit 75\nshift 2\n\
                    if [ \"$*\" = 'context inspect -- fixture' ]; then\n\
                    printf '%s\\n' '{context}'\nexit 0\nfi\n\
                    [ \"$1\" = --host ] && [ \"$2\" = '{SOCKET}' ] || exit 76\nshift 2\n{socket_commands}"
                );
                std::fs::write(&executable, source).unwrap();
                std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                Self {
                    directory,
                    executable,
                }
            }

            async fn open(&self) -> Result<LocalDockerImages, DockerReadError> {
                LocalDockerImages::open(self.executable.clone(), self.directory.clone(), "fixture")
                    .await
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }

        #[tokio::test]
        async fn deduplicates_pages_and_resolves_warm_immutable_pin() {
            let first_record = serde_json::json!({"Id": FIRST, "Os":"linux","Architecture":"amd64","RepoDigests":[format!("fixture@{MANIFEST}"), "malformed"]});
            let second_record = serde_json::json!({"Id": SECOND,"Os":"linux","Architecture":"arm64","Variant":"v8","RepoDigests":null});
            let fixture = Fixture::new(SOCKET, &format!(
                "case \"$*\" in\n\
                 'image ls --all --no-trunc --format {{{{.ID}}}}') printf '%s\\n' '{SECOND}' '{FIRST}' '{FIRST}';;\n\
                 'image inspect -- {FIRST}') printf '%s\\n' '[{first_record}]';;\n\
                 'image inspect -- {SECOND}') printf '%s\\n' '[{second_record}]';;\n\
                 *) exit 77;;\nesac"
            ));
            let docker = fixture.open().await.unwrap();
            let first = docker.list(None, 1).await.unwrap();
            assert_eq!(first.next_cursor.as_deref(), Some(FIRST));
            let cache = SelectorCache::new(&first.images);
            let selection = ImageSelection::Published {
                repository: "docker.io/library/fixture",
                digest: MANIFEST,
                platform: "linux/amd64",
                pull_requested: false,
            };
            assert_eq!(
                resolve_selected(selection, &cache.views(), &[]),
                Ok(LaunchImage::LocalId {
                    image_id: FIRST,
                    platform: "linux/amd64",
                    provenance: Provenance::Published
                })
            );
            let second = docker.list(first.next_cursor.as_deref(), 1).await.unwrap();
            assert_eq!(second.next_cursor, None);
            assert_eq!(second.images[0].platform, "linux/arm64/v8");
            assert_eq!(second.images[0], docker.inspect(SECOND).await.unwrap());
        }

        #[tokio::test]
        async fn rejects_remote_context_and_untrusted_arguments() {
            let fixture = Fixture::new("ssh://fixture@host", "exit 77");
            assert!(matches!(
                fixture.open().await,
                Err(DockerReadError::NonlocalContext)
            ));
            assert!(matches!(
                LocalDockerImages::open(
                    fixture.executable.clone(),
                    fixture.directory.clone(),
                    "--help"
                )
                .await,
                Err(DockerReadError::InvalidConfiguration)
            ));
            let fixture = Fixture::new(SOCKET, "exit 77");
            let docker = fixture.open().await.unwrap();
            assert_eq!(
                docker.inspect("fixture:latest").await,
                Err(DockerReadError::InvalidImageId)
            );
            assert_eq!(
                docker.list(Some("--help"), 1).await,
                Err(DockerReadError::InvalidImageId)
            );
        }

        #[tokio::test]
        async fn detects_changed_identity_and_bounds_cli_output_and_duration() {
            let mismatched =
                serde_json::json!([{"Id": SECOND,"Os":"linux","Architecture":"amd64"}]);
            let fixture = Fixture::new(SOCKET, &format!("printf '%s\\n' '{mismatched}'"));
            let docker = fixture.open().await.unwrap();
            assert_eq!(
                docker.inspect(FIRST).await,
                Err(DockerReadError::InvalidResponse)
            );

            let fixture = Fixture::new(
                SOCKET,
                &format!("exec /usr/bin/head -c {} /dev/zero", OUTPUT_LIMIT + 1),
            );
            let docker = fixture.open().await.unwrap();
            assert_eq!(
                docker.inspect(FIRST).await,
                Err(DockerReadError::OutputLimit)
            );

            let fixture = Fixture::new(SOCKET, "PATH=/usr/bin:/bin; export PATH; exec sleep 5");
            let docker = LocalDockerImages::open_with_deadline(
                fixture.executable.clone(),
                fixture.directory.clone(),
                "fixture",
                Duration::from_millis(300),
            )
            .await
            .unwrap();
            assert_eq!(docker.inspect(FIRST).await, Err(DockerReadError::Timeout));
        }
    }
}
