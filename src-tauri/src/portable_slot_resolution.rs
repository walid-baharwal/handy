use super::{DefinitionDocument, LocalExecution};
use crate::dependency_graph::ReadinessProbe;
use crate::execution_bindings::image_catalog_app::ImageArtifactRef;
use crate::instance::{InstanceKey, DEFAULT_LAB_ID};
use crate::portable::{BindingSlot, LaunchSpec, PortableSlotLink, SlotKind};
use std::path::Path;

impl DefinitionDocument {
    pub(crate) fn portable_root_resolved(&self, key: &str) -> bool {
        self.local
            .roots
            .get(key)
            .is_some_and(|root| Path::new(root).is_absolute())
            && self
                .local
                .approved_roots
                .get(key)
                .is_some_and(|approved| approved.is_absolute())
    }

    pub(crate) fn portable_slot_resolved(&self, service_id: &str, slot: &BindingSlot) -> bool {
        self.portable_slot_resolved_in_lab(service_id, slot, DEFAULT_LAB_ID)
    }

    pub(crate) fn portable_slot_resolved_in_lab(
        &self,
        service_id: &str,
        slot: &BindingSlot,
        lab_id: &str,
    ) -> bool {
        let Some(service) = self.definitions.services.get(service_id) else {
            return false;
        };
        let imported = self.local.portable_services.get(service_id);
        let policy = self.definitions.readiness.get(service_id);
        let probe = policy.and_then(|policy| policy.probe.as_ref());
        let attached_worktree = self.local.bindings.services.get(service_id);
        let worktree = |binding_id: &str| {
            self.local
                .bindings
                .worktrees
                .get(binding_id)
                .filter(|binding| binding.slot == service.root_slot)
        };
        let endpoint = match probe {
            Some(ReadinessProbe::Http { endpoint_id } | ReadinessProbe::Remote { endpoint_id }) => {
                Some(endpoint_id.as_str())
            }
            _ => None,
        };
        let configuration = self
            .local
            .execution
            .get(service_id)
            .map(|record| &record.execution);
        match slot.kind {
            SlotKind::ProjectRoot => {
                if self
                    .definitions
                    .portable_project_roots
                    .get(&service.project_id)
                    .and_then(Option::as_deref)
                    == Some(slot.id.as_str())
                {
                    return self.portable_root_resolved(&service.project_id);
                }
                let root = match self.local.portable_slot_links.get(&slot.id) {
                    Some(PortableSlotLink::Root { root_slot }) => Some(root_slot.as_str()),
                    _ if imported.is_none() => slot.id.strip_prefix("root:"),
                    _ => None,
                };
                root.is_some_and(|root| {
                    (service.root_slot == root
                        || service.required_bindings.iter().any(|id| id == root))
                        && self.portable_root_resolved(root)
                })
            }
            SlotKind::Worktree | SlotKind::Environment => {
                let selected = match self.local.portable_slot_links.get(&slot.id) {
                    Some(PortableSlotLink::Worktree { binding_id }) => Some(binding_id.as_str()),
                    _ if imported.is_none() => slot
                        .id
                        .strip_prefix("worktree:")
                        .or_else(|| slot.id.strip_prefix("worktree-env:")),
                    _ => None,
                };
                selected.is_some_and(|binding_id| {
                    attached_worktree.is_some_and(|attached| attached == binding_id)
                        && worktree(binding_id).is_some_and(|binding| {
                            slot.kind == SlotKind::Worktree || !binding.environment.is_empty()
                        })
                })
            }
            SlotKind::LocalLaunch => match configuration {
                Some(LocalExecution::Process(_)) => true,
                Some(LocalExecution::Legacy { .. }) => imported.is_none(),
                _ => false,
            },
            SlotKind::DockerEngine => {
                self.local
                    .containers
                    .get(service_id)
                    .is_some_and(|binding| {
                        binding.validate()
                            && imported.is_none_or(|imported| match &imported.launch {
                                LaunchSpec::PublishedContainer { image, .. } => {
                                    binding.compose.is_none()
                                        && published_pin_matches(&binding.artifact, image)
                                }
                                LaunchSpec::BoundContainer { .. } => binding.compose.is_none(),
                                LaunchSpec::ComposeService { image, .. } => {
                                    binding.compose.is_some()
                                        && image.as_ref().is_none_or(|pin| {
                                            published_pin_matches(&binding.artifact, pin)
                                        })
                                }
                                _ => false,
                            })
                    })
            }
            SlotKind::ContainerImage => {
                self.local
                    .containers
                    .get(service_id)
                    .is_some_and(|binding| {
                        binding.validate()
                            && binding.compose.is_none()
                            && matches!(&binding.artifact, ImageArtifactRef::Local { .. })
                    })
            }
            SlotKind::ComposeSource => {
                self.local
                    .containers
                    .get(service_id)
                    .is_some_and(|binding| {
                        binding.validate()
                            && binding.compose.as_ref().is_some_and(|compose| {
                                worktree(&compose.worktree_binding_id).is_some()
                            })
                            && self.portable_root_resolved(&service.root_slot)
                            && imported.is_some_and(|imported| match &imported.launch {
                                LaunchSpec::ComposeService {
                                    source_slot, image, ..
                                } => {
                                    source_slot == &slot.id
                                        && image.as_ref().is_none_or(|pin| {
                                            published_pin_matches(&binding.artifact, pin)
                                        })
                                }
                                _ => false,
                            })
                    })
            }
            SlotKind::ApprovedEndpoint => {
                let selected = match self.local.portable_slot_links.get(&slot.id) {
                    Some(PortableSlotLink::Endpoint { endpoint_id }) => Some(endpoint_id.as_str()),
                    _ if imported.is_none() => slot.id.strip_prefix("endpoint:"),
                    _ => None,
                };
                selected.is_some_and(|id| {
                    endpoint == Some(id) && self.local.approved_endpoints.contains_key(id)
                })
            }
            SlotKind::TcpEndpoint => matches!(probe, Some(ReadinessProbe::Tcp { .. })),
            SlotKind::LocalProbe => {
                matches!(probe, Some(ReadinessProbe::Command))
                    && match configuration {
                        Some(LocalExecution::Process(process)) => process.status.is_some(),
                        Some(LocalExecution::Legacy { status, .. }) if imported.is_none() => status
                            .as_ref()
                            .is_some_and(|command| !command.trim().is_empty()),
                        _ => false,
                    }
            }
            SlotKind::Port => match self.local.portable_slot_links.get(&slot.id) {
                Some(PortableSlotLink::Port {
                    service_id: selected,
                    claim,
                }) => {
                    selected == service_id
                        && policy.is_some_and(|policy| policy.ports.contains(claim))
                }
                _ if imported.is_none() => slot
                    .id
                    .strip_prefix("port:")
                    .and_then(|value| value.split_once(':'))
                    .and_then(|(index, id)| (id == service_id).then_some(index))
                    .and_then(|index| index.parse::<usize>().ok())
                    .is_some_and(|index| policy.is_some_and(|policy| index < policy.ports.len())),
                _ => false,
            },
            // A lab assignment depends on the selected lab's isolated process settings.
            // A definition-level link cannot grant that assignment.
            SlotKind::LabRoot => false,
            SlotKind::LoopbackPort
            | SlotKind::PersistentData
            | SlotKind::ConfigFile
            | SlotKind::SecretInput
            | SlotKind::ContainerEnvironment
            | SlotKind::LocalEndpoint => {
                let required = imported.map_or(1, |imported| {
                    imported
                        .slots
                        .iter()
                        .filter(|id| {
                            self.local
                                .portable_slots
                                .get(*id)
                                .is_some_and(|required| required.kind == slot.kind)
                        })
                        .count()
                });
                required > 0
                    && self.container_input_slot_count(
                        &InstanceKey::new(lab_id, service_id),
                        slot.kind,
                    ) >= required
            }
        }
    }

