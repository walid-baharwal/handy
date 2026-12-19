use super::*;
use crate::definitions::{
    AppliedPortableImport, ExecutionRecord, ImportedService, PortableProject, ServiceDefinition,
};
use crate::dependency_graph::{DependencyCondition, DependencyEdge};
use crate::portable::{
    self, BindingSlot, ImportPlan, LaunchSpec, PortableBundle, PortableImportApplied,
    PortableImportPreview, PortableImportRequest, ProbeSpec, RecordKind,
    TargetKind as PortableTargetKind,
};

pub(super) struct PendingPortableImport {
    expires_at: Instant,
    actor_kind: String,
    response: PortableImportPreview,
    bundle: PortableBundle,
}

impl HandyApplication {
    pub fn preview_portable_import(
        &self,
        request: PortableImportRequest,
        actor: Actor,
    ) -> Result<PortableImportPreview, AppError> {
        let bundle = request.validated_bundle().map_err(portable_error)?;
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        let now = Instant::now();
        data.portable_import_previews
            .retain(|_, preview| preview.expires_at > now);
        if data.portable_import_previews.len() >= 16 {
            return Err(AppError::new(
                "PREVIEW_CAPACITY",
                "Too many portable import previews are open",
            ));
        }
        let existing = super::portable_application_export::portable_existing(&data.definitions)?;
        let plan =
            portable::preview_import(&bundle, &existing, &request.reuse).map_err(portable_error)?;
        stage_import(&data.definitions, &bundle, &plan, &actor)?;
        let response = PortableImportPreview {
            preview_id: Uuid::new_v4().to_string(),
            session_id: self.changes.session_id.clone(),
            config_revision: data.config_revision,
            plan,
        };
        let preview = PendingPortableImport {
            expires_at: now + std::time::Duration::from_secs(600),
            actor_kind: actor.kind,
            response: response.clone(),
            bundle,
        };
        data.portable_import_previews
            .insert(response.preview_id.clone(), preview);
        Ok(response)
    }

    pub fn apply_portable_import(
        &self,
        mut request: DefinitionApplyRequest,
        actor: Actor,
    ) -> Result<PortableImportApplied, AppError> {
        request.request_id = normalize_uuid(
            &request.request_id,
            "INVALID_REQUEST_ID",
            "requestId must be a UUID",
        )?;
        request.preview_id = normalize_uuid(
            &request.preview_id,
            "INVALID_PREVIEW_ID",
            "previewId must be a UUID",
        )?;
        request.expected_session_id = normalize_uuid(
            &request.expected_session_id,
            "INVALID_SESSION_ID",
            "expectedSessionId must be a UUID",
        )?;
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        if let Some(saved) = data
            .definitions
            .portable_import_requests
            .get(&request.request_id)
        {
            return if saved.intent == request && saved.actor_kind == actor.kind {
                Ok(saved.result.clone())
            } else {
                Err(portable_request_conflict())
            };
        }
        if data
            .definitions
            .applied_requests
            .contains_key(&request.request_id)
        {
            return Err(portable_request_conflict());
        }
        if request.expected_session_id != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Create an import preview in the current Handy session",
            ));
        }
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let pending = data
            .portable_import_previews
            .get(&request.preview_id)
            .filter(|preview| {
                preview.expires_at > Instant::now() && preview.actor_kind == actor.kind
            })
            .ok_or_else(|| {
                AppError::new("PREVIEW_EXPIRED", "Create a new portable import preview")
            })?;
        if pending.response.config_revision != data.config_revision {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Configuration changed; preview the import again",
            ));
        }
        let mut document = stage_import(
            &data.definitions,
            &pending.bundle,
            &pending.response.plan,
            &actor,
        )?;
        self.require_edit_safe(&data, &document)?;
        let applied = PortableImportApplied {
            request_id: request.request_id.clone(),
            preview_id: request.preview_id.clone(),
            session_id: self.changes.session_id.clone(),
            config_revision: document.revision,
            mapping: pending.response.plan.mapping.clone(),
        };
        document.portable_import_requests.insert(
            request.request_id.clone(),
            AppliedPortableImport {
                actor_kind: actor.kind,
                intent: request.clone(),
                result: applied.clone(),
            },
        );
        self.commit_definitions(&mut data, document, Some(&request.request_id))?;
        data.portable_import_previews.remove(&request.preview_id);
        Ok(applied)
    }
}

