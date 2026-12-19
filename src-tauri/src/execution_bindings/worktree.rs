use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

const GIT_DEADLINE: Duration = Duration::from_secs(5);
const MAX_GIT_OUTPUT: usize = 256 * 1024;
const MAX_ARGUMENTS: usize = 128;
const MAX_PLAN_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorktreeError {
    BindingMissing,
    BindingAmbiguous,
    WrongSource,
    PathNotApproved,
    InvalidRelativePath,
    InvalidIdentity,
    GitUnavailable,
    GitFailed,
    GitTimeout,
    GitResponseTooLarge,
    UnsupportedGitFilter,
    UnsupportedSubmodule,
    InvalidGitResponse,
    ExactCommitRequired,
    RevisionMismatch,
    DirtyWorktree,
    StalePreview,
    InvalidProgram,
    InvalidEnvironment,
    MissingCredential,
    PlanTooLarge,
}

pub struct ApprovedBinding {
    pub binding_id: String,
    pub source_id: String,
    pub root_slot: String,
    pub local_root: PathBuf,
}

pub struct BindingSelection<'a> {
    pub root_slot: &'a str,
    pub source_id: &'a str,
    pub explicit: Option<&'a str>,
    pub recipe_default: Option<&'a str>,
    pub service_default: Option<&'a str>,
}

pub fn select_binding<'a>(
    selection: BindingSelection<'_>,
    bindings: &'a [ApprovedBinding],
) -> Result<&'a ApprovedBinding, WorktreeError> {
    let id = selection
        .explicit
        .or(selection.recipe_default)
        .or(selection.service_default)
        .ok_or(WorktreeError::BindingMissing)?;
    let mut found = bindings
        .iter()
        .filter(|binding| binding.root_slot == selection.root_slot && binding.binding_id == id);
    let selected = found.next().ok_or(WorktreeError::BindingMissing)?;
    if found.next().is_some() {
        return Err(WorktreeError::BindingAmbiguous);
    }
    if selected.source_id != selection.source_id {
        return Err(WorktreeError::WrongSource);
    }
    Ok(selected)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Checkout<'a> {
    Current,
    ExactCleanCommit(&'a str),
}

#[derive(Eq, PartialEq)]
struct WorktreeEvidence {
    root: PathBuf,
    git_dir: PathBuf,
    revision: String,
    dirty: bool,
}

pub struct WorktreeReader {
    /// Absolute path to a desktop-approved Git executable.
    git: PathBuf,
}

impl WorktreeReader {
    pub fn new(git: PathBuf) -> Result<Self, WorktreeError> {
        if !git.is_absolute() || git.file_name().is_none() {
            return Err(WorktreeError::GitUnavailable);
        }
        Ok(Self { git })
    }

    pub(crate) async fn verify_exact_commit(
        &self,
        root: PathBuf,
        revision: &str,
    ) -> Result<(), WorktreeError> {
        let canonical = canonical_directory(&root)?;
        if canonical != root {
            return Err(WorktreeError::PathNotApproved);
        }
        tokio::time::timeout(
            Duration::from_secs(12),
            self.inspect(canonical, Checkout::ExactCleanCommit(revision)),
        )
        .await
        .map_err(|_| WorktreeError::GitTimeout)??;
        Ok(())
    }