    pub(crate) fn container_input_slot_count(&self, key: &InstanceKey, kind: SlotKind) -> usize {
        let Some(approval) = self.local.container_settings.get(&key.encoded()) else {
            return 0;
        };
        let settings = &approval.settings;
        match kind {
            SlotKind::LoopbackPort => usize::from(settings.gateway.is_some()),
            SlotKind::PersistentData => usize::from(settings.data.is_some()),
            SlotKind::ConfigFile => settings.inputs.files.len(),
            SlotKind::SecretInput => settings.inputs.secrets.len(),
            SlotKind::ContainerEnvironment => settings.inputs.environment.len(),
            SlotKind::LocalEndpoint => usize::from(settings.inputs.local_endpoint.is_some()),
            _ => 0,
        }
    }

    pub(crate) fn portable_container_inputs_ready(&self, service_id: &str, lab_id: &str) -> bool {
        self.local
            .portable_services
            .get(service_id)
            .is_none_or(|imported| {
                imported.slots.iter().all(|id| {
                    self.local.portable_slots.get(id).is_some_and(|slot| {
                        !slot.kind.is_container_input()
                            || self.portable_slot_resolved_in_lab(service_id, slot, lab_id)
                    })
                })
            })
    }

    pub(crate) fn portable_settings_changed(&self, next: &Self, id: &str) -> bool {
        let old = self.local.portable_services.get(id);
        if old != next.local.portable_services.get(id) {
            return true;
        }
        let Some(imported) = old else {
            return false;
        };
        imported.slots.iter().any(|slot_id| {
            let slot = self.local.portable_slots.get(slot_id);
            let current = self.local.portable_slot_links.get(slot_id);
            let candidate = next.local.portable_slot_links.get(slot_id);
            current != candidate
                || slot.is_some_and(|slot| {
                    self.portable_slot_resolved(id, slot) != next.portable_slot_resolved(id, slot)
                })
                || match current {
                    Some(PortableSlotLink::Root { root_slot }) => {
                        self.local.approved_roots.get(root_slot)
                            != next.local.approved_roots.get(root_slot)
                    }
                    Some(PortableSlotLink::Worktree { binding_id }) => {
                        self.local.bindings.worktrees.get(binding_id)
                            != next.local.bindings.worktrees.get(binding_id)
                    }
                    Some(PortableSlotLink::Endpoint { endpoint_id }) => {
                        self.local.approved_endpoints.get(endpoint_id)
                            != next.local.approved_endpoints.get(endpoint_id)
                    }
                    _ => false,
                }
        })
    }