fn portable_error(error: portable::PortableError) -> AppError {
    AppError::new(error.code(), error.message())
}

pub(super) fn portable_request_conflict() -> AppError {
    AppError::new(
        "IDEMPOTENCY_CONFLICT",
        "This request key already identifies a different configuration apply",
    )
}

fn stage_import(
    current: &DefinitionDocument,
    bundle: &PortableBundle,
    plan: &ImportPlan,
    actor: &Actor,
) -> Result<DefinitionDocument, AppError> {
    let mut next = current.clone();
    next.revision = next
        .revision
        .checked_add(1)
        .ok_or_else(|| AppError::new("CONFIG_WRITE_FAILED", "Configuration revision exhausted"))?;
    let local = |id: &str| plan.mapping[id].clone();
    let additions: BTreeSet<_> = plan
        .additions
        .iter()
        .map(|entry| (entry.kind, entry.bundle_id.as_str()))
        .collect();
    for slot in &bundle.slots {
        let local_id = local(&slot.id);
        next.definitions.binding_slots.insert(local_id.clone());
        next.local
            .portable_slots
            .entry(local_id.clone())
            .or_insert_with(|| BindingSlot {
                id: local_id,
                name: slot.name.clone(),
                kind: slot.kind,
            });
    }
    for project in &bundle.projects {
        if !additions.contains(&(RecordKind::Project, project.id.as_str())) {
            continue;
        }
        let id = local(&project.id);
        let root = project.root_slot.as_deref().map(local);
        next.definitions.binding_slots.insert(id.clone());
        next.definitions
            .portable_project_roots
            .insert(id.clone(), root);
        next.definitions.projects.insert(
            id.clone(),
            PortableProject {
                id,
                name: project.name.clone(),
                service_ids: project.members.iter().map(|source| local(source)).collect(),
            },
        );
    }
    for service in &bundle.services {
        if !additions.contains(&(RecordKind::Service, service.id.as_str())) {
            continue;
        }
        let project = bundle
            .projects
            .iter()
            .find(|row| row.id == service.project_id)
            .unwrap();
        let id = local(&service.id);
        let project_id = local(&service.project_id);
        let root_slot = project_id.clone();
        let mut slots: BTreeSet<_> = service.bindings.iter().map(|id| local(id)).collect();
        if let Some(root) = &project.root_slot {
            slots.insert(local(root));
        }
        let launch = match &service.launch {
            LaunchSpec::Local { launch_slot } => LaunchSpec::Local {
                launch_slot: remap_slot(&mut slots, local(launch_slot)),
            },
            LaunchSpec::ApprovedEndpoint { endpoint_slot } => LaunchSpec::ApprovedEndpoint {
                endpoint_slot: remap_slot(&mut slots, local(endpoint_slot)),
            },
            LaunchSpec::PublishedContainer { image, engine_slot } => {
                LaunchSpec::PublishedContainer {
                    image: image.clone(),
                    engine_slot: remap_slot(&mut slots, local(engine_slot)),
                }
            }
            LaunchSpec::ComposeService {
                source_slot,
                engine_slot,
                image,
            } => LaunchSpec::ComposeService {
                source_slot: remap_slot(&mut slots, local(source_slot)),
                engine_slot: remap_slot(&mut slots, local(engine_slot)),
                image: image.clone(),
            },
            LaunchSpec::BoundContainer {
                image_slot,
                engine_slot,
            } => LaunchSpec::BoundContainer {
                image_slot: remap_slot(&mut slots, local(image_slot)),
                engine_slot: remap_slot(&mut slots, local(engine_slot)),
            },
        };
        let probe = service.probe.as_ref().map(|probe| match probe {
            ProbeSpec::Tcp { slot } => ProbeSpec::Tcp {
                slot: remap_slot(&mut slots, local(slot)),
            },
            ProbeSpec::Http { slot } => ProbeSpec::Http {
                slot: remap_slot(&mut slots, local(slot)),
            },
            ProbeSpec::Local { slot } => ProbeSpec::Local {
                slot: remap_slot(&mut slots, local(slot)),
            },
        });
        next.definitions.services.insert(
            id.clone(),
            ServiceDefinition {
                id: id.clone(),
                project_id,
                name: service.name.clone(),
                cwd: service.cwd.clone(),
                root_slot,
                required_bindings: Vec::new(),
            },
        );
        next.local.portable_services.insert(
            id.clone(),
            ImportedService {
                launch,
                probe,
                slots: slots.into_iter().collect(),
                bindings: service.bindings.iter().map(|id| local(id)).collect(),
            },
        );
        next.local.execution.insert(
            id.clone(),
            ExecutionRecord {
                execution: LocalExecution::Unresolved,
                origin: actor.kind.clone(),
                execution_revision: next.revision,
                approved_revision: None,
            },
        );
        let policy = ReadinessPolicy {
            one_shot: service.one_shot,
            dependencies: service
                .dependencies
                .iter()
                .map(|edge| DependencyEdge {
                    service_id: local(&edge.service_id),
                    condition: match edge.condition {
                        portable::DependencyCondition::Started => DependencyCondition::Started,
                        portable::DependencyCondition::Ready => DependencyCondition::Ready,
                        portable::DependencyCondition::Completed => DependencyCondition::Completed,
                    },
                })
                .collect(),
            ..ReadinessPolicy::default()
        };
        if policy != ReadinessPolicy::default() {
            next.definitions.readiness.insert(id, policy);
        }
    }
    for recipe in &bundle.recipes {
        if !additions.contains(&(RecordKind::Recipe, recipe.id.as_str())) {
            continue;
        }
        let id = local(&recipe.id);
        next.definitions.recipes.insert(
            id.clone(),
            Group {
                id,
                name: recipe.name.clone(),
                targets: recipe
                    .targets
                    .iter()
                    .map(|target| TargetRef {
                        kind: match target.kind {
                            PortableTargetKind::Project => TargetKind::Project,
                            PortableTargetKind::Service => TargetKind::Command,
                            PortableTargetKind::Recipe => TargetKind::Group,
                        },
                        id: local(&target.id),
                    })
                    .collect(),
            },
        );
    }
    next.validate().map_err(|_| {
        AppError::new(
            "PORTABLE_IMPORT_CONFLICT",
            "The mapped import could not be combined with the current definitions",
        )
    })?;
    Ok(next)
}