    async fn inspect(
        &self,
        root: PathBuf,
        checkout: Checkout<'_>,
    ) -> Result<WorktreeEvidence, WorktreeError> {
        let requested_revision = match checkout {
            Checkout::Current => None,
            Checkout::ExactCleanCommit(revision) if valid_git_commit(revision) => Some(revision),
            Checkout::ExactCleanCommit(_) => return Err(WorktreeError::ExactCommitRequired),
        };
        let identity = self
            .read_git(&root, &["rev-parse", "--show-toplevel"])
            .await?;
        let actual_root = canonical_directory(Path::new(git_line(&identity)?))?;
        if actual_root != root {
            return Err(WorktreeError::PathNotApproved);
        }
        let git_dir = self
            .read_git(&root, &["rev-parse", "--absolute-git-dir"])
            .await?;
        let git_dir = canonical_directory(Path::new(git_line(&git_dir)?))?;
        let revision = self
            .read_git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await?;
        let revision = git_line(&revision)?.to_owned();
        if !valid_git_commit(&revision) {
            return Err(WorktreeError::InvalidGitResponse);
        }
        if requested_revision.is_some_and(|requested| requested != revision) {
            return Err(WorktreeError::RevisionMismatch);
        }
        // Status may invoke content filters while comparing an index entry.
        // Use only Git's built-in status behavior for these launch previews.
        let config_names = self
            .read_git(&root, &["config", "--null", "--name-only", "--list"])
            .await?;
        if config_names.split(|byte| *byte == 0).any(|key| {
            let key = key.to_ascii_lowercase();
            key.starts_with(b"filter.") && (key.ends_with(b".clean") || key.ends_with(b".process"))
        }) {
            return Err(WorktreeError::UnsupportedGitFilter);
        }
        // Nested repositories have their own filter configuration. Require
        // explicit separate Handy members until they can be checked safely.
        let index = self.read_git(&root, &["ls-files", "--stage", "-z"]).await?;
        if index
            .split(|byte| *byte == 0)
            .any(|entry| entry.starts_with(b"160000 "))
        {
            return Err(WorktreeError::UnsupportedSubmodule);
        }
        let status = self
            .read_git(
                &root,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
            )
            .await?;
        if !status.is_empty() && !status.ends_with(&[0]) {
            return Err(WorktreeError::InvalidGitResponse);
        }
        let current = self
            .read_git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await?;
        if git_line(&current)? != revision {
            return Err(WorktreeError::StalePreview);
        }
        let dirty = !status.is_empty();
        if requested_revision.is_some() && dirty {
            return Err(WorktreeError::DirtyWorktree);
        }
        Ok(WorktreeEvidence {
            root,
            git_dir,
            revision,
            dirty,
        })
    }

    async fn read_git(&self, directory: &Path, args: &[&str]) -> Result<Vec<u8>, WorktreeError> {
        let mut command = Command::new(&self.git);
        command
            .current_dir(self.git.parent().expect("absolute Git executable path"))
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args([
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
            ])
            .arg("-C")
            .arg(directory)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        tokio::time::timeout(GIT_DEADLINE, async {
            let mut child = command.spawn().map_err(|_| WorktreeError::GitUnavailable)?;
            let output = child.stdout.take().ok_or(WorktreeError::GitUnavailable)?;
            let mut output = output.take((MAX_GIT_OUTPUT + 1) as u64);
            let mut bytes = Vec::new();
            output
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| WorktreeError::GitFailed)?;
            if bytes.len() > MAX_GIT_OUTPUT {
                return Err(WorktreeError::GitResponseTooLarge);
            }
            if !child
                .wait()
                .await
                .map_err(|_| WorktreeError::GitFailed)?
                .success()
            {
                return Err(WorktreeError::GitFailed);
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| WorktreeError::GitTimeout)?
    }
}

fn git_line(output: &[u8]) -> Result<&str, WorktreeError> {
    let text = std::str::from_utf8(output).map_err(|_| WorktreeError::InvalidGitResponse)?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .ok_or(WorktreeError::InvalidGitResponse)?;
    if line.is_empty() || line.chars().any(char::is_control) {
        return Err(WorktreeError::InvalidGitResponse);
    }
    Ok(line)
}

fn valid_git_commit(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64)
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Eq, PartialEq)]
pub struct Program {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Clone, Eq, PartialEq)]
pub enum EnvironmentSetting {
    Value(OsString),
    CredentialRef(String),
}

#[derive(Clone, Eq, PartialEq)]
pub struct EnvironmentEntry {
    pub key: String,
    pub value: EnvironmentSetting,
}

pub struct LaunchInputs<'a> {
    pub binding: &'a ApprovedBinding,
    pub approved_root_anchors: &'a [PathBuf],
    pub approved_executables: &'a [PathBuf],
    pub cwd: &'a Path,
    pub checkout: Checkout<'a>,
    pub launch: &'a Program,
    pub status: Option<&'a Program>,
    pub cleanup: Option<&'a Program>,
    pub environment: &'a [EnvironmentEntry],
    pub config_revision: u64,
    pub generation: &'a str,
}

