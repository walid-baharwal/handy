use super::docker_images::{DockerReadError, LocalDockerImages};
use super::image_source::{BuildInputs, ExactLocalBuild};
use super::worktree::{Checkout, WorktreeError, WorktreeReader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use uuid::Uuid;

const MAX_ARCHIVE: usize = 64 * 1024 * 1024;
const MAX_DOCKERFILE: usize = 64 * 1024;
const ARCHIVE_DEADLINE: Duration = Duration::from_secs(20);
const APPROVAL_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildNetwork {
    None,
}

/// Arguments are public, reviewed build inputs. Credentials are named separately.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildRecipe {
    pub commit: String,
    pub context: String,
    pub dockerfile: String,
    pub platform: String,
    #[serde(default)]
    pub arguments: BTreeMap<String, String>,
    pub network: BuildNetwork,
    pub memory_bytes: u64,
    pub cpu_count: u32,
    pub use_cache: bool,
    #[serde(default)]
    pub credential_refs: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildReview {
    pub preview_id: String,
    pub recipe: BuildRecipe,
    pub recipe_digest: String,
    pub archive_digest: String,
    pub archive_bytes: usize,
    pub local_base_images: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildArtifact {
    pub image_id: String,
    pub revision: String,
    pub recipe_digest: String,
    pub platform: String,
    pub archive_digest: String,
    pub cache_allowed: bool,
}

impl BuildArtifact {
    pub fn exact_local_build(&self) -> ExactLocalBuild<'_> {
        ExactLocalBuild {
            inputs: BuildInputs {
                revision: &self.revision,
                platform: &self.platform,
                recipe_digest: &self.recipe_digest,
            },
            image_id: &self.image_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalBuildError {
    InvalidRecipe,
    UnsupportedCredentials,
    UnapprovedSource,
    Worktree(WorktreeError),
    SourceChanged,
    ArchiveUnavailable,
    ArchiveTimedOut,
    ArchiveTooLarge,
    InvalidArchive,
    UnsupportedDockerfile,
    ApprovalExpired,
    ApprovalChanged,
    PrivateStorageUnavailable,
    BuildOutcomeUnconfirmed(DockerReadError),
    ImageUnverified,
}

/// Only machine-local approved configuration may construct this value.
pub struct ApprovedBuildSource {
    root: PathBuf,
    git: PathBuf,
    scratch_root: PathBuf,
}

impl ApprovedBuildSource {
    pub fn new(
        root: PathBuf,
        git: PathBuf,
        scratch_root: PathBuf,
    ) -> Result<Self, LocalBuildError> {
        if !root.is_absolute() || !git.is_absolute() || !scratch_root.is_absolute() {
            return Err(LocalBuildError::UnapprovedSource);
        }
        let root = approved_directory(&root)?;
        let scratch_root = approved_directory(&scratch_root)?;
        let git = git
            .canonicalize()
            .map_err(|_| LocalBuildError::UnapprovedSource)?;
        if !git.is_file() || scratch_root.starts_with(&root) || root.starts_with(&scratch_root) {
            return Err(LocalBuildError::UnapprovedSource);
        }
        Ok(Self {
            root,
            git,
            scratch_root,
        })
    }

    fn ensure_identity(&self) -> Result<(), LocalBuildError> {
        if approved_directory(&self.root)? != self.root
            || approved_directory(&self.scratch_root)? != self.scratch_root
            || self.git.canonicalize().ok().as_ref() != Some(&self.git)
        {
            return Err(LocalBuildError::SourceChanged);
        }
        Ok(())
    }
}

/// The app retains this privately under the preview ID. No paths or archive are
/// exposed by the public review, and a preview confers no build authority.
pub struct BuildPreview {
    review: BuildReview,
    source_root: PathBuf,
    git: PathBuf,
    scratch_root: PathBuf,
    docker_session: u64,
    config_revision: u64,
    expires: tokio::time::Instant,
}

pub struct ApprovedBuild(BuildPreview);

impl BuildPreview {
    pub fn review(&self) -> &BuildReview {
        &self.review
    }

    /// Call strictly behind the app's explicit build permission. Keeping the
    /// token on the backend binds approval to the exact reviewed inputs.
    pub fn approve(
        self,
        preview_id: &str,
        reviewed_recipe_digest: &str,
        config_revision: u64,
    ) -> Result<ApprovedBuild, LocalBuildError> {
        if self.expires <= tokio::time::Instant::now() {
            return Err(LocalBuildError::ApprovalExpired);
        }
        if self.review.preview_id != preview_id
            || self.review.recipe_digest != reviewed_recipe_digest
            || self.config_revision != config_revision
        {
            return Err(LocalBuildError::ApprovalChanged);
        }
        Ok(ApprovedBuild(self))
    }
}

pub async fn preview(
    source: &ApprovedBuildSource,
    docker: &LocalDockerImages,
    recipe: BuildRecipe,
    config_revision: u64,
) -> Result<BuildPreview, LocalBuildError> {
    validate_recipe(&recipe)?;
    let archive = reviewed_archive(source, &recipe).await?;
    let archive_digest = sha256(&archive);
    let recipe_digest = recipe_identity(&recipe, &archive_digest)?;
    Ok(BuildPreview {
        review: BuildReview {
            preview_id: Uuid::new_v4().to_string(),
            recipe,
            recipe_digest,
            archive_digest,
            archive_bytes: archive.len(),
            local_base_images: Vec::new(),
        },
        source_root: source.root.clone(),
        git: source.git.clone(),
        scratch_root: source.scratch_root.clone(),
        docker_session: docker.session_id(),
        config_revision,
        expires: tokio::time::Instant::now() + APPROVAL_LIFETIME,
    })
}

pub async fn execute(
    source: &ApprovedBuildSource,
    docker: &LocalDockerImages,
    approval: ApprovedBuild,
    current_config_revision: u64,
) -> Result<BuildArtifact, LocalBuildError> {
    let preview = approval.0;
    if preview.expires <= tokio::time::Instant::now() {
        return Err(LocalBuildError::ApprovalExpired);
    }
    if preview.config_revision != current_config_revision
        || preview.docker_session != docker.session_id()
        || preview.source_root != source.root
        || preview.git != source.git
        || preview.scratch_root != source.scratch_root
    {
        return Err(LocalBuildError::ApprovalChanged);
    }
    let review = preview.review;
    let archive = reviewed_archive(source, &review.recipe).await?;
    if sha256(&archive) != review.archive_digest {
        return Err(LocalBuildError::SourceChanged);
    }
    if preview.expires <= tokio::time::Instant::now() {
        return Err(LocalBuildError::ApprovalExpired);
    }
    source.ensure_identity()?;
    let scratch = BuildScratch::create(&source.scratch_root)?;
    let iid_path = scratch.0.join("image-id");
    let recipe = review.recipe;
    let mut args: Vec<OsString> = [
        "image",
        "build",
        "--network=none",
        "--pull=false",
        "--force-rm",
        "--cpu-period=100000",
        "--platform",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.extend([
        recipe.platform.clone().into(),
        format!("--cpu-quota={}", u64::from(recipe.cpu_count) * 100_000).into(),
        format!("--memory={}", recipe.memory_bytes).into(),
        format!("--memory-swap={}", recipe.memory_bytes).into(),
        format!("--no-cache={}", !recipe.use_cache).into(),
        "--file".into(),
        recipe.dockerfile.clone().into(),
        "--iidfile".into(),
        iid_path.clone().into_os_string(),
    ]);
    for (key, value) in &recipe.arguments {
        args.push(format!("--build-arg={key}={value}").into());
    }
    args.push("-".into());

    // No tags, pulls, mounts, secret values, or raw output reach the caller.
    docker
        .build_reviewed_archive(args, archive, &scratch.0)
        .await
        .map_err(LocalBuildError::BuildOutcomeUnconfirmed)?;
    let file = std::fs::File::open(iid_path).map_err(|_| LocalBuildError::ImageUnverified)?;
    let mut id = String::new();
    file.take(256)
        .read_to_string(&mut id)
        .map_err(|_| LocalBuildError::ImageUnverified)?;
    let id = id.trim();
    if !valid_digest(id) {
        return Err(LocalBuildError::ImageUnverified);
    }
    let inspected = docker
        .inspect(id)
        .await
        .map_err(|_| LocalBuildError::ImageUnverified)?;
    if inspected.image_id != id || inspected.platform != recipe.platform {
        return Err(LocalBuildError::ImageUnverified);
    }
    Ok(BuildArtifact {
        image_id: inspected.image_id,
        revision: recipe.commit,
        recipe_digest: review.recipe_digest,
        platform: inspected.platform,
        archive_digest: review.archive_digest,
        cache_allowed: recipe.use_cache,
    })
}

async fn reviewed_archive(
    source: &ApprovedBuildSource,
    recipe: &BuildRecipe,
) -> Result<Vec<u8>, LocalBuildError> {
    source.ensure_identity()?;
    let reader = WorktreeReader::new(source.git.clone()).map_err(LocalBuildError::Worktree)?;
    reader
        .verify_exact_commit(source.root.clone(), &recipe.commit)
        .await
        .map_err(LocalBuildError::Worktree)?;
    let tree = if recipe.context == "." {
        format!("{}^{{tree}}", recipe.commit)
    } else {
        format!("{}:{}", recipe.commit, recipe.context)
    };
    let mut command = Command::new(&source.git);
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(&source.root)
        .args(["archive", "--format=tar", "--mtime=1980-01-01T00:00:00Z"])
        .arg(tree)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(windows_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", windows_root);
    }
    let archive = tokio::time::timeout(ARCHIVE_DEADLINE, async {
        let mut child = command
            .spawn()
            .map_err(|_| LocalBuildError::ArchiveUnavailable)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or(LocalBuildError::ArchiveUnavailable)?
            .take((MAX_ARCHIVE + 1) as u64);
        let mut output = Vec::new();
        stdout
            .read_to_end(&mut output)
            .await
            .map_err(|_| LocalBuildError::ArchiveUnavailable)?;
        if output.len() > MAX_ARCHIVE {
            return Err(LocalBuildError::ArchiveTooLarge);
        }
        if !child
            .wait()
            .await
            .map_err(|_| LocalBuildError::ArchiveUnavailable)?
            .success()
        {
            return Err(LocalBuildError::ArchiveUnavailable);
        }
        Ok(output)
    })
    .await
    .map_err(|_| LocalBuildError::ArchiveTimedOut)??;
    reader
        .verify_exact_commit(source.root.clone(), &recipe.commit)
        .await
        .map_err(LocalBuildError::Worktree)?;
    validate_dockerfile(dockerfile_from_archive(&archive, &recipe.dockerfile)?)?;
    Ok(archive)
}

fn dockerfile_from_archive<'a>(
    archive: &'a [u8],
    wanted: &str,
) -> Result<&'a str, LocalBuildError> {
    let mut remaining = archive;
    let mut paths = BTreeSet::new();
    let mut dockerfile = None;
    while remaining.len() >= 512 {
        let (header, body) = remaining.split_at(512);
        if header.iter().all(|byte| *byte == 0) {
            return if body.len() >= 512 && body.iter().all(|byte| *byte == 0) {
                dockerfile.ok_or(LocalBuildError::InvalidArchive)
            } else {
                Err(LocalBuildError::InvalidArchive)
            };
        }
        if !matches!(header[156], 0 | b'0' | b'5') || &header[257..263] != b"ustar\0" {
            return Err(LocalBuildError::InvalidArchive);
        }
        let name = tar_text(&header[..100])?;
        let prefix = tar_text(&header[345..500])?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let path = path.strip_suffix('/').unwrap_or(&path).to_owned();
        if !relative_path(&path, false) || !paths.insert(path.clone()) {
            return Err(LocalBuildError::InvalidArchive);
        }
        let size = usize::from_str_radix(tar_text(&header[124..136])?.trim(), 8)
            .map_err(|_| LocalBuildError::InvalidArchive)?;
        let padded = size
            .checked_add(511)
            .ok_or(LocalBuildError::InvalidArchive)?
            / 512
            * 512;
        if padded > body.len() {
            return Err(LocalBuildError::InvalidArchive);
        }
        if path == wanted {
            if header[156] == b'5' || size == 0 || size > MAX_DOCKERFILE {
                return Err(LocalBuildError::InvalidArchive);
            }
            dockerfile = Some(
                std::str::from_utf8(&body[..size]).map_err(|_| LocalBuildError::InvalidArchive)?,
            );
        }
        remaining = &body[padded..];
    }
    Err(LocalBuildError::InvalidArchive)
}

fn tar_text(bytes: &[u8]) -> Result<&str, LocalBuildError> {
    let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    std::str::from_utf8(bytes).map_err(|_| LocalBuildError::InvalidArchive)
}

fn validate_dockerfile(dockerfile: &str) -> Result<(), LocalBuildError> {
    let mut aliases = BTreeMap::new();
    let mut stages = 0usize;
    for line in dockerfile
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(comment) = line.strip_prefix('#') {
            let directive = comment.trim_start().to_ascii_lowercase();
            if directive.starts_with("syntax") || directive.starts_with("escape") {
                return Err(LocalBuildError::UnsupportedDockerfile);
            }
            continue;
        }
        // A deliberately bounded grammar keeps every possible base and COPY
        // source visible without a Dockerfile frontend or implicit image pull.
        if line.ends_with('\\') || line.contains(['\r', '\0']) {
            return Err(LocalBuildError::UnsupportedDockerfile);
        }
        let (instruction, rest) = line
            .split_once(char::is_whitespace)
            .ok_or(LocalBuildError::UnsupportedDockerfile)?;
        let rest = rest.trim_start();
        match instruction.to_ascii_uppercase().as_str() {
            "FROM" => {
                let words: Vec<_> = rest.split_whitespace().collect();
                match words.as_slice() {
                    [base] if base.eq_ignore_ascii_case("scratch") => {}
                    [base, alias_keyword, alias]
                        if base.eq_ignore_ascii_case("scratch")
                            && alias_keyword.eq_ignore_ascii_case("AS")
                            && valid_key(alias)
                            && aliases.insert(alias.to_ascii_lowercase(), stages).is_none() => {}
                    _ => return Err(LocalBuildError::UnsupportedDockerfile),
                }
                stages += 1;
            }
            "COPY" if stages > 0 => {
                if let Some(from) = rest.strip_prefix("--from=") {
                    let (source, files) = from
                        .split_once(char::is_whitespace)
                        .ok_or(LocalBuildError::UnsupportedDockerfile)?;
                    // COPY may reference only an earlier stage, never an external image.
                    if !(source
                        .parse::<usize>()
                        .is_ok_and(|index| index < stages.saturating_sub(1))
                        || aliases
                            .get(&source.to_ascii_lowercase())
                            .is_some_and(|index| *index < stages.saturating_sub(1)))
                        || files.trim_start().starts_with("--")
                    {
                        return Err(LocalBuildError::UnsupportedDockerfile);
                    }
                } else if rest.starts_with("--") {
                    return Err(LocalBuildError::UnsupportedDockerfile);
                }
            }
            "RUN" if stages > 0 && !rest.starts_with("--") => {}
            "ARG" if valid_key(rest.trim_start().split('=').next().unwrap_or_default()) => {}
            "CMD" | "ENTRYPOINT" | "ENV" | "EXPOSE" | "HEALTHCHECK" | "LABEL" | "SHELL"
            | "STOPSIGNAL" | "USER" | "VOLUME" | "WORKDIR"
                if stages > 0 => {}
            _ => return Err(LocalBuildError::UnsupportedDockerfile),
        }
    }
    if stages == 0 {
        Err(LocalBuildError::UnsupportedDockerfile)
    } else {
        Ok(())
    }
}

fn validate_recipe(recipe: &BuildRecipe) -> Result<(), LocalBuildError> {
    if !recipe.credential_refs.is_empty() {
        return Err(LocalBuildError::UnsupportedCredentials);
    }
    if !matches!(recipe.commit.len(), 40 | 64)
        || !lower_hex(&recipe.commit)
        || !relative_path(&recipe.context, true)
        || !relative_path(&recipe.dockerfile, false)
        || !recipe.platform.starts_with("linux/")
        || !recipe.platform.split('/').all(valid_platform_part)
        || !(16 * 1024 * 1024..=4 * 1024 * 1024 * 1024).contains(&recipe.memory_bytes)
        || !(1..=16).contains(&recipe.cpu_count)
        || recipe.arguments.len() > 32
        || recipe.arguments.iter().any(|(key, value)| {
            !valid_key(key)
                || secret_key(key)
                || proxy_key(key)
                || value.len() > 1024
                || value.chars().any(char::is_control)
                || crate::security::Environment::from_values(BTreeMap::new()).redact(value)
                    != *value
        })
    {
        return Err(LocalBuildError::InvalidRecipe);
    }
    Ok(())
}

fn relative_path(value: &str, allow_dot: bool) -> bool {
    if value == "." {
        return allow_dot;
    }
    !value.is_empty()
        && value.len() <= 512
        && !value.contains(['\\', ':'])
        && !value.chars().any(char::is_control)
        && value
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn valid_platform_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

fn secret_key(key: &str) -> bool {
    crate::security::looks_sensitive_key(key)
}

fn proxy_key(key: &str) -> bool {
    matches!(
        key.to_ascii_uppercase().as_str(),
        "HTTP_PROXY" | "HTTPS_PROXY" | "FTP_PROXY" | "NO_PROXY" | "ALL_PROXY"
    )
}

fn recipe_identity(recipe: &BuildRecipe, archive_digest: &str) -> Result<String, LocalBuildError> {
    let canonical = serde_json::to_vec(&("handy-offline-build-v1", recipe, archive_digest))
        .map_err(|_| LocalBuildError::InvalidRecipe)?;
    Ok(sha256(&canonical))
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_digest(digest: &str) -> bool {
    digest
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && lower_hex(hex))
}

fn approved_directory(path: &Path) -> Result<PathBuf, LocalBuildError> {
    let path = path
        .canonicalize()
        .map_err(|_| LocalBuildError::UnapprovedSource)?;
    path.is_dir()
        .then_some(path)
        .ok_or(LocalBuildError::UnapprovedSource)
}

struct BuildScratch(PathBuf);

impl BuildScratch {
    fn create(approved_root: &Path) -> Result<Self, LocalBuildError> {
        let path = approved_root.join(format!("build-{}", Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .map_err(|_| LocalBuildError::PrivateStorageUnavailable)?;
        Ok(Self(path))
    }
}

impl Drop for BuildScratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_copy_requires_an_earlier_stage() {
        assert!(validate_dockerfile(
            "FROM scratch AS files\nFROM scratch\nCOPY --from=files /hello /hello"
        )
        .is_ok());
        assert_eq!(
            validate_dockerfile("FROM scratch AS files\nCOPY --from=files /hello /hello"),
            Err(LocalBuildError::UnsupportedDockerfile),
        );
        assert_eq!(
            validate_dockerfile("FROM scratch\nCOPY --from=external /hello /hello"),
            Err(LocalBuildError::UnsupportedDockerfile),
        );
    }
}