fn remap_slot(slots: &mut BTreeSet<String>, id: String) -> String {
    slots.insert(id.clone());
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn portable_import_is_inert_and_exact_replay_keeps_the_mapping() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let bundle_json = json!({
            "formatVersion": 1,
            "entry": {"kind": "recipe", "id": "recipe"},
            "projects": [{"id": "project", "name": "Shared project", "rootSlot": "root", "members": ["service"]}],
            "services": [{"id": "service", "projectId": "project", "name": "Service", "cwd": ".", "launch": {"kind": "local", "launchSlot": "launch" }, "oneShot": false, "dependencies": [], "probe": null, "bindings": []}],
            "recipes": [{"id": "recipe", "name": "Recipe", "targets": [{"kind": "service", "id": "service"}]}],
            "slots": [{"id": "root", "name": "Local root", "kind": "projectRoot"}, {"id": "launch", "name": "Local launch", "kind": "localLaunch"}]
        }).to_string();
        let preview = app
            .preview_portable_import(
                PortableImportRequest {
                    bundle_json: bundle_json.clone(),
                    reuse: Vec::new(),
                },
                Actor::desktop(),
            )
            .unwrap();
        let stale = app
            .preview_portable_import(
                PortableImportRequest {
                    bundle_json,
                    reuse: Vec::new(),
                },
                Actor::desktop(),
            )
            .unwrap();
        assert!(app.snapshot().config.commands.is_empty());
        let request = DefinitionApplyRequest {
            preview_id: preview.preview_id,
            expected_session_id: preview.session_id,
            expected_config_revision: preview.config_revision,
            request_id: Uuid::new_v4().to_string(),
        };
        let blocked_stage = directory.join("config.v2.stage.tmp");
        std::fs::create_dir(&blocked_stage).unwrap();
        let error = app
            .apply_portable_import(request.clone(), Actor::desktop())
            .unwrap_err();
        assert_eq!(error.code, "CONFIG_WRITE_FAILED");
        assert!(app.snapshot().config.commands.is_empty());
        std::fs::remove_dir(&blocked_stage).unwrap();

        app.fail_definition_directory_sync(true);
        let error = app
            .apply_portable_import(request.clone(), Actor::desktop())
            .unwrap_err();
        assert_eq!(error.code, "CONFIG_DURABILITY_UNCERTAIN");
        assert!(error.message.contains(&request.request_id));
        assert!(app.snapshot().config.commands.is_empty());
        app.fail_definition_directory_sync(false);
        let receipt = app
            .apply_portable_import(request.clone(), Actor::desktop())
            .unwrap();
        let stale_request = DefinitionApplyRequest {
            preview_id: stale.preview_id,
            expected_session_id: stale.session_id,
            expected_config_revision: stale.config_revision,
            request_id: Uuid::new_v4().to_string(),
        };
        assert_eq!(
            app.apply_portable_import(stale_request, Actor::desktop())
                .unwrap_err()
                .code,
            "CONFIG_CONFLICT"
        );
        assert_eq!(app.snapshot().config.commands.len(), 1);
        let exported = app
            .export_portable_recipe(portable::PortableExportRequest {
                target: portable::TargetRef {
                    kind: portable::TargetKind::Recipe,
                    id: receipt.mapping["recipe"].clone(),
                },
            })
            .unwrap();
        let bundle = exported.projection.bundle;
        assert_eq!(bundle.services.len(), 1);
        assert!(bundle.services[0].bindings.is_empty());
        assert_eq!(bundle.slots.len(), 2);
        let replay_as_agent = app
            .apply_portable_import(request.clone(), Actor::agent())
            .unwrap_err();
        assert_eq!(replay_as_agent.code, "IDEMPOTENCY_CONFLICT");
        let id = &receipt.mapping["service"];
        assert_eq!(app.snapshot().unresolved_service_ids, [id.clone()]);
        assert!(!app.review_definition_trust(id).unwrap().approved);
        let result = app.submit(
            OperationRequest {
                request_id: Uuid::new_v4().to_string(),
                expected_session_id: app.changes.session_id.clone(),
                action: Action::Start,
                target: Some(TargetRef {
                    kind: TargetKind::Command,
                    id: id.clone(),
                }),
                activation_id: None,
            },
            Actor::desktop(),
        );
        assert!(result.is_err());
        app.reconcile().await;
        assert!(app.snapshot().operations.is_empty());
        assert_eq!(app.runtime.entry(id).status, ProcessStatus::Stopped);
        crate::core_tests::shutdown_owner(app, &directory).await;
        let reopened = HandyApplication::open(directory.clone()).unwrap();
        assert_eq!(
            reopened
                .apply_portable_import(request, Actor::desktop())
                .unwrap(),
            receipt
        );
        crate::core_tests::close_profile(reopened, &directory).await;
    }
}