    pub(crate) fn portable_process_runtime_allowed(&self, service_id: &str) -> bool {
        self.local
            .portable_services
            .get(service_id)
            .is_none_or(|imported| {
                matches!(imported.launch, LaunchSpec::Local { .. })
                    && self.portable_runtime_kind_valid(service_id)
            })
    }

    pub(crate) fn portable_runtime_kind_valid(&self, service_id: &str) -> bool {
        let Some(imported) = self.local.portable_services.get(service_id) else {
            return true;
        };
        let probe = self
            .definitions
            .readiness
            .get(service_id)
            .and_then(|policy| policy.probe.as_ref());
        let probe_matches = matches!(
            (imported.probe.as_ref(), probe),
            (None, None)
                | (
                    Some(crate::portable::ProbeSpec::Tcp { .. }),
                    Some(ReadinessProbe::Tcp { .. })
                )
                | (
                    Some(crate::portable::ProbeSpec::Http { .. }),
                    Some(ReadinessProbe::Http { .. } | ReadinessProbe::Remote { .. })
                )
                | (
                    Some(crate::portable::ProbeSpec::Local { .. }),
                    Some(ReadinessProbe::Command)
                )
        );
        probe_matches
            && match &imported.launch {
                LaunchSpec::Local { .. } => {
                    !self.local.containers.contains_key(service_id)
                        && !matches!(probe, Some(ReadinessProbe::Remote { .. }))
                }
                _ => self.portable_launch_approved(service_id),
            }
    }

