use crate::application::{Actor, AppError};
use crate::model::{Config, Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::portable::{BindingSlot, LaunchSpec, PortableImportApplied, ProbeSpec};
#[path = "portable_slot_resolution.rs"]
mod portable_slot_resolution;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const CONFIG_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DefinitionKind {
    Service,
    Recipe,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefinitionRef {
    pub kind: DefinitionKind,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum DefinitionChange {
    #[serde(rename_all = "camelCase")]
    Service {
        id: Option<String>,
        project_id: Option<String>,
        name: Option<String>,
        cwd: Option<String>,
        root_slot: Option<String>,
        required_bindings: Option<Vec<String>>,
        execution: Option<ProcessExecution>,
    },
    Recipe {
        id: Option<String>,
        name: Option<String>,
        targets: Option<Vec<TargetRef>>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Program {
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessExecution {
    pub start: Program,
    pub status: Option<Program>,
    pub cleanup: Option<Program>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopServiceChange {
    #[serde(flatten)]
    pub command: HandyCommand,
    pub execution: Option<ProcessExecution>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum LocalExecution {
    Unresolved,
    Legacy {
        start: String,
        status: Option<String>,
        cleanup: Option<String>,
    },
    Process(ProcessExecution),
}

#[derive(Clone)]
pub(crate) enum RuntimeDefinition {
    Legacy,
    ReviewedLegacy {
        root: PathBuf,
        approved_root: PathBuf,
        cwd: PathBuf,
    },
    Process {
        root: PathBuf,
        approved_root: PathBuf,
        cwd: PathBuf,
        execution: ProcessExecution,
    },
    Blocked(&'static str),
}

impl RuntimeDefinition {
    pub(crate) fn working_directory(
        root: &Path,
        approved_root: &Path,
        cwd: &Path,
    ) -> Result<PathBuf, String> {
        contained_directory(root, approved_root, cwd).map_err(|error| error.message)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionRecord {
    pub execution: LocalExecution,
    pub origin: String,
    pub execution_revision: u64,
    pub approved_revision: Option<u64>,
}

impl ExecutionRecord {
    pub fn approved(&self) -> bool {
        !matches!(self.execution, LocalExecution::Unresolved)
            && self.approved_revision == Some(self.execution_revision)
    }

    fn new(execution: LocalExecution, origin: &str, revision: u64, approved: bool) -> Self {
        Self {
            execution,
            origin: origin.into(),
            execution_revision: revision,
            approved_revision: approved.then_some(revision),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PortableProject {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) service_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ServiceDefinition {
    pub(crate) id: String,
    pub(crate) project_id: String,
    pub(crate) name: String,
    pub(crate) cwd: String,
    pub(crate) root_slot: String,
    pub(crate) required_bindings: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PortableDefinitions {
    pub(crate) projects: BTreeMap<String, PortableProject>,
    pub(crate) services: BTreeMap<String, ServiceDefinition>,
    pub(crate) recipes: BTreeMap<String, Group>,
    pub(crate) binding_slots: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) portable_project_roots: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) readiness: BTreeMap<String, crate::dependency_graph::ReadinessPolicy>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalDefinitions {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) portable_slots: BTreeMap<String, BindingSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) portable_slot_links: BTreeMap<String, crate::portable::PortableSlotLink>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) portable_services: BTreeMap<String, ImportedService>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) registry_sources:
        BTreeMap<String, Vec<crate::execution_bindings::registry_discovery::RegistrySource>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) approved_endpoints: BTreeMap<String, crate::approved_endpoints::ApprovedEndpoint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) containers: BTreeMap<String, crate::application::ContainerBinding>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) container_settings: BTreeMap<String, crate::application::ApprovedContainerSettings>,
    #[serde(default)]
    pub(crate) bindings: crate::bindings::LocalBindings,
    pub(crate) roots: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) approved_roots: BTreeMap<String, PathBuf>,
    pub(crate) execution: BTreeMap<String, ExecutionRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefinitionDocument {
    pub(crate) schema_version: u32,
    pub(crate) revision: u64,
    pub(crate) definitions: PortableDefinitions,
    pub(crate) local: LocalDefinitions,
    pub(crate) applied_requests: BTreeMap<String, AppliedDefinitionRequest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) portable_import_requests: BTreeMap<String, AppliedPortableImport>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportedService {
    pub(crate) launch: LaunchSpec,
    pub(crate) probe: Option<ProbeSpec>,
    pub(crate) slots: Vec<String>,
    pub(crate) bindings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AppliedPortableImport {
    pub(crate) actor_kind: String,
    pub(crate) intent: DefinitionApplyRequest,
    pub(crate) result: PortableImportApplied,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefinitionApplyRequest {
    pub preview_id: String,
    pub expected_session_id: String,
    pub expected_config_revision: u64,
    pub request_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionApplied {
    pub request_id: String,
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub targets: Vec<DefinitionRef>,
    pub diff: Vec<DefinitionDiff>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AppliedDefinitionRequest {
    pub(crate) intent: DefinitionApplyRequest,
    pub(crate) result: DefinitionApplied,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionDiff {
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustChange {
    pub service_id: String,
    pub execution_revision: u64,
    pub approved: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionValidation {
    pub session_id: String,
    pub config_revision: u64,
    pub targets: Vec<DefinitionRef>,
    pub diff: Vec<DefinitionDiff>,
    pub missing_bindings: Vec<String>,
    pub affected_active_instances: Vec<String>,
    pub trust_changes: Vec<TrustChange>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionPreview {
    pub preview_id: String,
    pub expires_at: u64,
    #[serde(flatten)]
    pub validation: DefinitionValidation,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionTrustReview {
    pub service_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub execution_revision: u64,
    pub approved: bool,
    pub execution: LocalExecution,
    pub working_directory: String,
}

impl DefinitionDocument {
    pub(crate) fn from_v1(config: Config) -> Self {
        let mut document = Self {
            schema_version: CONFIG_VERSION,
            revision: 1,
            definitions: PortableDefinitions::default(),
            local: LocalDefinitions::default(),
            applied_requests: BTreeMap::new(),
            portable_import_requests: BTreeMap::new(),
        };
        document.sync_desktop_config(config, 1);
        for record in document.local.execution.values_mut() {
            record.origin = "desktopLegacy".into();
        }
        document
    }

    pub(crate) fn sync_desktop_config(&mut self, config: Config, revision: u64) {
        self.sync_actor_config(config, revision, &Actor::desktop());
    }

    pub(crate) fn sync_actor_config(&mut self, config: Config, revision: u64, actor: &Actor) {
        let desktop = actor.kind == "ui";
        let previous_view = self.compatibility_view();
        let previous_roots = self.local.roots.clone();
        let previous_approved_roots = self.local.approved_roots.clone();
        self.definitions
            .portable_project_roots
            .retain(|id, _| config.projects.contains_key(id));
        self.definitions.projects = config
            .projects
            .values()
            .map(|project| {
                self.definitions.binding_slots.insert(project.id.clone());
                let root_slot = project.id.clone();
                if !project.base_dir.is_empty() {
                    self.local
                        .roots
                        .insert(root_slot.clone(), project.base_dir.clone());
                    if previous_roots.get(&root_slot) != Some(&project.base_dir)
                        || !self.local.approved_roots.contains_key(&root_slot)
                    {
                        let approved = Path::new(&project.base_dir)
                            .canonicalize()
                            .ok()
                            .filter(|path| path.is_dir());
                        if let Some(approved) = approved {
                            self.local.approved_roots.insert(root_slot, approved);
                        } else {
                            self.local.approved_roots.remove(&root_slot);
                        }
                    }
                }
                (
                    project.id.clone(),
                    PortableProject {
                        id: project.id.clone(),
                        name: project.name.clone(),
                        service_ids: project.command_ids.clone(),
                    },
                )
            })
            .collect();
        self.definitions.recipes = config.groups.into_iter().collect();
        self.local
            .portable_services
            .retain(|id, _| config.commands.contains_key(id));
        self.definitions
            .readiness
            .retain(|id, _| config.commands.contains_key(id));
        self.definitions
            .services
            .retain(|id, _| config.commands.contains_key(id));
        self.local
            .execution
            .retain(|id, _| config.commands.contains_key(id));
        self.local
            .containers
            .retain(|id, _| config.commands.contains_key(id));
        self.local
            .registry_sources
            .retain(|id, _| config.commands.contains_key(id));
        for command in config.commands.into_values() {
            let service = self
                .definitions
                .services
                .entry(command.id.clone())
                .or_insert_with(|| ServiceDefinition {
                    id: command.id.clone(),
                    project_id: command.project_id.clone(),
                    name: command.name.clone(),
                    cwd: command.cwd.clone(),
                    root_slot: command.project_id.clone(),
                    required_bindings: Vec::new(),
                });
            let previous = previous_view.commands.get(&command.id);
            let previous_root = previous_roots.get(&service.root_slot);
            let previous_approved_root = previous_approved_roots.get(&service.root_slot);
            if service.project_id != command.project_id {
                service.root_slot = command.project_id.clone();
            }
            let script_changed = previous.is_none_or(|old| {
                old.command != command.command
                    || old.status_command != command.status_command
                    || old.stop_command != command.stop_command
            });
            let location_changed = service.cwd != command.cwd
                || previous_root != self.local.roots.get(&service.root_slot)
                || previous_approved_root != self.local.approved_roots.get(&service.root_slot);
            if script_changed {
                self.local.execution.insert(
                    command.id.clone(),
                    ExecutionRecord::new(
                        LocalExecution::Legacy {
                            start: command.command,
                            status: command.status_command,
                            cleanup: command.stop_command,
                        },
                        if desktop {
                            "desktop"
                        } else {
                            actor.kind.as_str()
                        },
                        revision,
                        desktop && !self.local.portable_services.contains_key(&command.id),
                    ),
                );
            } else if location_changed {
                if let Some(record) = self.local.execution.get_mut(&command.id) {
                    let reviewed_desktop_legacy = desktop
                        && record.approved()
                        && record.origin != "mcp"
                        && matches!(record.execution, LocalExecution::Legacy { .. });
                    record.execution_revision = revision;
                    record.approved_revision = reviewed_desktop_legacy.then_some(revision);
                    if !desktop {
                        record.origin = actor.kind.clone();
                    }
                }
            }
            service.project_id = command.project_id;
            service.name = command.name;
            service.cwd = command.cwd;
        }
        self.revision = revision;
    }

    pub(crate) fn set_actor_process(
        &mut self,
        id: &str,
        process: ProcessExecution,
        revision: u64,
        actor: &Actor,
    ) -> Result<(), AppError> {
        validate_process(&process)?;
        self.validate_service_paths(id)?;
        let execution = LocalExecution::Process(process);
        if self
            .local
            .execution
            .get(id)
            .is_none_or(|record| record.execution != execution)
        {
            self.local.execution.insert(
                id.into(),
                ExecutionRecord::new(
                    execution,
                    if actor.kind == "ui" {
                        "desktop"
                    } else {
                        actor.kind.as_str()
                    },
                    revision,
                    actor.kind == "ui",
                ),
            );
        }
        Ok(())
    }

    pub(crate) fn compatibility_view(&self) -> Config {
        let projects = self
            .definitions
            .projects
            .values()
            .map(|project| {
                (
                    project.id.clone(),
                    Project {
                        id: project.id.clone(),
                        name: project.name.clone(),
                        command_ids: project.service_ids.clone(),
                        base_dir: self
                            .local
                            .roots
                            .get(&project.id)
                            .cloned()
                            .unwrap_or_default(),
                    },
                )
            })
            .collect();
        let commands = self
            .definitions
            .services
            .values()
            .filter_map(|service| {
                let record = self.local.execution.get(&service.id)?;
                let (command, stop_command, status_command) = match &record.execution {
                    LocalExecution::Legacy {
                        start,
                        cleanup,
                        status,
                    } => (start.clone(), cleanup.clone(), status.clone()),
                    LocalExecution::Process(_) => ("[structured process]".into(), None, None),
                    LocalExecution::Unresolved => {
                        ("[unresolved local execution]".into(), None, None)
                    }
                };
                Some((
                    service.id.clone(),
                    HandyCommand {
                        id: service.id.clone(),
                        project_id: service.project_id.clone(),
                        name: service.name.clone(),
                        command,
                        cwd: service.cwd.clone(),
                        stop_command,
                        status_command,
                    },
                ))
            })
            .collect();
        Config {
            schema_version: 1,
            projects,
            commands,
            groups: self
                .definitions
                .recipes
                .clone()
                .into_iter()
                .collect::<HashMap<_, _>>(),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.schema_version != CONFIG_VERSION || self.revision == 0 {
            return Err("Unsupported definition document version or revision".into());
        }
        if self
            .definitions
            .portable_project_roots
            .iter()
            .any(|(project, slot)| {
                !self.definitions.projects.contains_key(project)
                    || slot.as_ref().is_some_and(|slot| {
                        self.local.portable_slots.get(slot).is_none_or(|entry| {
                            entry.kind != crate::portable::SlotKind::ProjectRoot
                        })
                    })
            })
            || self
                .local
                .portable_slots
                .iter()
                .any(|(id, slot)| id != &slot.id || !self.definitions.binding_slots.contains(id))
            || self
                .local
                .portable_slot_links
                .keys()
                .any(|id| !self.local.portable_slots.contains_key(id))
            || self
                .local
                .portable_services
                .iter()
                .any(|(service, imported)| {
                    !self.definitions.services.contains_key(service)
                        || imported
                            .slots
                            .iter()
                            .any(|slot| !self.local.portable_slots.contains_key(slot))
                })
        {
            return Err("A portable binding refers to an unknown project, service or slot".into());
        }
        if self
            .local
            .containers
            .iter()
            .any(|(id, binding)| !self.definitions.services.contains_key(id) || !binding.validate())
        {
            return Err("A local container binding has invalid image or service settings".into());
        }
        if self.local.approved_endpoints.len() > crate::approved_endpoints::MAX_ENDPOINTS
            || self
                .local
                .approved_endpoints
                .iter()
                .any(|(id, endpoint)| Uuid::parse_str(id).is_err() || endpoint.validate().is_err())
        {
            return Err("A local endpoint approval is invalid".into());
        }
        if self.local.registry_sources.iter().any(|(id, sources)| {
            !self.local.containers.contains_key(id)
                || sources.len() > 8
                || sources.iter().any(|source| source.validate().is_err())
                || sources
                    .iter()
                    .map(|source| &source.id)
                    .collect::<BTreeSet<_>>()
                    .len()
                    != sources.len()
        }) {
            return Err("Registry sources require a valid configured container service".into());
        }
        for (id, project) in &self.definitions.projects {
            if id != &project.id || !self.definitions.binding_slots.contains(id) {
                return Err("A project does not match its key or declared root slot".into());
            }
        }
        for (id, service) in &self.definitions.services {
            if id != &service.id || !self.local.execution.contains_key(id) {
                return Err("A service does not match its key or local execution".into());
            }
            for slot in std::iter::once(&service.root_slot).chain(&service.required_bindings) {
                if !self.definitions.binding_slots.contains(slot) {
                    return Err(format!("Unknown binding slot '{slot}'"));
                }
            }
            if service
                .required_bindings
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                != service.required_bindings.len()
            {
                return Err("A service declares the same required binding twice".into());
            }
        }
        for (id, group) in &self.definitions.recipes {
            if id != &group.id {
                return Err("A recipe does not match its key".into());
            }
        }
        if self
            .local
            .roots
            .keys()
            .any(|id| !self.definitions.binding_slots.contains(id))
            || self
                .local
                .execution
                .keys()
                .any(|id| !self.definitions.services.contains_key(id))
        {
            return Err("A local binding or execution record lacks a definition".into());
        }
        for record in self.local.execution.values() {
            if record.execution_revision == 0
                || record.execution_revision > self.revision
                || record
                    .approved_revision
                    .is_some_and(|approved| approved != record.execution_revision)
            {
                return Err("An execution review does not match its revision".into());
            }
            if let LocalExecution::Process(process) = &record.execution {
                validate_process(process).map_err(|error| error.message)?;
            }
        }
        self.validate_compatibility(&self.compatibility_view())?;
        Ok(())
    }

    pub(crate) fn validate_compatibility(&self, config: &Config) -> Result<(), String> {
        config.validate_with_unbound_projects(|id| {
            self.definitions.portable_project_roots.contains_key(id)
        })
    }

    pub(crate) fn inspect(&self, target: &DefinitionRef) -> Result<Value, AppError> {
        let missing = || AppError::new("TARGET_NOT_FOUND", "Unknown definition ID");
        match target.kind {
            DefinitionKind::Service => {
                let service = self
                    .definitions
                    .services
                    .get(&target.id)
                    .ok_or_else(missing)?;
                let record = &self.local.execution[&target.id];
                Ok(json!({
                    "kind": "service",
                    "id": service.id,
                    "projectId": service.project_id,
                    "name": service.name,
                    "cwd": service.cwd,
                    "rootSlot": service.root_slot,
                    "requiredBindings": service.required_bindings,
                    "executionKind": match record.execution { LocalExecution::Legacy { .. } => "legacy", LocalExecution::Process(_) => "process", LocalExecution::Unresolved => "unresolved" },
                    "executionRevision": record.execution_revision,
                    "approved": record.approved(),
                    "missingBindings": self.missing_bindings(service),
                }))
            }
            DefinitionKind::Recipe => {
                let recipe = self
                    .definitions
                    .recipes
                    .get(&target.id)
                    .ok_or_else(missing)?;
                Ok(
                    json!({"kind":"recipe","id":recipe.id,"name":recipe.name,"targets":recipe.targets}),
                )
            }
        }
    }

    pub(crate) fn edit(
        &self,
        change: DefinitionChange,
        actor: &Actor,
    ) -> Result<(Self, DefinitionRef), AppError> {
        self.edit_inner(change, actor, false)
    }

    pub(crate) fn edit_explicit_recipe(
        &self,
        recipe: Group,
        actor: &Actor,
    ) -> Result<(Self, DefinitionRef), AppError> {
        self.edit_inner(
            DefinitionChange::Recipe {
                id: Some(recipe.id),
                name: Some(recipe.name),
                targets: Some(recipe.targets),
            },
            actor,
            true,
        )
    }

    fn edit_inner(
        &self,
        change: DefinitionChange,
        actor: &Actor,
        allow_new_recipe_id: bool,
    ) -> Result<(Self, DefinitionRef), AppError> {
        let mut next = self.clone();
        next.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("Configuration revision exhausted"))?;
        let target = match change {
            DefinitionChange::Service {
                id,
                project_id,
                name,
                cwd,
                root_slot,
                required_bindings,
                execution,
            } => {
                let supplied_id = id.is_some();
                let id = definition_id(id)?;
                let previous = self.definitions.services.get(&id);
                if supplied_id && previous.is_none() && actor.kind != "ui" {
                    return Err(AppError::new(
                        "TARGET_NOT_FOUND",
                        "Unknown service definition",
                    ));
                }
                let original_execution = self.local.execution.get(&id);
                let owner = project_id
                    .as_ref()
                    .or_else(|| previous.map(|service| &service.project_id))
                    .ok_or_else(|| invalid("A service requires a projectId"))?;
                if !next.definitions.projects.contains_key(owner) {
                    return Err(invalid("The owning project does not exist"));
                }
                if previous.is_some_and(|service| service.project_id != *owner) {
                    return Err(invalid("A service's owning project cannot change"));
                }
                let name = name
                    .or_else(|| previous.map(|service| service.name.clone()))
                    .ok_or_else(|| invalid("A service requires a name"))?;
                validate_name(&name)?;
                let service = ServiceDefinition {
                    id: id.clone(),
                    project_id: owner.clone(),
                    name,
                    cwd: cwd
                        .or_else(|| previous.map(|service| service.cwd.clone()))
                        .unwrap_or_else(|| ".".into()),
                    root_slot: root_slot
                        .or_else(|| previous.map(|service| service.root_slot.clone()))
                        .unwrap_or_else(|| owner.clone()),
                    required_bindings: required_bindings
                        .or_else(|| previous.map(|service| service.required_bindings.clone()))
                        .unwrap_or_default(),
                };
                validate_relative_path(&service.cwd)?;
                let location_changed = previous.is_none_or(|old| {
                    old.cwd != service.cwd
                        || old.root_slot != service.root_slot
                        || old.required_bindings != service.required_bindings
                });
                let next_execution = match execution {
                    Some(execution) => {
                        validate_process(&execution)?;
                        LocalExecution::Process(execution)
                    }
                    None => original_execution
                        .map(|record| record.execution.clone())
                        .ok_or_else(|| {
                            invalid("A new service requires a structured execution definition")
                        })?,
                };
                if matches!(next_execution, LocalExecution::Legacy { .. })
                    && service.root_slot != *owner
                {
                    return Err(invalid("A legacy command uses its project root; choose structured execution for a different root slot"));
                }
                if location_changed
                    || original_execution.is_none_or(|record| record.execution != next_execution)
                {
                    next.local.execution.insert(
                        id.clone(),
                        ExecutionRecord::new(
                            next_execution,
                            &actor.kind,
                            next.revision,
                            actor.kind == "ui" && !next.local.portable_services.contains_key(&id),
                        ),
                    );
                }
                next.definitions.services.insert(id.clone(), service);
                if previous.is_none() {
                    next.definitions
                        .projects
                        .get_mut(owner)
                        .unwrap()
                        .service_ids
                        .push(id.clone());
                }
                DefinitionRef {
                    kind: DefinitionKind::Service,
                    id,
                }
            }
            DefinitionChange::Recipe { id, name, targets } => {
                let supplied_id = id.is_some();
                let id = definition_id(id)?;
                let previous = self.definitions.recipes.get(&id);
                if supplied_id && previous.is_none() && actor.kind != "ui" && !allow_new_recipe_id {
                    return Err(AppError::new(
                        "TARGET_NOT_FOUND",
                        "Unknown recipe definition",
                    ));
                }
                let name = name
                    .or_else(|| previous.map(|recipe| recipe.name.clone()))
                    .ok_or_else(|| invalid("A recipe requires a name"))?;
                validate_name(&name)?;
                let targets = targets
                    .or_else(|| previous.map(|recipe| recipe.targets.clone()))
                    .unwrap_or_default();
                if previous.is_none_or(|recipe| recipe.targets != targets)
                    && targets
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        != targets.len()
                {
                    return Err(invalid("A recipe cannot contain duplicate targets"));
                }
                next.definitions.recipes.insert(
                    id.clone(),
                    Group {
                        id: id.clone(),
                        name,
                        targets,
                    },
                );
                DefinitionRef {
                    kind: DefinitionKind::Recipe,
                    id,
                }
            }
        };
        next.validate().map_err(invalid)?;
        if target.kind == DefinitionKind::Service
            && next.local.execution[&target.id].execution_revision == next.revision
        {
            next.validate_service_paths(&target.id)?;
        }
        Ok((next, target))
    }

    pub(crate) fn runtime_definitions(&self) -> BTreeMap<String, RuntimeDefinition> {
        self.definitions
            .services
            .iter()
            .map(|(id, service)| {
                let record = &self.local.execution[id];
                let settings = if matches!(record.execution, LocalExecution::Unresolved) {
                    RuntimeDefinition::Blocked("BINDING_UNRESOLVED")
                } else if !self.portable_process_runtime_allowed(id) {
                    RuntimeDefinition::Blocked("BINDING_UNRESOLVED")
                } else if !record.approved() {
                    RuntimeDefinition::Blocked("EXECUTION_UNAPPROVED")
                } else if !self.missing_bindings(service).is_empty() {
                    RuntimeDefinition::Blocked("BINDING_UNRESOLVED")
                } else {
                    match &record.execution {
                        LocalExecution::Legacy { .. }
                            if record.origin == "mcp"
                                || self.local.portable_services.contains_key(id) =>
                        {
                            match self.local.approved_roots.get(&service.root_slot) {
                                Some(approved_root) => RuntimeDefinition::ReviewedLegacy {
                                    root: PathBuf::from(&self.local.roots[&service.root_slot]),
                                    approved_root: approved_root.clone(),
                                    cwd: PathBuf::from(&service.cwd),
                                },
                                None => RuntimeDefinition::Blocked("ROOT_UNAPPROVED"),
                            }
                        }
                        LocalExecution::Legacy { .. } => RuntimeDefinition::Legacy,
                        LocalExecution::Unresolved => {
                            RuntimeDefinition::Blocked("BINDING_UNRESOLVED")
                        }
                        LocalExecution::Process(process) => {
                            match self.local.approved_roots.get(&service.root_slot) {
                                Some(approved_root) => RuntimeDefinition::Process {
                                    root: PathBuf::from(&self.local.roots[&service.root_slot]),
                                    approved_root: approved_root.clone(),
                                    cwd: PathBuf::from(&service.cwd),
                                    execution: process.clone(),
                                },
                                None => RuntimeDefinition::Blocked("ROOT_UNAPPROVED"),
                            }
                        }
                    }
                };
                (id.clone(), settings)
            })
            .collect()
    }

    pub(crate) fn missing_bindings(&self, service: &ServiceDefinition) -> Vec<String> {
        self.missing_bindings_for_lab(service, crate::instance::DEFAULT_LAB_ID)
    }

    pub(crate) fn missing_bindings_for_lab(
        &self,
        service: &ServiceDefinition,
        lab_id: &str,
    ) -> Vec<String> {
        if let Some(imported) = self.local.portable_services.get(&service.id) {
            let mut missing: BTreeSet<_> = imported
                .slots
                .iter()
                .filter(|slot| {
                    self.local.portable_slots.get(*slot).is_none_or(|slot| {
                        !self.portable_slot_resolved_in_lab(&service.id, slot, lab_id)
                    })
                })
                .cloned()
                .collect();
            if matches!(imported.launch, LaunchSpec::Local { .. })
                && !self.local.approved_roots.contains_key(&service.root_slot)
                && self
                    .definitions
                    .portable_project_roots
                    .get(&service.project_id)
                    .is_none_or(Option::is_none)
            {
                missing.insert(service.root_slot.clone());
            }
            return missing.into_iter().collect();
        }
        std::iter::once(&service.root_slot)
            .chain(&service.required_bindings)
            .filter(|slot| !self.local.roots.contains_key(*slot))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn validate_service_paths(&self, id: &str) -> Result<Option<PathBuf>, AppError> {
        let service = &self.definitions.services[id];
        let Some(root) = self.local.roots.get(&service.root_slot) else {
            return Ok(None);
        };
        let approved_root = self
            .local
            .approved_roots
            .get(&service.root_slot)
            .ok_or_else(|| invalid("The configured root has no approved local folder"))?;
        contained_directory(Path::new(root), approved_root, Path::new(&service.cwd)).map(Some)
    }

    pub(crate) fn definition_targets(
        &self,
        target: &DefinitionRef,
    ) -> Result<Vec<String>, AppError> {
        let kind = match target.kind {
            DefinitionKind::Service => TargetKind::Command,
            DefinitionKind::Recipe => TargetKind::Group,
        };
        let mut service_ids: Vec<_> = self
            .compatibility_view()
            .resolve(&TargetRef {
                kind,
                id: target.id.clone(),
            })?
            .into_iter()
            .collect();
        service_ids.sort();
        Ok(service_ids)
    }
}

fn definition_id(id: Option<String>) -> Result<String, AppError> {
    match id {
        Some(id) if !id.is_empty() && id.len() <= 512 && crate::security::safe_routing_id(&id) => {
            Ok(id)
        }
        Some(_) => Err(invalid("Invalid definition ID")),
        None => Ok(Uuid::new_v4().to_string()),
    }
}

fn validate_name(value: &str) -> Result<(), AppError> {
    if value.trim().is_empty()
        || value.len() > 512
        || value.chars().any(char::is_control)
        || contains_redaction(value)
    {
        return Err(invalid(
            "Definition names must be non-empty and cannot contain a redaction marker",
        ));
    }
    Ok(())
}

fn validate_relative_path(value: &str) -> Result<(), AppError> {
    if contains_redaction(value)
        || value.contains('\0')
        || Path::new(value).components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(invalid(
            "Working directories must stay inside their declared root",
        ));
    }
    Ok(())
}

fn contained_directory(
    root: &Path,
    approved_root: &Path,
    relative: &Path,
) -> Result<PathBuf, AppError> {
    let root = root
        .canonicalize()
        .map_err(|_| invalid("The approved root is unavailable"))?;
    if root != approved_root {
        return Err(invalid(
            "The configured root no longer resolves to its approved local folder",
        ));
    }
    let cwd = root
        .join(relative)
        .canonicalize()
        .map_err(|_| invalid("The service working directory is unavailable"))?;
    if !cwd.is_dir() || !cwd.starts_with(&root) {
        return Err(invalid(
            "The working directory resolves outside its approved root",
        ));
    }
    Ok(cwd)
}

fn validate_process(execution: &ProcessExecution) -> Result<(), AppError> {
    for command in std::iter::once(&execution.start)
        .chain(&execution.status)
        .chain(&execution.cleanup)
    {
        if command.executable.trim().is_empty()
            || command.executable.len() > 4096
            || command.executable.contains('\0')
            || contains_redaction(&command.executable)
            || command.args.len() > 256
            || command
                .args
                .iter()
                .any(|arg| arg.len() > 8192 || arg.contains('\0') || contains_redaction(arg))
        {
            return Err(invalid(
                "Executable and argument values must be valid local process inputs",
            ));
        }
    }
    Ok(())
}

fn contains_redaction(value: &str) -> bool {
    [
        "[redacted]",
        "[legacy shell text withheld]",
        "[structured process]",
    ]
    .iter()
    .any(|marker| value.contains(marker))
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new("VALIDATION_ERROR", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_a_declared_but_unbound_slot_and_rejects_unknown_slots() {
        let mut document = DefinitionDocument::from_v1(Config::empty());
        let project = Project {
            id: "project".into(),
            name: "Project".into(),
            base_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            command_ids: vec!["service".into()],
        };
        let command = HandyCommand {
            id: "service".into(),
            project_id: project.id.clone(),
            name: "Service".into(),
            command: "legacy".into(),
            cwd: ".".into(),
            stop_command: None,
            status_command: None,
        };
        document.sync_desktop_config(
            Config {
                schema_version: 1,
                projects: HashMap::from([(project.id.clone(), project)]),
                commands: HashMap::from([(command.id.clone(), command)]),
                groups: HashMap::new(),
            },
            2,
        );
        document
            .definitions
            .binding_slots
            .insert("database-root".into());
        let update = |root_slot: &str| DefinitionChange::Service {
            id: Some("service".into()),
            project_id: None,
            name: None,
            cwd: None,
            root_slot: Some(root_slot.into()),
            required_bindings: None,
            execution: Some(ProcessExecution {
                start: Program {
                    executable: "fixture".into(),
                    args: Vec::new(),
                },
                status: None,
                cleanup: None,
            }),
        };
        let (updated, _) = document
            .edit(update("database-root"), &Actor::agent())
            .unwrap();
        assert_eq!(
            updated.missing_bindings(&updated.definitions.services["service"]),
            ["database-root"]
        );
        assert!(updated.validate_service_paths("service").unwrap().is_none());
        let error = document
            .edit(update("unknown-root"), &Actor::agent())
            .unwrap_err();
        assert!(error.message.contains("Unknown binding slot"));
    }
}
