// This file is an application submodule so it can read the owner-held definition view.
use super::{parse_instance_id, AppError, HandyApplication};
use crate::definitions::DefinitionDocument;
use crate::dependency_graph::{DependencyCondition as LocalCondition, ReadinessProbe};
use crate::execution_bindings::image_catalog_app::ImageArtifactRef;
use crate::model::{TargetKind as LocalKind, TargetRef as LocalTarget};
use crate::portable::{
    portable_repository, project_export, BindingSlot, DependencyCondition, DependencyEdge,
    ExistingDefinitions, LaunchSpec, PortableBundle, PortableError, PortableExportPreview,
    PortableExportRequest, PortableProject, PortableRecipe, PortableService, ProbeSpec,
    PublishedImage, SlotKind, TargetKind, TargetRef, CONTAINER_INPUT_SLOTS, PORTABLE_VERSION,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Default)]
struct Selection {
    projects: BTreeSet<String>,
    services: BTreeSet<String>,
    recipes: BTreeSet<String>,
}

fn portable_error(error: PortableError) -> AppError {
    AppError::new(error.code(), error.message())
}

fn target_missing() -> AppError {
    AppError::new(
        "TARGET_NOT_FOUND",
        "Choose a saved project, service or recipe",
    )
}

fn local_target(target: &TargetRef) -> LocalTarget {
    LocalTarget {
        id: target.id.clone(),
        kind: match target.kind {
            TargetKind::Project => LocalKind::Project,
            TargetKind::Service => LocalKind::Command,
            TargetKind::Recipe => LocalKind::Group,
        },
    }
}

fn portable_target(target: &LocalTarget) -> TargetRef {
    TargetRef {
        id: target.id.clone(),
        kind: match target.kind {
            LocalKind::Project => TargetKind::Project,
            LocalKind::Command => TargetKind::Service,
            LocalKind::Group => TargetKind::Recipe,
        },
    }
}

fn selection(document: &DefinitionDocument, target: LocalTarget) -> Result<Selection, AppError> {
    let definitions = &document.definitions;
    let mut found = Selection::default();
    let mut expanded_projects = BTreeSet::new();
    let mut pending = VecDeque::from([target]);
    while let Some(target) = pending.pop_front() {
        match target.kind {
            LocalKind::Project if expanded_projects.insert(target.id.clone()) => {
                let project = definitions
                    .projects
                    .get(&target.id)
                    .ok_or_else(target_missing)?;
                found.projects.insert(target.id);
                pending.extend(project.service_ids.iter().map(|id| LocalTarget {
                    kind: LocalKind::Command,
                    id: id.clone(),
                }));
            }
            LocalKind::Command if found.services.insert(target.id.clone()) => {
                let service = definitions
                    .services
                    .get(&target.id)
                    .ok_or_else(target_missing)?;
                found.projects.insert(service.project_id.clone());
                if let Some(policy) = definitions.readiness.get(&target.id) {
                    pending.extend(policy.dependencies.iter().map(|dependency| LocalTarget {
                        kind: LocalKind::Command,
                        id: dependency.service_id.clone(),
                    }));
                }
            }
            LocalKind::Group if found.recipes.insert(target.id.clone()) => {
                let recipe = definitions
                    .recipes
                    .get(&target.id)
                    .ok_or_else(target_missing)?;
                pending.extend(recipe.targets.iter().cloned());
            }
            _ => {}
        }
    }
    Ok(found)
}

struct Catalog<'a> {
    document: &'a DefinitionDocument,
    selected_recipe: Option<&'a str>,
    slots: BTreeMap<String, BindingSlot>,
}