/// In-memory review token. Paths, argv and environment have no Debug or
/// serialization implementation and must stay in the desktop runtime.
pub struct LaunchPreview {
    worktree: WorktreeEvidence,
    binding_id: String,
    source_id: String,
    root_slot: String,
    config_revision: u64,
    generation: String,
    exact_checkout: bool,
    cwd: PathBuf,
    launch: Program,
    status: Option<Program>,
    cleanup: Option<Program>,
    environment: Vec<EnvironmentEntry>,
}

pub struct LaunchReview<'a> {
    pub binding_id: &'a str,
    pub source_id: &'a str,
    pub root_slot: &'a str,
    pub revision: &'a str,
    pub generation: &'a str,
    pub dirty: bool,
    pub start_arguments: usize,
    pub has_status: bool,
    pub has_cleanup: bool,
    pub credential_references: usize,
}

pub struct DesktopProgramPreview<'a> {
    pub executable: &'a Path,
    pub arguments: Vec<String>,
}

pub struct DesktopLaunchPreview<'a> {
    pub root: &'a Path,
    pub cwd: &'a Path,
    pub start: DesktopProgramPreview<'a>,
    pub status: Option<DesktopProgramPreview<'a>>,
    pub cleanup: Option<DesktopProgramPreview<'a>>,
}

fn desktop_program_preview<'a>(
    program: &'a Program,
    redact: &mut impl FnMut(&OsStr) -> String,
) -> DesktopProgramPreview<'a> {
    DesktopProgramPreview {
        executable: &program.executable,
        arguments: program.args.iter().map(|arg| redact(arg)).collect(),
    }
}

impl LaunchPreview {
    pub fn desktop_review(
        &self,
        mut redact: impl FnMut(&OsStr) -> String,
    ) -> DesktopLaunchPreview<'_> {
        DesktopLaunchPreview {
            root: &self.worktree.root,
            cwd: &self.cwd,
            start: desktop_program_preview(&self.launch, &mut redact),
            status: self
                .status
                .as_ref()
                .map(|program| desktop_program_preview(program, &mut redact)),
            cleanup: self
                .cleanup
                .as_ref()
                .map(|program| desktop_program_preview(program, &mut redact)),
        }
    }

    pub fn review(&self) -> LaunchReview<'_> {
        LaunchReview {
            binding_id: &self.binding_id,
            source_id: &self.source_id,
            root_slot: &self.root_slot,
            revision: &self.worktree.revision,
            generation: &self.generation,
            dirty: self.worktree.dirty,
            start_arguments: self.launch.args.len(),
            has_status: self.status.is_some(),
            has_cleanup: self.cleanup.is_some(),
            credential_references: self
                .environment
                .iter()
                .filter(|entry| matches!(entry.value, EnvironmentSetting::CredentialRef(_)))
                .count(),
        }
    }
}

/// Private payload for native execution. Progress and receipts use review
/// metadata rather than this payload.
pub struct FrozenLaunch {
    pub cwd: PathBuf,
    pub start: Program,
    pub status: Option<Program>,
    pub cleanup: Option<Program>,
    pub environment: BTreeMap<String, OsString>,
    pub revision: String,
    pub dirty: bool,
}

