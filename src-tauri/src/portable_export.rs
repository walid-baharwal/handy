use super::*;
use crate::security::Environment;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOmission {
    pub kind: RecordKind,
    pub id: String,
    pub message: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProjection {
    pub bundle: PortableBundle,
    pub omissions: Vec<ExportOmission>,
    pub missing_bindings: Vec<BindingSlot>,
}

type IdMap = BTreeMap<(RecordKind, String), String>;

fn mapped(ids: &IdMap, kind: RecordKind, id: &str) -> Result<String, PortableError> {
    ids.get(&(kind, id.to_owned()))
        .cloned()
        .ok_or(PortableError::InvalidReference)
}

fn target_kind(kind: TargetKind) -> RecordKind {
    match kind {
        TargetKind::Project => RecordKind::Project,
        TargetKind::Service => RecordKind::Service,
        TargetKind::Recipe => RecordKind::Recipe,
    }
}

fn assign_ids(
    ids: &mut IdMap,
    kind: RecordKind,
    prefix: &str,
    rows: impl IntoIterator<Item = String>,
) -> Result<(), PortableError> {
    for (index, old) in rows.into_iter().enumerate() {
        if old.is_empty() {
            return Err(PortableError::InvalidId);
        }
        if ids
            .insert((kind, old), format!("{prefix}-{}", index + 1))
            .is_some()
        {
            return Err(PortableError::DuplicateId);
        }
    }
    Ok(())
}

fn keep_label(
    label: &mut String,
    id: &str,
    kind: RecordKind,
    omissions: &mut Vec<ExportOmission>,
    environment: &Environment,
) {
    if environment.redact(label) != *label || !safe_name(label) {
        *label = id.into();
        omissions.push(ExportOmission {
            kind,
            id: id.into(),
            message: "A local display label was omitted",
        });
    }
}

/// Mint bundle-local IDs for a graph already restricted to safe, typed
/// fields. The input uses the owner's IDs internally; none leave this function.
/// The projection includes any prerequisite services and their owning projects.
pub fn project_export(
    mut catalog: PortableBundle,
    environment: &Environment,
) -> Result<ExportProjection, PortableError> {
    if catalog.projects.len() + catalog.services.len() + catalog.recipes.len() + catalog.slots.len()
        > MAX_RECORDS
    {
        return Err(PortableError::LimitsExceeded);
    }
    catalog.sort_records();
    let mut ids = IdMap::new();
    assign_ids(
        &mut ids,
        RecordKind::Project,
        "project",
        catalog.projects.iter().map(|row| row.id.clone()),
    )?;
    assign_ids(
        &mut ids,
        RecordKind::Service,
        "service",
        catalog.services.iter().map(|row| row.id.clone()),
    )?;
    assign_ids(
        &mut ids,
        RecordKind::Recipe,
        "recipe",
        catalog.recipes.iter().map(|row| row.id.clone()),
    )?;
    assign_ids(
        &mut ids,
        RecordKind::Binding,
        "slot",
        catalog.slots.iter().map(|row| row.id.clone()),
    )?;
    let mut omissions = Vec::new();

    catalog.entry.id = mapped(&ids, target_kind(catalog.entry.kind), &catalog.entry.id)?;
    for project in &mut catalog.projects {
        project.id = mapped(&ids, RecordKind::Project, &project.id)?;
        keep_label(
            &mut project.name,
            &project.id,
            RecordKind::Project,
            &mut omissions,
            environment,
        );
        if let Some(slot) = &mut project.root_slot {
            *slot = mapped(&ids, RecordKind::Binding, slot)?;
        }
        for member in &mut project.members {
            *member = mapped(&ids, RecordKind::Service, member)?;
        }
    }
    for recipe in &mut catalog.recipes {
        recipe.id = mapped(&ids, RecordKind::Recipe, &recipe.id)?;
        keep_label(
            &mut recipe.name,
            &recipe.id,
            RecordKind::Recipe,
            &mut omissions,
            environment,
        );
        for target in &mut recipe.targets {
            target.id = mapped(&ids, target_kind(target.kind), &target.id)?;
        }
    }
    for slot in &mut catalog.slots {
        slot.id = mapped(&ids, RecordKind::Binding, &slot.id)?;
        if let Some((_, label)) = CONTAINER_INPUT_SLOTS
            .iter()
            .find(|(kind, _)| *kind == slot.kind)
        {
            slot.name = (*label).into();
        }
        keep_label(
            &mut slot.name,
            &slot.id,
            RecordKind::Binding,
            &mut omissions,
            environment,
        );
    }
    for service in &mut catalog.services {
        service.id = mapped(&ids, RecordKind::Service, &service.id)?;
        service.project_id = mapped(&ids, RecordKind::Project, &service.project_id)?;
        keep_label(
            &mut service.name,
            &service.id,
            RecordKind::Service,
            &mut omissions,
            environment,
        );
        if !safe_relative(&service.cwd) || environment.redact(&service.cwd) != service.cwd {
            return Err(PortableError::UnsafeField);
        }
        for slot in &mut service.bindings {
            *slot = mapped(&ids, RecordKind::Binding, slot)?;
        }
        for edge in &mut service.dependencies {
            edge.service_id = mapped(&ids, RecordKind::Service, &edge.service_id)?;
        }
        let note = match &mut service.launch {
            LaunchSpec::Local { launch_slot } => {
                *launch_slot = mapped(&ids, RecordKind::Binding, launch_slot)?;
                Some("Provide and approve a local launch")
            }
            LaunchSpec::PublishedContainer { image, engine_slot } => {
                if environment.redact(&image.repository) != image.repository {
                    return Err(PortableError::UnsafeField);
                }
                *engine_slot = mapped(&ids, RecordKind::Binding, engine_slot)?;
                None
            }
            LaunchSpec::BoundContainer {
                image_slot,
                engine_slot,
            } => {
                *image_slot = mapped(&ids, RecordKind::Binding, image_slot)?;
                *engine_slot = mapped(&ids, RecordKind::Binding, engine_slot)?;
                Some("Select an approved local image")
            }
            LaunchSpec::ComposeService {
                engine_slot,
                source_slot,
                image,
            } => {
                if image
                    .as_ref()
                    .is_some_and(|pin| environment.redact(&pin.repository) != pin.repository)
                {
                    return Err(PortableError::UnsafeField);
                }
                *engine_slot = mapped(&ids, RecordKind::Binding, engine_slot)?;
                *source_slot = mapped(&ids, RecordKind::Binding, source_slot)?;
                Some("Choose a locally approved Compose service")
            }
            LaunchSpec::ApprovedEndpoint { endpoint_slot } => {
                *endpoint_slot = mapped(&ids, RecordKind::Binding, endpoint_slot)?;
                Some("Select an approved endpoint")
            }
        };
        if let Some(message) = note {
            omissions.push(ExportOmission {
                kind: RecordKind::Service,
                id: service.id.clone(),
                message,
            });
        }
        if let Some(
            ProbeSpec::Tcp { slot } | ProbeSpec::Http { slot } | ProbeSpec::Local { slot },
        ) = &mut service.probe
        {
            *slot = mapped(&ids, RecordKind::Binding, slot)?;
        }
        if matches!(&service.probe, Some(ProbeSpec::Local { .. })) {
            omissions.push(ExportOmission {
                kind: RecordKind::Service,
                id: service.id.clone(),
                message: "Provide and approve a local readiness check",
            });
        }
    }
    let bundle = catalog.select()?;
    omissions.retain(|omission| match omission.kind {
        RecordKind::Project => bundle.projects.iter().any(|row| row.id == omission.id),
        RecordKind::Service => bundle.services.iter().any(|row| row.id == omission.id),
        RecordKind::Recipe => bundle.recipes.iter().any(|row| row.id == omission.id),
        RecordKind::Binding => bundle.slots.iter().any(|row| row.id == omission.id),
    });
    Ok(ExportProjection {
        missing_bindings: bundle.slots.clone(),
        bundle,
        omissions,
    })
}
