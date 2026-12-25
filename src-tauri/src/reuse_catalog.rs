//! Discovery hints about saved services and observed lifecycle state in one lab.
use super::*;
use crate::dependency_graph::ReadinessProbe;

const MAX_NAME_QUERY_BYTES: usize = 256;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReuseFacts {
    pub(crate) ownership_count: usize,
    pub(crate) action: ReuseAction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ReuseAction {
    CheckStatus,
    ResolveCleanup,
    WaitForAdmission,
    InspectExisting,
    ObserveExternal,
    ObserveRemote,
    PreviewStart,
}

impl HandyApplication {
    pub(crate) fn service_discovery_for_lab(
        &self,
        lab_id: &str,
    ) -> Result<(Snapshot, BTreeMap<String, ReuseFacts>), AppError> {
        validate_lab(lab_id)?;
        let data = self.data.lock().unwrap();
        data.require_known_lab(lab_id)?;
        let snapshot = self.compact_snapshot_for_data(&data, lab_id)?;
        let catalog = service_catalog(&data, lab_id, &snapshot.runtime);
        Ok((snapshot, catalog))
    }
}

pub(crate) fn service_name_filter(value: &str) -> Result<String, AppError> {
    if value.len() > MAX_NAME_QUERY_BYTES
        || value.trim().is_empty()
        || value.chars().any(char::is_control)
    {
        return Err(AppError::new(
            "INVALID_ARGUMENTS",
            "Search by a nonempty service name of up to 256 bytes without control characters",
        ));
    }
    Ok(value.trim().to_lowercase())
}

pub(super) fn service_catalog(
    data: &Data,
    lab_id: &str,
    runtime: &[RuntimeEntry],
) -> BTreeMap<String, ReuseFacts> {
    let in_flight: BTreeSet<_> = data
        .operations
        .values()
        .filter(|operation| {
            operation.lab_id == lab_id
                && Data::active_operation(operation)
                && operation.action != Action::Build
        })
        .flat_map(|operation| &operation.service_ids)
        .collect();
    let mut owners = BTreeMap::<(&str, &str), usize>::new();
    for activation in data.activations.values().filter(|activation| {
        activation.lab_id == lab_id && activation.owns() && Data::current_activation(activation)
    }) {
        for (id, generation) in &activation.acquired_generations {
            *owners
                .entry((id.as_str(), generation.as_str()))
                .or_default() += 1;
        }
    }
    runtime
        .iter()
        .filter_map(|entry| {
            let entry_key = InstanceKey::new(lab_id, &entry.command_id);
            if entry.lab_id != lab_id || entry.instance_id != entry_key.encoded() {
                return None;
            }
            data.config.commands.get(&entry.command_id)?;
            let remote = data
                .definitions
                .definitions
                .readiness
                .get(&entry.command_id)
                .is_some_and(|policy| matches!(&policy.probe, Some(ReadinessProbe::Remote { .. })));
            let pending = in_flight.contains(&entry.command_id)
                || data.readiness_turns.contains_key(&entry_key);
            let ownership_count = entry
                .generation_id
                .as_deref()
                .filter(|_| entry.managed)
                .and_then(|generation| owners.get(&(entry.command_id.as_str(), generation)))
                .copied()
                .unwrap_or(0);
            Some((
                entry.command_id.clone(),
                ReuseFacts {
                    ownership_count,
                    action: action(entry, remote, pending),
                },
            ))
        })
        .collect()
}

fn action(entry: &RuntimeEntry, remote: bool, pending: bool) -> ReuseAction {
    if entry.status_unknown {
        ReuseAction::CheckStatus
    } else if remote {
        ReuseAction::ObserveRemote
    } else if entry
        .container
        .as_ref()
        .is_some_and(|container| !container.verified)
        || (entry.cleanup_pending
            && (entry.status == ProcessStatus::Failed
                || (!pending && entry.status == ProcessStatus::Stopped)))
    {
        ReuseAction::ResolveCleanup
    } else if pending
        || matches!(
            entry.status,
            ProcessStatus::Starting | ProcessStatus::Stopping
        )
    {
        ReuseAction::WaitForAdmission
    } else if entry.managed
        && entry.generation_id.is_some()
        && matches!(
            entry.status,
            ProcessStatus::Running | ProcessStatus::Completed
        )
    {
        ReuseAction::InspectExisting
    } else if entry.status == ProcessStatus::Running {
        ReuseAction::ObserveExternal
    } else if entry.managed {
        ReuseAction::ResolveCleanup
    } else {
        ReuseAction::PreviewStart
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_discovery_distinguishes_external_pending_and_retained_instances() {
        let mut entry = RuntimeEntry {
            status_unknown: false,
            command_id: "service".into(),
            lab_id: "default".into(),
            instance_id: InstanceKey::default_for("service").encoded(),
            generation_id: None,
            worktree: None,
            container: None,
            applied_limits: None,
            status: ProcessStatus::Running,
            managed: false,
            cleanup_pending: false,
            health: "unknown".into(),
            exit_code: None,
            started_at: None,
        };
        let external = action(&entry, false, false);
        entry.managed = true;
        entry.generation_id = Some("generation".into());
        entry.cleanup_pending = true;
        let existing = action(&entry, false, false);
        let pending = action(&entry, false, true);
        entry.status = ProcessStatus::Stopping;
        let stopping = action(&entry, false, true);
        entry.status = ProcessStatus::Completed;
        let completed = action(&entry, false, false);
        entry.status = ProcessStatus::Stopped;
        let retained = action(&entry, false, false);
        let remote = action(&entry, true, false);
        assert_eq!(
            [external, existing, pending, stopping, completed, retained, remote],
            [
                ReuseAction::ObserveExternal,
                ReuseAction::InspectExisting,
                ReuseAction::WaitForAdmission,
                ReuseAction::WaitForAdmission,
                ReuseAction::InspectExisting,
                ReuseAction::ResolveCleanup,
                ReuseAction::ObserveRemote,
            ]
        );
    }

    #[tokio::test]
    async fn discovery_never_reports_another_labs_runtime_or_stale_owner() {
        use crate::lab_isolation::lab_records::LabCreateRequest;

        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        app.save_project(
            Project {
                id: "fixture-project".into(),
                name: "Fixture project".into(),
                base_dir: directory.to_string_lossy().into_owned(),
                command_ids: Vec::new(),
            },
            vec![HandyCommand {
                id: "service".into(),
                project_id: "fixture-project".into(),
                name: "Fixture API".into(),
                command: "must not execute".into(),
                cwd: ".".into(),
                stop_command: None,
                status_command: None,
            }],
            app.snapshot().config_revision,
        )
        .unwrap();
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Unused fixture lab".into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        let (snapshot, _) = app.service_discovery_for_lab(&lab.lab_id).unwrap();
        let mut local = snapshot.runtime[0].clone();
        let mut other = local.clone();
        other.lab_id = DEFAULT_LAB_ID.into();
        other.instance_id = InstanceKey::default_for("service").encoded();
        other.status = ProcessStatus::Running;
        other.managed = true;
        other.generation_id = Some("current".into());
        {
            let mut data = app.data.lock().unwrap();
            let activation = |id: &str, scope: &str, generation: &str| Activation {
                id: id.into(),
                lab_id: scope.into(),
                instance_ids: vec![InstanceKey::new(scope, "service").encoded()],
                current_instance_ids: None,
                target: TargetRef {
                    kind: TargetKind::Command,
                    id: "service".into(),
                },
                actor: Actor::desktop(),
                state: "active".into(),
                service_ids: vec!["service".into()],
                retry_cleanup: false,
                observed_service_ids: BTreeSet::new(),
                acquired_generations: BTreeMap::from([("service".into(), generation.into())]),
                readiness_graph: None,
                start_operation_id: None,
            };
            data.activations.insert(
                "other".into(),
                activation("other", DEFAULT_LAB_ID, "current"),
            );
            data.activations
                .insert("old".into(), activation("old", &lab.lab_id, "past"));
            let empty = service_catalog(&data, &lab.lab_id, &[local.clone(), other.clone()]);
            assert_eq!(empty["service"].action, ReuseAction::PreviewStart);
            assert_eq!(empty["service"].ownership_count, 0);

            local.status = ProcessStatus::Running;
            local.managed = true;
            local.generation_id = Some("current".into());
            data.activations
                .insert("local".into(), activation("local", &lab.lab_id, "current"));
            let managed = service_catalog(&data, &lab.lab_id, &[local, other]);
            assert_eq!(managed["service"].action, ReuseAction::InspectExisting);
            assert_eq!(managed["service"].ownership_count, 1);
            data.activations.clear();
        }
        crate::core_tests::close_profile(app, &directory).await;
    }
}