pub async fn preview(
    reader: &WorktreeReader,
    inputs: &LaunchInputs<'_>,
) -> Result<LaunchPreview, WorktreeError> {
    if !valid_public_id(inputs.generation)
        || !valid_public_id(&inputs.binding.binding_id)
        || !valid_public_id(&inputs.binding.source_id)
        || !valid_public_id(&inputs.binding.root_slot)
    {
        return Err(WorktreeError::InvalidIdentity);
    }
    let environment = validate_environment(inputs.environment)?;
    let root = canonical_directory(&inputs.binding.local_root)?;
    if !inputs
        .approved_root_anchors
        .iter()
        .any(|anchor| canonical_directory(anchor).is_ok_and(|approved| root.starts_with(approved)))
    {
        return Err(WorktreeError::PathNotApproved);
    }
    let cwd = resolve_cwd(&root, inputs.cwd)?;
    let launch = resolve_program(&root, inputs.launch, inputs.approved_executables)?;
    let status = inputs
        .status
        .map(|program| resolve_program(&root, program, inputs.approved_executables))
        .transpose()?;
    let cleanup = inputs
        .cleanup
        .map(|program| resolve_program(&root, program, inputs.approved_executables))
        .transpose()?;
    let worktree = tokio::time::timeout(
        Duration::from_secs(12),
        reader.inspect(root, inputs.checkout),
    )
    .await
    .map_err(|_| WorktreeError::GitTimeout)??;
    Ok(LaunchPreview {
        worktree,
        binding_id: inputs.binding.binding_id.clone(),
        source_id: inputs.binding.source_id.clone(),
        root_slot: inputs.binding.root_slot.clone(),
        config_revision: inputs.config_revision,
        generation: inputs.generation.to_owned(),
        exact_checkout: matches!(inputs.checkout, Checkout::ExactCleanCommit(_)),
        cwd,
        launch,
        status,
        cleanup,
        environment,
    })
}

pub async fn revalidate(
    prior: &LaunchPreview,
    reader: &WorktreeReader,
    inputs: &LaunchInputs<'_>,
    mut credential: impl FnMut(&str) -> Option<OsString>,
) -> Result<FrozenLaunch, WorktreeError> {
    if prior.config_revision != inputs.config_revision || prior.generation != inputs.generation {
        return Err(WorktreeError::StalePreview);
    }
    let current = preview(reader, inputs).await?;
    if prior.worktree != current.worktree
        || prior.binding_id != current.binding_id
        || prior.source_id != current.source_id
        || prior.root_slot != current.root_slot
        || prior.exact_checkout != current.exact_checkout
        || prior.cwd != current.cwd
        || prior.launch != current.launch
        || prior.status != current.status
        || prior.cleanup != current.cleanup
        || prior.environment != current.environment
    {
        return Err(WorktreeError::StalePreview);
    }
    let mut environment = BTreeMap::new();
    let mut bytes = 0usize;
    for entry in current.environment {
        let value = match entry.value {
            EnvironmentSetting::Value(value) => value,
            EnvironmentSetting::CredentialRef(reference) => {
                credential(&reference).ok_or(WorktreeError::MissingCredential)?
            }
        };
        bytes = bytes
            .saturating_add(entry.key.len())
            .saturating_add(value.len());
        if bytes > MAX_PLAN_BYTES || !valid_native_value(&value) {
            return Err(WorktreeError::InvalidEnvironment);
        }
        environment.insert(entry.key, value);
    }
    Ok(FrozenLaunch {
        cwd: current.cwd,
        start: current.launch,
        status: current.status,
        cleanup: current.cleanup,
        environment,
        revision: current.worktree.revision,
        dirty: current.worktree.dirty,
    })
}

fn valid_public_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::CurDir | Component::Normal(_)))
}

fn canonical_directory(directory: &Path) -> Result<PathBuf, WorktreeError> {
    if !directory.is_absolute() {
        return Err(WorktreeError::PathNotApproved);
    }
    let path = directory
        .canonicalize()
        .map_err(|_| WorktreeError::PathNotApproved)?;
    if !path.is_dir() {
        return Err(WorktreeError::PathNotApproved);
    }
    Ok(path)
}

fn resolve_cwd(root: &Path, path: &Path) -> Result<PathBuf, WorktreeError> {
    if !safe_relative(path) {
        return Err(WorktreeError::InvalidRelativePath);
    }
    let cwd = canonical_directory(&root.join(path))?;
    if !cwd.starts_with(root) {
        return Err(WorktreeError::PathNotApproved);
    }
    Ok(cwd)
}

