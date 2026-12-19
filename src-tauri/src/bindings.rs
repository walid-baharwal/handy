use crate::application::AppError;
use crate::definitions::ProcessExecution;
use crate::execution_bindings::worktree::{
    self, ApprovedBinding, Checkout, EnvironmentEntry, EnvironmentSetting, FrozenLaunch,
    LaunchInputs, Program, WorktreeReader,
};
use crate::security::Environment;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingEnvironment {
    pub key: String,
    pub value: Option<String>,
    pub credential_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingChangeRequest {
    pub id: Option<String>,
    pub name: String,
    pub slot: String,
    pub root: PathBuf,
    pub git: PathBuf,
    pub expected_head: Option<String>,
    #[serde(default)]
    pub environment: Vec<BindingEnvironment>,
    pub service_id: Option<String>,
    pub recipe_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorktreeBinding {
    pub id: String,
    pub name: String,
    pub slot: String,
    pub root: PathBuf,
    pub git: PathBuf,
    pub expected_head: Option<String>,
    pub environment: Vec<BindingEnvironment>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalBindings {
    pub worktrees: BTreeMap<String, WorktreeBinding>,
    pub services: BTreeMap<String, String>,
    pub recipes: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingView {
    pub id: String,
    pub name: String,
    pub slot: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    pub checkout: Option<String>,
    pub environment_keys: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingOperationRequest {
    pub request_id: String,
    pub expected_session_id: String,
    pub instance_id: String,
    pub binding_id: Option<String>,
    pub preview_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingSwitchPreview {
    pub preview_id: String,
    pub session_id: String,
    pub instance_id: String,
    pub generation_id: String,
    pub config_revision: u64,
    pub current: Option<BindingView>,
    pub replacement: Option<BindingView>,
    pub blockers: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeEvidence {
    pub binding_id: String,
    pub revision: String,
    pub dirty: bool,
}

impl WorktreeBinding {
    pub(crate) fn view(&self, desktop: bool) -> BindingView {
        BindingView {
            id: self.id.clone(),
            name: self.name.clone(),
            slot: self.slot.clone(),
            kind: "worktree",
            root: desktop.then(|| self.root.clone()),
            checkout: self.expected_head.clone(),
            environment_keys: self
                .environment
                .iter()
                .map(|entry| entry.key.clone())
                .collect(),
        }
    }

    pub(crate) fn from_change(id: String, change: &BindingChangeRequest) -> Result<Self, AppError> {
        if !safe_binding_id(&id)
            || !safe_binding_id(&change.slot)
            || change.name.trim().is_empty()
            || change.name.len() > 512
        {
            return Err(binding_error(
                "BINDING_INVALID",
                "Provide a valid binding name and slot",
            ));
        }
        let root = change.root.canonicalize().map_err(|_| {
            binding_error(
                "BINDING_INVALID",
                "The approved worktree folder is unavailable",
            )
        })?;
        let git = change.git.canonicalize().map_err(|_| {
            binding_error(
                "BINDING_INVALID",
                "The approved Git executable is unavailable",
            )
        })?;
        if !root.is_dir()
            || !git.is_file()
            || !change.root.is_absolute()
            || !change.git.is_absolute()
        {
            return Err(binding_error(
                "BINDING_INVALID",
                "Select an absolute worktree folder and Git executable",
            ));
        }
        let mut seen = BTreeSet::new();
        for item in &change.environment {
            if !valid_environment_key(&item.key)
                || !seen.insert(item.key.to_ascii_uppercase())
                || (item.value.is_some() == item.credential_ref.is_some())
                || item
                    .credential_ref
                    .as_deref()
                    .is_some_and(|reference| !valid_environment_key(reference))
                || item.value.as_ref().is_some_and(|value| {
                    crate::security::looks_sensitive_key(&item.key)
                        || value.contains('\0')
                        || crate::security::Environment::from_values(BTreeMap::new()).redact(value)
                            != *value
                })
            {
                return Err(binding_error("BINDING_INVALID", "Use unique environment keys and a named credential reference for sensitive values"));
            }
        }
        if change.expected_head.as_ref().is_some_and(|head| {
            !matches!(head.len(), 40 | 64) || !head.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(binding_error(
                "BINDING_INVALID",
                "Expected HEAD must be a full Git commit ID",
            ));
        }
        Ok(Self {
            id,
            name: change.name.clone(),
            slot: change.slot.clone(),
            root,
            git,
            expected_head: change.expected_head.clone(),
            environment: change.environment.clone(),
        })
    }

    pub(crate) async fn prepare(
        &self,
        execution: &ProcessExecution,
        cwd: &str,
        revision: u64,
        generation: &str,
        environment: &Environment,
        expected: Option<&WorktreeEvidence>,
    ) -> Result<(FrozenLaunch, WorktreeEvidence, Arc<Environment>), AppError> {
        if self.root.canonicalize().ok().as_ref() != Some(&self.root)
            || self.git.canonicalize().ok().as_ref() != Some(&self.git)
        {
            return Err(binding_error(
                "BINDING_CHANGED",
                "An approved local path changed",
            ));
        }
        let reader = WorktreeReader::new(self.git.clone()).map_err(worktree_error)?;
        let approved = ApprovedBinding {
            binding_id: self.id.clone(),
            source_id: self.slot.clone(),
            root_slot: self.slot.clone(),
            local_root: self.root.clone(),
        };
        let program = |program: &crate::definitions::Program| Program {
            executable: PathBuf::from(&program.executable),
            args: program.args.iter().map(|arg| arg.into()).collect(),
        };
        let start = program(&execution.start);
        let status = execution.status.as_ref().map(program);
        let cleanup = execution.cleanup.as_ref().map(program);
        let approved_executables: Vec<_> = std::iter::once(&start)
            .chain(&status)
            .chain(&cleanup)
            .filter(|program| program.executable.is_absolute())
            .map(|program| program.executable.clone())
            .collect();
        let entries: Vec<_> = self
            .environment
            .iter()
            .map(|entry| EnvironmentEntry {
                key: entry.key.clone(),
                value: match &entry.credential_ref {
                    Some(reference) => EnvironmentSetting::CredentialRef(reference.clone()),
                    None => {
                        EnvironmentSetting::Value(entry.value.clone().unwrap_or_default().into())
                    }
                },
            })
            .collect();
        let inputs = LaunchInputs {
            binding: &approved,
            approved_root_anchors: std::slice::from_ref(&self.root),
            approved_executables: &approved_executables,
            cwd: Path::new(cwd),
            checkout: self
                .expected_head
                .as_deref()
                .map_or(Checkout::Current, Checkout::ExactCleanCommit),
            launch: &start,
            status: status.as_ref(),
            cleanup: cleanup.as_ref(),
            environment: &entries,
            config_revision: revision,
            generation,
        };
        let preview = worktree::preview(&reader, &inputs)
            .await
            .map_err(worktree_error)?;
        let review = preview.review();
        let evidence = WorktreeEvidence {
            binding_id: self.id.clone(),
            revision: review.revision.into(),
            dirty: review.dirty,
        };
        if expected.is_some_and(|expected| *expected != evidence) {
            return Err(binding_error(
                "BINDING_CHANGED",
                "The worktree changed after preview",
            ));
        }
        let frozen = worktree::revalidate(&preview, &reader, &inputs, |reference| {
            environment
                .values
                .get(std::ffi::OsStr::new(reference))
                .cloned()
                .filter(|value| !value.is_empty())
        })
        .await
        .map_err(worktree_error)?;
        let mut values = BTreeMap::new();
        for key in ["SystemRoot", "WINDIR", "TMP", "TEMP", "LANG"] {
            if let Some(value) = environment.values.get(std::ffi::OsStr::new(key)) {
                values.insert(key.into(), value.clone());
            }
        }
        for (key, value) in &frozen.environment {
            values.retain(|existing: &std::ffi::OsString, _| {
                !existing.to_string_lossy().eq_ignore_ascii_case(key)
            });
            values.insert(key.into(), value.clone());
        }
        let secrets = self
            .environment
            .iter()
            .filter(|entry| entry.credential_ref.is_some())
            .filter_map(|entry| frozen.environment.get(&entry.key));
        let env = Arc::new(Environment::from_values(values).with_additional_secrets(secrets));
        Ok((frozen, evidence, env))
    }
}

pub(crate) fn safe_binding_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_environment_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

pub(crate) fn binding_error(code: &str, message: &str) -> AppError {
    AppError::new(code, message)
}

fn worktree_error(error: worktree::WorktreeError) -> AppError {
    AppError::new(
        "WORKTREE_PREFLIGHT_FAILED",
        format!("Worktree preflight failed: {error:?}"),
    )
}
