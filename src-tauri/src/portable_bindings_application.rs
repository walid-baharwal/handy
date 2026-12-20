use super::{Actor, AppError, HandyApplication};
use crate::definitions::{DefinitionDiff, DefinitionKind, DefinitionPreview, DefinitionRef};
use crate::dependency_graph::ReadinessProbe;
use crate::portable::{
    PortableBindingChoice, PortableBindingRequest, PortableBindingRequirement, PortableBindingView,
    PortableSlotLink, SlotKind,
};
use serde_json::json;

impl HandyApplication {
    pub fn list_portable_binding_requirements(
        &self,
        service_id: &str,
    ) -> Result<PortableBindingView, AppError> {
        self.list_portable_binding_requirements_for_lab(service_id, crate::instance::DEFAULT_LAB_ID)
    }

    pub fn list_portable_binding_requirements_for_lab(
        &self,
        service_id: &str,
        lab_id: &str,
    ) -> Result<PortableBindingView, AppError> {
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        let document = &data.definitions;
        let service = document
            .definitions
            .services
            .get(service_id)
            .ok_or_else(|| AppError::new("TARGET_NOT_FOUND", "Choose a saved service"))?;
        let mut requirements = Vec::new();
        if let Some(imported) = document.local.portable_services.get(service_id) {
            let policy = document.definitions.readiness.get(service_id);
            let worktree = document
                .local
                .bindings
                .services
                .get(service_id)
                .and_then(|id| document.local.bindings.worktrees.get(id));
            for id in &imported.slots {
                let slot = &document.local.portable_slots[id];
                let resolved = document.portable_slot_resolved_in_lab(service_id, slot, lab_id);
                let mut choices = Vec::new();
                match slot.kind {
                    SlotKind::ProjectRoot if !resolved => {
                        for key in
                            std::iter::once(&service.root_slot).chain(&service.required_bindings)
                        {
                            if document.portable_root_resolved(key) {
                                choices.push(PortableBindingChoice {
                                    label: document
                                        .definitions
                                        .projects
                                        .get(key)
                                        .map(|project| project.name.clone())
                                        .unwrap_or_else(|| "Approved local folder".into()),
                                    selection: PortableSlotLink::Root {
                                        root_slot: key.clone(),
                                    },
                                });
                            }
                        }
                    }
                    SlotKind::Worktree | SlotKind::Environment => {
                        if let Some(binding) = worktree.filter(|binding| {
                            slot.kind == SlotKind::Worktree || !binding.environment.is_empty()
                        }) {
                            choices.push(PortableBindingChoice {
                                label: binding.name.clone(),
                                selection: PortableSlotLink::Worktree {
                                    binding_id: binding.id.clone(),
                                },
                            });
                        }
                    }
                    SlotKind::ApprovedEndpoint => {
                        if let Some(
                            ReadinessProbe::Http { endpoint_id }
                            | ReadinessProbe::Remote { endpoint_id },
                        ) = policy.and_then(|policy| policy.probe.as_ref())
                        {
                            if let Some(endpoint) =
                                document.local.approved_endpoints.get(endpoint_id)
                            {
                                choices.push(PortableBindingChoice {
                                    label: endpoint.name.clone(),
                                    selection: PortableSlotLink::Endpoint {
                                        endpoint_id: endpoint_id.clone(),
                                    },
                                });
                            }
                        }
                    }
                    SlotKind::Port => {
                        if let Some(policy) = policy {
                            choices.extend(policy.ports.iter().map(|claim| {
                                PortableBindingChoice {
                                    label: format!("{} / {:?}", claim.port, claim.transport),
                                    selection: PortableSlotLink::Port {
                                        service_id: service_id.into(),
                                        claim: *claim,
                                    },
                                }
                            }));
                        }
                    }
                    _ => {}
                }
                requirements.push(PortableBindingRequirement {
                    slot: slot.clone(),
                    resolved,
                    choices,
                });
            }
        }
        Ok(PortableBindingView {
            config_revision: data.config_revision,
            requirements,
        })
    }

    pub fn preview_portable_binding(
        &self,
        request: PortableBindingRequest,
    ) -> Result<DefinitionPreview, AppError> {
        self.preview_portable_binding_as(request, &Actor::desktop())
    }

    pub(crate) fn preview_portable_binding_as(
        &self,
        request: PortableBindingRequest,
        actor: &Actor,
    ) -> Result<DefinitionPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let document = &data.definitions;
        let slot = document
            .local
            .portable_slots
            .get(&request.slot_id)
            .filter(|_| {
                document
                    .local
                    .portable_services
                    .get(&request.service_id)
                    .is_some_and(|service| service.slots.contains(&request.slot_id))
            })
            .ok_or_else(|| {
                AppError::new(
                    "BINDING_NOT_FOUND",
                    "Choose a requirement for the selected service",
                )
            })?;
        if !matches!(
            (slot.kind, &request.selection),
            (SlotKind::ProjectRoot, PortableSlotLink::Root { .. })
                | (
                    SlotKind::Worktree | SlotKind::Environment,
                    PortableSlotLink::Worktree { .. }
                )
                | (
                    SlotKind::ApprovedEndpoint,
                    PortableSlotLink::Endpoint { .. }
                )
                | (SlotKind::Port, PortableSlotLink::Port { .. })
        ) {
            return Err(invalid_selection());
        }

        let mut next = document.clone();
        let previous = next
            .local
            .portable_slot_links
            .insert(request.slot_id.clone(), request.selection.clone());
        let conflicts = document
            .local
            .portable_services
            .iter()
            .filter(|(_, service)| service.slots.contains(&request.slot_id))
            .any(|(id, _)| {
                document.portable_slot_resolved(id, slot) && !next.portable_slot_resolved(id, slot)
            });
        let duplicate_port = matches!(&request.selection, PortableSlotLink::Port { .. })
            && next
                .local
                .portable_slot_links
                .iter()
                .any(|(id, link)| id != &request.slot_id && link == &request.selection);
        if conflicts || duplicate_port || !next.portable_slot_resolved(&request.service_id, slot) {
            return Err(invalid_selection());
        }

        next.revision = next.revision.checked_add(1).ok_or_else(|| {
            AppError::new("CONFIG_WRITE_FAILED", "Configuration revision exhausted")
        })?;
        let targets = document
            .local
            .portable_services
            .iter()
            .filter(|(_, service)| service.slots.contains(&request.slot_id))
            .map(|(id, _)| DefinitionRef {
                kind: DefinitionKind::Service,
                id: id.clone(),
            })
            .collect();
        let mut preview = self.create_definition_preview(&mut data, next, targets, actor)?;
        preview.validation.diff.push(DefinitionDiff {
            field: format!("{}.portableBinding", request.slot_id),
            before: json!(previous),
            after: json!(request.selection),
        });
        data.previews.get_mut(&preview.preview_id).unwrap().response = preview.clone();
        Ok(preview)
    }
}

fn invalid_selection() -> AppError {
    AppError::new(
        "BINDING_INVALID",
        "Choose an approved local assignment for this requirement that preserves existing assignments",
    )
}