fn resolve_program(
    root: &Path,
    program: &Program,
    approvals: &[PathBuf],
) -> Result<Program, WorktreeError> {
    if program.args.len() > MAX_ARGUMENTS
        || program
            .args
            .iter()
            .try_fold(0usize, |size, arg| size.checked_add(arg.len()))
            .is_none_or(|size| size > MAX_PLAN_BYTES)
    {
        return Err(WorktreeError::PlanTooLarge);
    }
    if program.args.iter().any(|arg| !valid_native_value(arg)) {
        return Err(WorktreeError::InvalidProgram);
    }
    let explicit = program.executable.is_absolute();
    let executable = if explicit {
        program.executable.clone()
    } else {
        if !safe_relative(&program.executable) {
            return Err(WorktreeError::InvalidRelativePath);
        }
        root.join(&program.executable)
    };
    let executable = executable
        .canonicalize()
        .map_err(|_| WorktreeError::InvalidProgram)?;
    if !executable.is_file()
        || (explicit
            && !approvals.iter().any(|path| {
                path.is_absolute()
                    && path
                        .canonicalize()
                        .is_ok_and(|approved| approved == executable)
            }))
        || (!explicit && !executable.starts_with(root))
    {
        return Err(WorktreeError::PathNotApproved);
    }
    Ok(Program {
        executable,
        args: program.args.clone(),
    })
}

fn validate_environment(
    entries: &[EnvironmentEntry],
) -> Result<Vec<EnvironmentEntry>, WorktreeError> {
    if entries.len() > MAX_ARGUMENTS {
        return Err(WorktreeError::PlanTooLarge);
    }
    let mut keys = BTreeMap::new();
    let mut bytes = 0usize;
    for entry in entries {
        let mut key_bytes = entry.key.bytes();
        if entry.key.len() > 128
            || !key_bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            || !key_bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(WorktreeError::InvalidEnvironment);
        }
        let size = match &entry.value {
            EnvironmentSetting::Value(value) if valid_native_value(value) => value.len(),
            EnvironmentSetting::CredentialRef(reference) if valid_public_id(reference) => {
                reference.len()
            }
            _ => return Err(WorktreeError::InvalidEnvironment),
        };
        bytes = bytes.saturating_add(entry.key.len()).saturating_add(size);
        if bytes > MAX_PLAN_BYTES {
            return Err(WorktreeError::PlanTooLarge);
        }
        let key = if cfg!(windows) {
            entry.key.to_ascii_uppercase()
        } else {
            entry.key.clone()
        };
        if keys.insert(key, entry.clone()).is_some() {
            return Err(WorktreeError::InvalidEnvironment);
        }
    }
    Ok(keys.into_values().collect())
}

fn valid_native_value(value: &OsStr) -> bool {
    !value.as_encoded_bytes().contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_binding_takes_precedence_without_source_fallback() {
        fn binding(id: &str, source: &str) -> ApprovedBinding {
            ApprovedBinding {
                binding_id: id.into(),
                source_id: source.into(),
                root_slot: "source".into(),
                local_root: "fixture".into(),
            }
        }
        let bindings = [binding("usual", "api"), binding("custom", "worker")];
        let selected = select_binding(
            BindingSelection {
                root_slot: "source",
                source_id: "api",
                explicit: None,
                recipe_default: Some("usual"),
                service_default: Some("custom"),
            },
            &bindings,
        )
        .unwrap();
        assert_eq!(selected.binding_id, "usual");
        assert!(matches!(
            select_binding(
                BindingSelection {
                    root_slot: "source",
                    source_id: "api",
                    explicit: Some("custom"),
                    recipe_default: Some("usual"),
                    service_default: None,
                },
                &bindings
            ),
            Err(WorktreeError::WrongSource)
        ));
    }

    #[test]
    fn arguments_paths_and_environment_fail_closed() {
        let entry = EnvironmentEntry {
            key: "TOKEN".into(),
            value: EnvironmentSetting::CredentialRef("fixture-reference".into()),
        };
        assert!(matches!(
            validate_environment(&[entry.clone(), entry]),
            Err(WorktreeError::InvalidEnvironment),
        ));
        assert!(!safe_relative(Path::new("../other")));
        assert!(safe_relative(Path::new("api/run")));
        assert!(!valid_git_commit("heads/develop"));
        assert!(!valid_git_commit("1234abcd"));
    }
}

