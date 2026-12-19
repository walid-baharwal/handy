use super::*;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReuseChoice {
    pub bundle_id: String,
    pub local_id: String,
}

/// Local identity and compatibility shapes only. These projections must not
/// dereference credentials, launch slots, or endpoint values.
#[derive(Default)]
pub struct ExistingDefinitions {
    pub projects: BTreeMap<String, PortableProject>,
    pub services: BTreeMap<String, PortableService>,
    pub recipes: BTreeMap<String, PortableRecipe>,
    pub slots: BTreeMap<String, BindingSlot>,
    pub resolved_slots: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordKind {
    Project,
    Service,
    Recipe,
    Binding,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEntry {
    pub kind: RecordKind,
    pub bundle_id: String,
    pub local_id: String,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPlan {
    pub mapping: BTreeMap<String, String>,
    pub additions: Vec<ImportEntry>,
    pub reused: Vec<ImportEntry>,
    pub missing_bindings: Vec<BindingSlot>,
}

impl ExistingDefinitions {
    fn local_ids(&self) -> BTreeSet<String> {
        self.projects
            .keys()
            .chain(self.services.keys())
            .chain(self.recipes.keys())
            .chain(self.slots.keys())
            .cloned()
            .collect()
    }
}

pub fn preview_import(
    bundle: &PortableBundle,
    existing: &ExistingDefinitions,
    choices: &[ReuseChoice],
) -> Result<ImportPlan, PortableError> {
    make_import_plan(bundle, existing, choices, || {
        uuid::Uuid::new_v4().to_string()
    })
}

fn make_import_plan(
    bundle: &PortableBundle,
    existing: &ExistingDefinitions,
    choices: &[ReuseChoice],
    mut new_id: impl FnMut() -> String,
) -> Result<ImportPlan, PortableError> {
    bundle.validate()?;
    if choices.len() > MAX_RECORDS {
        return Err(PortableError::LimitsExceeded);
    }
    let mut reuse = BTreeMap::new();
    let mut reused_local_ids = BTreeSet::new();
    for choice in choices {
        if !safe_id(&choice.bundle_id)
            || choice.local_id.is_empty()
            || !safe_routing_id(&choice.local_id)
            || reuse
                .insert(choice.bundle_id.as_str(), choice.local_id.as_str())
                .is_some()
            || !reused_local_ids.insert(choice.local_id.as_str())
        {
            return Err(PortableError::ReuseConflict);
        }
    }

    let mut reserved = existing.local_ids();
    let ids = bundle
        .projects
        .iter()
        .map(|project| (RecordKind::Project, &project.id, &project.name))
        .chain(
            bundle
                .services
                .iter()
                .map(|service| (RecordKind::Service, &service.id, &service.name)),
        )
        .chain(
            bundle
                .recipes
                .iter()
                .map(|recipe| (RecordKind::Recipe, &recipe.id, &recipe.name)),
        )
        .chain(
            bundle
                .slots
                .iter()
                .map(|slot| (RecordKind::Binding, &slot.id, &slot.name)),
        );
    let mut plan = ImportPlan {
        mapping: BTreeMap::new(),
        additions: Vec::new(),
        reused: Vec::new(),
        missing_bindings: Vec::new(),
    };
    for (kind, id, name) in ids {
        let (local, reuse_requested) = if let Some(local) = reuse.remove(id.as_str()) {
            (local.to_owned(), true)
        } else {
            let local = (0..4)
                .map(|_| new_id())
                .find(|value| reserved.insert(value.clone()))
                .ok_or(PortableError::ReuseConflict)?;
            (local, false)
        };
        plan.mapping.insert(id.clone(), local.clone());
        let target = ImportEntry {
            kind,
            bundle_id: id.clone(),
            local_id: local,
            name: name.clone(),
        };
        if reuse_requested {
            plan.reused.push(target);
        } else {
            plan.additions.push(target);
        }
    }
    if !reuse.is_empty() {
        return Err(PortableError::ReuseConflict);
    }
    for target in &plan.reused {
        if !compatible(bundle, existing, target, &plan.mapping)? {
            return Err(PortableError::ReuseConflict);
        }
    }
    let additions: BTreeSet<_> = plan
        .additions
        .iter()
        .map(|entry| entry.bundle_id.as_str())
        .collect();
    let new_requirements: BTreeSet<_> = bundle
        .projects
        .iter()
        .filter(|project| additions.contains(project.id.as_str()))
        .filter_map(|project| project.root_slot.as_deref())
        .chain(
            bundle
                .services
                .iter()
                .filter(|service| additions.contains(service.id.as_str()))
                .flat_map(PortableService::slot_ids),
        )
        .collect();
    plan.missing_bindings.extend(
        bundle
            .slots
            .iter()
            .filter(|slot| {
                new_requirements.contains(slot.id.as_str())
                    || !existing.resolved_slots.contains(&plan.mapping[&slot.id])
            })
            .cloned(),
    );
    plan.additions.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    plan.reused.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    plan.missing_bindings.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(plan)
}

fn compatible(
    bundle: &PortableBundle,
    existing: &ExistingDefinitions,
    target: &ImportEntry,
    mapping: &BTreeMap<String, String>,
) -> Result<bool, PortableError> {
    let portable = target.bundle_id.as_str();
    let local = target.local_id.as_str();
    let mapped = |id: &str| mapping[id].as_str();
    Ok(match target.kind {
        RecordKind::Project => {
            let source = bundle
                .projects
                .iter()
                .find(|row| row.id == portable)
                .unwrap();
            let Some(current) = existing.projects.get(local) else {
                return Ok(false);
            };
            source.root_slot.as_deref().map(mapped) == current.root_slot.as_deref()
                && source
                    .members
                    .iter()
                    .map(|id| mapped(id))
                    .eq(current.members.iter().map(String::as_str))
        }
        RecordKind::Service => {
            let mut source = bundle
                .services
                .iter()
                .find(|row| row.id == portable)
                .unwrap()
                .clone();
            let Some(current) = existing.services.get(local) else {
                return Ok(false);
            };
            source.id.clone_from(&current.id);
            source.name.clone_from(&current.name);
            source.project_id = mapped(&source.project_id).into();
            for binding in &mut source.bindings {
                *binding = mapped(binding).into();
            }
            for edge in &mut source.dependencies {
                edge.service_id = mapped(&edge.service_id).into();
            }
            match &mut source.launch {
                LaunchSpec::Local { launch_slot } => *launch_slot = mapped(launch_slot).into(),
                LaunchSpec::PublishedContainer { engine_slot, .. } => {
                    *engine_slot = mapped(engine_slot).into()
                }
                LaunchSpec::BoundContainer {
                    image_slot,
                    engine_slot,
                } => {
                    *image_slot = mapped(image_slot).into();
                    *engine_slot = mapped(engine_slot).into();
                }
                LaunchSpec::ComposeService {
                    source_slot,
                    engine_slot,
                    ..
                } => {
                    *source_slot = mapped(source_slot).into();
                    *engine_slot = mapped(engine_slot).into();
                }
                LaunchSpec::ApprovedEndpoint { endpoint_slot } => {
                    *endpoint_slot = mapped(endpoint_slot).into()
                }
            }
            if let Some(
                ProbeSpec::Tcp { slot } | ProbeSpec::Http { slot } | ProbeSpec::Local { slot },
            ) = &mut source.probe
            {
                *slot = mapped(slot).into();
            }
            let mut current = current.clone();
            for service in [&mut source, &mut current] {
                service.bindings.sort();
                service
                    .dependencies
                    .sort_by(|a, b| a.service_id.cmp(&b.service_id));
            }
            source == current
        }
        RecordKind::Recipe => {
            let source = bundle
                .recipes
                .iter()
                .find(|row| row.id == portable)
                .unwrap();
            let Some(current) = existing.recipes.get(local) else {
                return Ok(false);
            };
            source
                .targets
                .iter()
                .map(|target| (target.kind, mapped(&target.id)))
                .eq(current
                    .targets
                    .iter()
                    .map(|target| (target.kind, target.id.as_str())))
        }
        RecordKind::Binding => {
            let source = bundle.slots.iter().find(|row| row.id == portable).unwrap();
            existing
                .slots
                .get(local)
                .is_some_and(|current| current.kind == source.kind)
        }
    })
}