    pub(crate) fn portable_launch_bindings_ready(
        &self,
        service_id: &str,
        lab_id: &str,
        selected_worktree: Option<&str>,
        isolated: Option<&crate::lab_isolation::process_settings::LabProcessBinding>,
    ) -> bool {
        let Some(imported) = self.local.portable_services.get(service_id) else {
            return true;
        };
        if !self.portable_runtime_kind_valid(service_id) {
            return false;
        }
        let service = &self.definitions.services[service_id];
        let missing = self.missing_bindings_for_lab(service, lab_id);
        let Some(isolated) = isolated else {
            return missing.is_empty()
                && self.portable_worktree_matches(service_id, selected_worktree);
        };
        // A non-default lab chooses its own approved worktree and environment.
        // The corresponding default-lab assignment does not carry over.
        let worktree = selected_worktree
            .and_then(|id| self.local.bindings.worktrees.get(id))
            .filter(|worktree| worktree.slot == service.root_slot);
        if worktree.is_none()
            || !missing.iter().all(|id| {
                self.local.portable_slots.get(id).is_some_and(|slot| {
                    matches!(
                        slot.kind,
                        SlotKind::LabRoot | SlotKind::Worktree | SlotKind::Environment
                    )
                })
            })
        {
            return false;
        }
        imported
            .slots
            .iter()
            .all(|id| match self.local.portable_slots[id].kind {
                SlotKind::Worktree => worktree.is_some(),
                SlotKind::Environment => {
                    worktree.is_some_and(|binding| !binding.environment.is_empty())
                }
                SlotKind::Port => match self.local.portable_slot_links.get(id) {
                    Some(PortableSlotLink::Port { claim, .. }) => {
                        isolated.ports.iter().any(|port| {
                            use crate::dependency_graph::Transport;
                            use crate::lab_isolation::port_leases::Transport as IsolatedTransport;
                            port.request.address == claim.address
                                && port.request.port == claim.port
                                && matches!(
                                    (port.request.transport, claim.transport),
                                    (IsolatedTransport::Tcp, Transport::Tcp)
                                        | (IsolatedTransport::Udp, Transport::Udp)
                                )
                        })
                    }
                    _ => false,
                },
                _ => true,
            })
    }

    pub(crate) fn portable_worktree_matches(
        &self,
        service_id: &str,
        selected_binding: Option<&str>,
    ) -> bool {
        self.local
            .portable_services
            .get(service_id)
            .is_none_or(|imported| {
                imported.slots.iter().all(|id| {
                    let Some(slot) = self.local.portable_slots.get(id) else {
                        return false;
                    };
                    !matches!(slot.kind, SlotKind::Worktree | SlotKind::Environment)
                        || matches!(
                            self.local.portable_slot_links.get(id),
                            Some(PortableSlotLink::Worktree { binding_id })
                                if selected_binding == Some(binding_id.as_str())
                        )
                })
            })
    }

    /// A container's approved machine settings and a configured read-only
    /// endpoint can each satisfy their own launch role without a process program.
    pub(crate) fn portable_launch_approved(&self, service_id: &str) -> bool {
        let Some(imported) = self.local.portable_services.get(service_id) else {
            return false;
        };
        let probe = self
            .definitions
            .readiness
            .get(service_id)
            .and_then(|policy| policy.probe.as_ref());
        let slot_resolved = |id: &str| {
            self.local
                .portable_slots
                .get(id)
                .is_some_and(|slot| self.portable_slot_resolved(service_id, slot))
        };
        match &imported.launch {
            LaunchSpec::Local { .. } => false,
            LaunchSpec::PublishedContainer { engine_slot, .. } => {
                !matches!(probe, Some(ReadinessProbe::Remote { .. })) && slot_resolved(engine_slot)
            }
            LaunchSpec::BoundContainer {
                engine_slot,
                image_slot,
            } => {
                !matches!(probe, Some(ReadinessProbe::Remote { .. }))
                    && slot_resolved(engine_slot)
                    && slot_resolved(image_slot)
            }
            LaunchSpec::ComposeService {
                engine_slot,
                source_slot,
                ..
            } => {
                !matches!(probe, Some(ReadinessProbe::Remote { .. }))
                    && slot_resolved(engine_slot)
                    && slot_resolved(source_slot)
            }
            LaunchSpec::ApprovedEndpoint { endpoint_slot } => {
                matches!(probe, Some(ReadinessProbe::Remote { .. }))
                    && !self.local.containers.contains_key(service_id)
                    && slot_resolved(endpoint_slot)
            }
        }
    }
}

fn published_pin_matches(
    artifact: &ImageArtifactRef,
    pin: &crate::portable::PublishedImage,
) -> bool {
    matches!(artifact, ImageArtifactRef::Published { repository, digest, platform }
        if repository == &pin.repository && digest == &pin.digest && platform == &pin.platform)
}