#[cfg(all(test, unix))]
mod git_fixtures {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    const BEFORE: &str = "1111111111111111111111111111111111111111";
    const AFTER: &str = "2222222222222222222222222222222222222222";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "handy-worktree-fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            std::fs::create_dir(path.join("checkout")).unwrap();
            std::fs::create_dir(path.join("checkout/.git")).unwrap();
            std::fs::write(path.join("checkout/launch"), b"fixture only").unwrap();
            std::fs::write(path.join("checkout/fixture-revision"), BEFORE).unwrap();
            let git = path.join("git-fixture");
            std::fs::write(&git, br#"#!/bin/sh
while [ "$1" != "-C" ]; do [ "$#" -gt 0 ] || exit 71; shift; done
cd "$2" || exit 72
shift 2
case "$*" in
  *"rev-parse --show-toplevel") pwd ;;
  *"rev-parse --absolute-git-dir") printf '%s/.git\n' "$PWD" ;;
  *"rev-parse --verify HEAD^{commit}") read -r revision < fixture-revision; printf '%s\n' "$revision" ;;
  *"config --null --name-only --list")
      if [ -f fixture-filter ]; then printf 'filter.fixture.process\000'; fi ;;
  *"ls-files --stage -z") : ;;
  *"status --porcelain=v1"*)
      if [ -f fixture-dirty ]; then printf ' M local-file\000'; fi ;;
  *) exit 70 ;;
esac
"#).unwrap();
            std::fs::set_permissions(git, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }

        fn binding(&self) -> ApprovedBinding {
            ApprovedBinding {
                binding_id: "fixture".into(),
                source_id: "api".into(),
                root_slot: "source".into(),
                local_root: self.0.join("checkout"),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn preview_binds_root_revision_private_inputs_and_clean_exact_checkout() {
        let fixture = Fixture::new();
        let reader = WorktreeReader::new(fixture.0.join("git-fixture")).unwrap();
        let binding = fixture.binding();
        let roots = [fixture.0.clone()];
        let program = Program {
            executable: "launch".into(),
            args: vec!["--fixture".into()],
        };
        let environment = [EnvironmentEntry {
            key: "APP_TOKEN".into(),
            value: EnvironmentSetting::CredentialRef("fixture-token".into()),
        }];
        let mut inputs = LaunchInputs {
            binding: &binding,
            approved_root_anchors: &roots,
            approved_executables: &[],
            cwd: Path::new("."),
            checkout: Checkout::Current,
            launch: &program,
            status: None,
            cleanup: None,
            environment: &environment,
            config_revision: 7,
            generation: "generation-1",
        };
        let inspected = preview(&reader, &inputs).await.unwrap();
        assert_eq!(inspected.review().revision, BEFORE);
        assert_eq!(inspected.review().credential_references, 1);
        assert!(matches!(
            revalidate(&inspected, &reader, &inputs, |_| None).await,
            Err(WorktreeError::MissingCredential)
        ));
        let admitted = revalidate(&inspected, &reader, &inputs, |_| Some("synthetic".into()))
            .await
            .unwrap();
        assert_eq!(
            admitted.environment["APP_TOKEN"].as_os_str(),
            OsStr::new("synthetic")
        );
        assert_eq!(
            inspected
                .desktop_review(|_| "[redacted]".into())
                .start
                .arguments,
            ["[redacted]"]
        );
        std::fs::write(binding.local_root.join("fixture-revision"), AFTER).unwrap();
        assert!(matches!(
            revalidate(&inspected, &reader, &inputs, |_| None).await,
            Err(WorktreeError::StalePreview)
        ));
        inputs.checkout = Checkout::ExactCleanCommit(BEFORE);
        assert!(matches!(
            preview(&reader, &inputs).await,
            Err(WorktreeError::RevisionMismatch)
        ));
        inputs.checkout = Checkout::ExactCleanCommit(AFTER);
        std::fs::write(binding.local_root.join("fixture-dirty"), []).unwrap();
        assert!(matches!(
            preview(&reader, &inputs).await,
            Err(WorktreeError::DirtyWorktree)
        ));
        std::fs::write(binding.local_root.join("fixture-filter"), []).unwrap();
        assert!(matches!(
            preview(&reader, &inputs).await,
            Err(WorktreeError::UnsupportedGitFilter)
        ));
    }
}