impl Catalog<'_> {
    fn slot(&mut self, kind: SlotKind, label: &str, key: String) -> String {
        self.slots
            .entry(key.clone())
            .or_insert_with(|| BindingSlot {
                id: key.clone(),
                name: label.into(),
                kind,
            });
        key
    }

    fn endpoint_slot(&mut self, endpoint_id: &str) -> String {
        self.slot(
            SlotKind::ApprovedEndpoint,
            "Approved endpoint",
            format!("endpoint:{endpoint_id}"),
        )
    }

    fn imported_slot(&mut self, id: &str) -> Result<String, AppError> {
        let slot = self
            .document
            .local
            .portable_slots
            .get(id)
            .ok_or_else(|| portable_error(PortableError::InvalidReference))?;
        self.slots.insert(id.into(), slot.clone());
        Ok(id.into())
    }

    fn project(&mut self, id: &str, found: &Selection) -> Result<PortableProject, AppError> {
        let document = self.document;
        let project = document
            .definitions
            .projects
            .get(id)
            .ok_or_else(target_missing)?;
        let members = project
            .service_ids
            .iter()
            .filter(|member| found.services.contains(*member))
            .cloned()
            .collect();
        let root_slot = if let Some(id) = document.definitions.portable_project_roots.get(id) {
            id.as_deref().map(|id| self.imported_slot(id)).transpose()?
        } else {
            Some(self.slot(
                SlotKind::ProjectRoot,
                "Project folder",
                format!("root:{id}"),
            ))
        };
        Ok(PortableProject {
            id: id.into(),
            name: project.name.clone(),
            members,
            root_slot,
        })
    }

    fn service(&mut self, id: &str) -> Result<PortableService, AppError> {
        let document = self.document;
        let service = document
            .definitions
            .services
            .get(id)
            .ok_or_else(target_missing)?;
        let policy = document.definitions.readiness.get(id);
        let dependencies = policy
            .map(|policy| {
                policy
                    .dependencies
                    .iter()
                    .map(|dependency| DependencyEdge {
                        service_id: dependency.service_id.clone(),
                        condition: match dependency.condition {
                            LocalCondition::Started => DependencyCondition::Started,
                            LocalCondition::Ready => DependencyCondition::Ready,
                            LocalCondition::Completed => DependencyCondition::Completed,
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(imported) = document.local.portable_services.get(id) {
            let projected = PortableService {
                id: id.into(),
                project_id: service.project_id.clone(),
                name: service.name.clone(),
                cwd: service.cwd.clone(),
                launch: imported.launch.clone(),
                one_shot: policy.is_some_and(|policy| policy.one_shot),
                dependencies,
                probe: imported.probe.clone(),
                bindings: imported.bindings.clone(),
            };
            for slot in projected.slot_ids() {
                self.imported_slot(slot)?;
            }
            return Ok(projected);
        }
        let typed_compose = document
            .local
            .containers
            .get(id)
            .is_some_and(|binding| binding.compose.is_some());
        let selected_worktree = if typed_compose {
            // ComposeSource carries the locally approved file/worktree
            // requirement. The original source binding ID is never exported.
            None
        } else {
            self.selected_recipe
                .and_then(|recipe| document.local.bindings.recipes.get(recipe))
                .and_then(|bindings| bindings.get(&service.root_slot))
                .or_else(|| document.local.bindings.services.get(id))
        };
        let mut bindings = Vec::new();
        if let Some(binding) =
            selected_worktree.and_then(|id| document.local.bindings.worktrees.get(id))
        {
            bindings.push(self.slot(
                SlotKind::Worktree,
                "Approved worktree",
                format!("worktree:{}", binding.id),
            ));
            if !binding.environment.is_empty() {
                bindings.push(self.slot(
                    SlotKind::Environment,
                    "Local environment",
                    format!("worktree-env:{}", binding.id),
                ));
            }
        } else if service.root_slot != service.project_id {
            bindings.push(self.slot(
                SlotKind::ProjectRoot,
                "Additional local root",
                format!("root:{}", service.root_slot),
            ));
        }
        for slot in &service.required_bindings {
            bindings.push(self.slot(
                SlotKind::ProjectRoot,
                "Additional local root",
                format!("root:{slot}"),
            ));
        }
        if let Some(policy) = policy {
            for (index, _) in policy.ports.iter().enumerate() {
                bindings.push(self.slot(
                    SlotKind::Port,
                    "Local port assignment",
                    format!("port:{index}:{id}"),
                ));
            }
        }
        if document.local.containers.contains_key(id)
            && !matches!(
                policy.and_then(|policy| policy.probe.as_ref()),
                Some(ReadinessProbe::Remote { .. })
            )
        {
            // Logical requirements survive export, while all source lab identities
            // and settings stay local. Use the largest explicit count for each role.
            let configured: Vec<_> = document
                .local
                .container_settings
                .keys()
                .filter_map(|key| parse_instance_id(key).ok())
                .filter(|key| key.command_id() == id)
                .collect();
            for (kind, label) in CONTAINER_INPUT_SLOTS {
                let maximum = configured
                    .iter()
                    .map(|key| document.container_input_slot_count(key, kind))
                    .max()
                    .unwrap_or(0);
                bindings.extend((0..maximum).map(|index| {
                    self.slot(
                        kind,
                        label,
                        format!("container-input:{kind:?}:{index}:{id}"),
                    )
                }));
            }
        }
        bindings.sort();
        bindings.dedup();
        let (launch, probe) = if let Some(ReadinessProbe::Remote { endpoint_id }) =
            policy.and_then(|policy| policy.probe.as_ref())
        {
            let endpoint_slot = self.endpoint_slot(endpoint_id);
            (
                LaunchSpec::ApprovedEndpoint {
                    endpoint_slot: endpoint_slot.clone(),
                },
                Some(ProbeSpec::Http {
                    slot: endpoint_slot,
                }),
            )
        } else {
            let launch = if let Some(binding) = document.local.containers.get(id) {
                let engine_slot = self.slot(
                    SlotKind::DockerEngine,
                    "Approved local container engine",
                    format!("engine:{id}"),
                );
                if binding.compose.is_some() {
                    let image = match &binding.artifact {
                        ImageArtifactRef::Published {
                            repository,
                            digest,
                            platform,
                        } if portable_repository(repository) => Some(PublishedImage {
                            repository: repository.clone(),
                            digest: digest.clone(),
                            platform: platform.clone(),
                        }),
                        _ => None,
                    };
                    LaunchSpec::ComposeService {
                        image,
                        engine_slot,
                        source_slot: self.slot(
                            SlotKind::ComposeSource,
                            "Approved local Compose service",
                            format!("compose:{id}"),
                        ),
                    }
                } else {
                    match &binding.artifact {
                        ImageArtifactRef::Published {
                            repository,
                            digest,
                            platform,
                        } if portable_repository(repository) => LaunchSpec::PublishedContainer {
                            image: PublishedImage {
                                repository: repository.clone(),
                                digest: digest.clone(),
                                platform: platform.clone(),
                            },
                            engine_slot,
                        },
                        _ => LaunchSpec::BoundContainer {
                            image_slot: self.slot(
                                SlotKind::ContainerImage,
                                "Local immutable image",
                                format!("image:{id}"),
                            ),
                            engine_slot,
                        },
                    }
                }
            } else {
                LaunchSpec::Local {
                    launch_slot: self.slot(
                        SlotKind::LocalLaunch,
                        "Local launch settings",
                        format!("launch:{id}"),
                    ),
                }
            };
            let probe = match policy.and_then(|policy| policy.probe.as_ref()) {
                Some(ReadinessProbe::Http { endpoint_id }) => Some(ProbeSpec::Http {
                    slot: self.endpoint_slot(endpoint_id),
                }),
                Some(ReadinessProbe::Tcp { .. }) => Some(ProbeSpec::Tcp {
                    slot: self.slot(
                        SlotKind::TcpEndpoint,
                        "Local TCP readiness address",
                        format!("tcp:{id}"),
                    ),
                }),
                Some(ReadinessProbe::Command) => Some(ProbeSpec::Local {
                    slot: self.slot(
                        SlotKind::LocalProbe,
                        "Local readiness check",
                        format!("probe:{id}"),
                    ),
                }),
                _ => None,
            };
            (launch, probe)
        };
        let cwd = if matches!(&launch, LaunchSpec::ApprovedEndpoint { .. }) {
            ".".into()
        } else {
            service.cwd.clone()
        };
        Ok(PortableService {
            id: id.into(),
            project_id: service.project_id.clone(),
            name: service.name.clone(),
            cwd,
            launch,
            one_shot: policy.is_some_and(|policy| policy.one_shot),
            dependencies,
            probe,
            bindings,
        })
    }
}

pub(super) fn portable_existing(
    document: &DefinitionDocument,
) -> Result<ExistingDefinitions, AppError> {
    let definitions = &document.definitions;
    let found = Selection {
        projects: definitions.projects.keys().cloned().collect(),
        services: definitions.services.keys().cloned().collect(),
        recipes: definitions.recipes.keys().cloned().collect(),
    };
    let mut catalog = Catalog {
        document,
        selected_recipe: None,
        slots: document.local.portable_slots.clone(),
    };
    let mut existing = ExistingDefinitions::default();
    let mut resolved = BTreeMap::<String, bool>::new();
    for id in &found.projects {
        let project = catalog.project(id, &found)?;
        if let Some(slot_id) = project.root_slot.as_deref() {
            let bound = document.portable_root_resolved(id);
            resolved
                .entry(slot_id.to_owned())
                .and_modify(|value| *value &= bound)
                .or_insert(bound);
        }
        existing.projects.insert(id.clone(), project);
    }
    for id in &found.services {
        let service = catalog.service(id)?;
        for slot_id in service.slot_ids() {
            let bound = document.portable_slot_resolved(id, &catalog.slots[slot_id]);
            resolved
                .entry(slot_id.to_owned())
                .and_modify(|value| *value &= bound)
                .or_insert(bound);
        }
        existing.services.insert(id.clone(), service);
    }
    for id in &found.recipes {
        let recipe = &definitions.recipes[id];
        existing.recipes.insert(
            id.clone(),
            PortableRecipe {
                id: id.clone(),
                name: recipe.name.clone(),
                targets: recipe.targets.iter().map(portable_target).collect(),
            },
        );
    }
    existing.slots = catalog.slots;
    existing.resolved_slots = resolved
        .into_iter()
        .filter_map(|(id, value)| value.then_some(id))
        .collect();
    Ok(existing)
}

impl HandyApplication {
    pub fn export_portable_recipe(
        &self,
        request: PortableExportRequest,
    ) -> Result<PortableExportPreview, AppError> {
        if request.target.kind == TargetKind::Service {
            return Err(portable_error(PortableError::InvalidReference));
        }
        let data = self.data.lock().unwrap();
        if data.unconfirmed_definitions.is_some() {
            return Err(AppError::new(
                "CONFIG_DURABILITY_UNCERTAIN",
                "Handy could not confirm the saved baseline. Resolve the pending definition save before exporting.",
            ));
        }
        // Project the saved definitions only. Runtime selections, launch limits,
        // lab restores and network attachment do not change the shared baseline.
        let document = &data.definitions;
        let found = selection(document, local_target(&request.target))?;
        let mut catalog = Catalog {
            document,
            selected_recipe: (request.target.kind == TargetKind::Recipe)
                .then_some(request.target.id.as_str()),
            slots: BTreeMap::new(),
        };
        let mut projects = Vec::new();
        for id in &found.projects {
            projects.push(catalog.project(id, &found)?);
        }
        let mut services = Vec::new();
        for id in &found.services {
            services.push(catalog.service(id)?);
        }
        let recipes = found
            .recipes
            .iter()
            .map(|id| {
                let recipe = &document.definitions.recipes[id];
                PortableRecipe {
                    id: id.clone(),
                    name: recipe.name.clone(),
                    targets: recipe.targets.iter().map(portable_target).collect(),
                }
            })
            .collect();
        let slots = catalog.slots.into_values().collect();
        let projection = project_export(
            PortableBundle {
                format_version: PORTABLE_VERSION,
                entry: request.target,
                projects,
                services,
                recipes,
                slots,
            },
            &self.runtime.environment,
        )
        .map_err(portable_error)?;
        Ok(PortableExportPreview {
            session_id: self.changes.session_id.clone(),
            config_revision: data.config_revision,
            projection,
        })
    }
}
