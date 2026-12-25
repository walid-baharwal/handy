#[cfg(feature = "core")]
mod agent_control;
#[cfg(feature = "core")]
mod agent_control_definitions;
#[cfg(feature = "core")]
mod agent_control_docker;
#[cfg(feature = "core")]
pub mod agent_control_lab;
#[cfg(feature = "core")]
mod agent_control_quit;
#[cfg(feature = "core")]
pub mod application;
#[cfg(feature = "core")]
pub mod approved_endpoints;
#[cfg(feature = "core")]
pub mod bindings;
#[cfg(feature = "core")]
pub mod cli;
#[cfg(all(test, feature = "core"))]
mod core_tests;
#[cfg(feature = "core")]
mod definition_store;
#[cfg(feature = "core")]
pub mod definitions;
#[cfg(feature = "core")]
pub mod dependency_graph;
#[cfg(feature = "core")]
mod detector;
#[cfg(feature = "core")]
pub mod events;
#[cfg(feature = "core")]
pub mod execution_bindings;
#[cfg(feature = "core")]
pub mod generation_claims;
#[cfg(feature = "core")]
mod instance;
#[cfg(feature = "core")]
pub mod integration_review;
#[cfg(feature = "core")]
mod integration_sample;
#[cfg(feature = "core")]
pub mod ipc;
#[cfg(feature = "core")]
pub mod lab_isolation;
#[cfg(feature = "core")]
pub mod local_service_inputs;
#[cfg(feature = "core")]
pub mod mcp;
mod model;
#[cfg(feature = "core")]
pub mod portable;
#[cfg(feature = "core")]
pub mod readiness_scheduler;
#[cfg(feature = "core")]
mod receipt_store;
#[cfg(feature = "core")]
pub mod resource_policy;
#[cfg(feature = "core")]
pub mod resource_storage;
#[cfg(feature = "core")]
pub mod resource_telemetry;
#[cfg(feature = "core")]
mod runtime;
#[cfg(feature = "core")]
pub mod security;
#[cfg(feature = "core")]
mod store;

#[cfg(any(feature = "desktop", all(test, feature = "core")))]
mod desktop_automation {
    use crate::events::Changes;
    use crate::ipc::{ConnectionStatus, LocalEndpoint};
    use std::sync::Mutex;

    pub(super) struct AutomationLifecycle(Mutex<AutomationState>);

    struct AutomationState {
        quitting: bool,
        startup_warning: Option<String>,
    }

    impl AutomationLifecycle {
        pub(super) fn new(startup_warning: Option<&str>) -> Self {
            Self(Mutex::new(AutomationState {
                quitting: false,
                startup_warning: startup_warning.map(str::to_owned),
            }))
        }

        pub(super) fn update(
            &self,
            changes: &Changes,
            change: impl FnOnce() -> Result<ConnectionStatus, String>,
        ) -> Result<ConnectionStatus, String> {
            let mut state = self.0.lock().unwrap();
            if state.quitting {
                return Err(
                    "Wait for Handy to finish quitting before changing automation access".into(),
                );
            }
            let result = change();
            if result.is_ok() {
                state.startup_warning = None;
            }
            // A failed preference write can still revoke the live credential.
            changes.notify();
            result
        }

        pub(super) fn begin_shutdown(
            &self,
            endpoint: &LocalEndpoint,
            changes: &Changes,
        ) -> Option<Result<ConnectionStatus, String>> {
            let mut state = self.0.lock().unwrap();
            if state.quitting {
                return None;
            }
            state.quitting = true;
            let status = endpoint.revoke_for_shutdown();
            if let Err(error) = &status {
                state.startup_warning = Some(error.clone());
            }
            changes.notify();
            Some(status)
        }

        pub(super) fn is_quitting(&self) -> bool {
            self.0.lock().unwrap().quitting
        }

        pub(super) fn cancel_shutdown(&self) {
            self.0.lock().unwrap().quitting = false;
        }

        pub(super) fn startup_warning(&self) -> Option<String> {
            self.0.lock().unwrap().startup_warning.clone()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::application::HandyApplication;
        use std::path::Path;
        use uuid::Uuid;

        #[tokio::test]
        async fn desktop_quit_revokes_live_access_but_restores_selected_tiers_on_reopen() {
            let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
            let core = HandyApplication::open(profile.clone()).unwrap();
            let endpoint = LocalEndpoint::start(core.clone(), &profile).unwrap();
            let lifecycle = AutomationLifecycle::new(None);
            assert!(!endpoint.status().enabled);
            let status = lifecycle
                .update(&core.changes, || endpoint.set_enabled(true))
                .unwrap();
            let path = status.connection_file;
            let previous = std::fs::read(&path).unwrap();
            lifecycle
                .update(&core.changes, || endpoint.set_definition_edits(true))
                .unwrap();
            lifecycle
                .update(&core.changes, || endpoint.set_full_agent_control(true))
                .unwrap();

            let revoked = lifecycle
                .begin_shutdown(&endpoint, &core.changes)
                .unwrap()
                .unwrap();
            assert!(!revoked.enabled);
            assert!(!Path::new(&path).exists());
            assert!(lifecycle.begin_shutdown(&endpoint, &core.changes).is_none());
            assert!(lifecycle
                .update(&core.changes, || panic!("quit should block access edits"))
                .is_err());
            drop(endpoint);
            crate::core_tests::shutdown_owner(core, &profile).await;

            let core = HandyApplication::open(profile.clone()).unwrap();
            let endpoint = LocalEndpoint::start(core.clone(), &profile).unwrap();
            let restored = endpoint.status();
            assert!(
                restored.enabled
                    && restored.definition_edits_enabled
                    && restored.full_agent_control_enabled
            );
            assert!(
                std::fs::read(&path).unwrap() != previous,
                "reopen must issue a fresh connection"
            );
            drop(endpoint);
            crate::core_tests::close_profile(core, &profile).await;
        }

        #[tokio::test]
        async fn legacy_live_connection_without_a_saved_choice_does_not_restore_access() {
            let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
            let core = HandyApplication::open(profile.clone()).unwrap();
            let ipc = profile.join("ipc");
            std::fs::create_dir_all(&ipc).unwrap();
            let old_connection = ipc.join("connection.json");
            crate::store::write_private_json(&old_connection, &serde_json::json!({
                "endpoint": "legacy-fixture", "token": "synthetic-old-token", "runtimeSessionId": "legacy-session",
            })).unwrap();

            assert!(
                HandyApplication::open(profile.clone()).is_err(),
                "profile lock must survive the migration"
            );
            let endpoint = LocalEndpoint::start(core.clone(), &profile).unwrap();
            let status = endpoint.status();
            assert!(
                !status.enabled
                    && !status.definition_edits_enabled
                    && !status.full_agent_control_enabled
            );
            assert!(!old_connection.exists());
            drop(endpoint);
            crate::core_tests::close_profile(core, &profile).await;
        }

        #[tokio::test]
        async fn failed_automation_update_notifies_and_success_clears_startup_warning() {
            let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
            let core = HandyApplication::open(profile.clone()).unwrap();
            let endpoint = LocalEndpoint::start(core.clone(), &profile).unwrap();
            let lifecycle = AutomationLifecycle::new(Some("Automation could not be restored"));
            let before = core.changes.current().revision;
            assert!(lifecycle
                .update(&core.changes, || Err(
                    "simulated preference write error".into()
                ))
                .is_err());
            assert!(core.changes.current().revision > before);
            assert!(lifecycle.startup_warning().is_some());
            lifecycle
                .update(&core.changes, || endpoint.set_enabled(true))
                .unwrap();
            assert!(lifecycle.startup_warning().is_none());
            lifecycle
                .begin_shutdown(&endpoint, &core.changes)
                .unwrap()
                .unwrap();
            assert!(lifecycle.is_quitting());
            lifecycle.cancel_shutdown();
            assert!(!lifecycle.is_quitting());
            assert!(!endpoint.status().enabled);
            assert!(
                lifecycle
                    .update(&core.changes, || endpoint.set_enabled(true))
                    .unwrap()
                    .enabled
            );
            drop(endpoint);
            crate::core_tests::close_profile(core, &profile).await;
        }
    }
}

#[cfg(feature = "desktop")]
mod desktop {
    use crate::application::LabProcessBindingRequest;
    use crate::application::{
        Action, Actor, AppError, ContainerBinding, DesktopLogHistoryPage, DesktopLogHistoryRequest,
        HandyApplication, LabCleanupApply, LabCleanupRequest, LabCleanupResult, LabRestoreApply,
        LabRestoreRequest, LogPage, LogRequest, Operation, OperationRequest,
    };
    use crate::application::{IntegrationApply, IntegrationPreview, IntegrationReceipt};
    use crate::approved_endpoints::{
        EndpointObservation, EndpointView, RemoveApprovedEndpointRequest,
        SaveApprovedEndpointRequest,
    };
    use crate::bindings::{
        BindingChangeRequest, BindingOperationRequest, BindingSwitchPreview, BindingView,
    };
    use crate::definitions::{
        DefinitionApplied, DefinitionApplyRequest, DefinitionPreview, DefinitionTrustReview,
        DesktopServiceChange,
    };
    use crate::dependency_graph::ReadinessPolicy;
    use crate::execution_bindings::build_requests::{
        ImageBuildApplyRequest, ImageBuildApprovalRequest, ImageBuildPreviewRequest,
    };
    use crate::execution_bindings::image_catalog_app::{
        ImageCandidatePage, ImageCatalogRequest, ImageCatalogScope, ImagePreviewRequest,
        ImageSwitchRequest, ImageVersionPreview,
    };
    use crate::execution_bindings::local_build::BuildReview;
    use crate::execution_bindings::registry_discovery::{
        ImageDiscoverRequest, ImageDiscoveryPage, RegistrySource, RegistrySourceSave,
    };
    use crate::instance::DEFAULT_LAB_ID;
    use crate::integration_review::IntegrationRequest;
    use crate::ipc::{ConnectionStatus, LocalEndpoint};
    use crate::lab_isolation::lab_records::{LabCreateRequest, LabRecord};
    use crate::lab_isolation::lab_resources::CleanupReview;
    use crate::lab_isolation::lab_snapshots::{LabSnapshot, RestoreIntent, RestoreReview};

    use crate::application::{
        ConnectivityView, ContainerSettingsPreview, ContainerSettingsRequest,
        ContainerSettingsSummary, ContainerSettingsView, ResourcePlan, ResourcePolicyView,
        ResourceStatus, ResourceUsageView,
    };
    use crate::model::{Config, Group, HandyCommand, Project, TargetRef};
    use crate::portable::{
        PortableBindingRequest, PortableBindingView, PortableExportPreview, PortableExportRequest,
        PortableImportApplied, PortableImportPreview, PortableImportRequest, ReuseChoice,
        TargetRef as PortableTargetRef, MAX_PORTABLE_BYTES,
    };
    use crate::resource_policy::{
        ResourceApplyRequest, ResourcePolicyApplied, ResourcePolicyPreview, ResourcePreviewRequest,
    };
    use crate::resource_storage::StorageInventory;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;
    use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    use tokio::time::{interval, Duration, MissedTickBehavior};

    struct AppState {
        core: Arc<HandyApplication>,
        endpoint: LocalEndpoint,
        automation: super::desktop_automation::AutomationLifecycle,
        shutdown_complete: AtomicBool,
    }

    #[tauri::command]
    fn get_snapshot(
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<serde_json::Value, AppError> {
        let lab_id = lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
        let (mut snapshot, executions) = state.core.compact_desktop_snapshot_for_lab(lab_id)?;
        if let Some(warning) = state.automation.startup_warning() {
            if let Some(existing) = &mut snapshot.startup_warning {
                existing.push('\n');
                existing.push_str(&warning);
            } else {
                snapshot.startup_warning = Some(warning);
            }
        }
        let mut snapshot = serde_json::to_value(snapshot).unwrap();
        snapshot["mcp"] = serde_json::to_value(state.endpoint.status()).unwrap();
        snapshot["desktopExecutions"] = serde_json::to_value(executions).unwrap();
        snapshot["labs"] = serde_json::to_value(state.core.list_labs()?).unwrap();
        Ok(snapshot)
    }

    #[tauri::command]
    fn read_logs(
        request: LogRequest,
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<LogPage, AppError> {
        state
            .core
            .logs_for_lab(lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID), request)
    }

    #[tauri::command]
    async fn read_log_history(
        request: DesktopLogHistoryRequest,
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<DesktopLogHistoryPage, AppError> {
        let core = state.core.clone();
        tokio::task::spawn_blocking(move || {
            core.desktop_log_history(lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID), request)
        })
        .await
        .map_err(|_| AppError::new("LOG_HISTORY_FAILED", "Could not read desktop log history"))?
    }

    #[tauri::command]
    fn get_operation(id: String, state: State<'_, AppState>) -> Result<Operation, AppError> {
        state.core.operation(&id)
    }

    #[tauri::command]
    fn set_mcp_access(
        enabled: bool,
        state: State<'_, AppState>,
    ) -> Result<ConnectionStatus, String> {
        state
            .automation
            .update(&state.core.changes, || state.endpoint.set_enabled(enabled))
    }

    #[tauri::command]
    fn set_definition_edits(
        enabled: bool,
        state: State<'_, AppState>,
    ) -> Result<ConnectionStatus, String> {
        state.automation.update(&state.core.changes, || {
            state.endpoint.set_definition_edits(enabled)
        })
    }

    #[tauri::command]
    fn set_full_agent_control(
        enabled: bool,
        state: State<'_, AppState>,
    ) -> Result<ConnectionStatus, String> {
        state.automation.update(&state.core.changes, || {
            state.endpoint.set_full_agent_control(enabled)
        })
    }

    #[tauri::command]
    fn list_execution_bindings(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<Vec<BindingView>, AppError> {
        state.core.list_desktop_bindings(&lab_id, Some(&service_id))
    }

    #[tauri::command]
    fn preview_binding_change(
        change: BindingChangeRequest,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<DefinitionPreview, AppError> {
        state
            .core
            .preview_binding_change(change, expected_config_revision)
    }

    #[tauri::command]
    async fn preview_binding_switch(
        instance_id: String,
        binding_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<BindingSwitchPreview, AppError> {
        state
            .core
            .preview_binding_switch(&instance_id, binding_id.as_deref())
            .await
    }

    #[tauri::command]
    async fn submit_binding_operation(
        request: BindingOperationRequest,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state
            .core
            .submit_binding_operation(request, Actor::desktop())
            .await
    }

    #[tauri::command]
    fn list_image_candidates(
        request: ImageCatalogRequest,
        state: State<'_, AppState>,
    ) -> Result<ImageCandidatePage, AppError> {
        state.core.list_images(request)
    }

    #[tauri::command]
    async fn refresh_image_candidates(
        request: ImageCatalogRequest,
        state: State<'_, AppState>,
    ) -> Result<ImageCandidatePage, AppError> {
        state.core.refresh_images(request).await
    }

    #[tauri::command]
    async fn preview_image_version(
        request: ImagePreviewRequest,
        state: State<'_, AppState>,
    ) -> Result<ImageVersionPreview, AppError> {
        state
            .core
            .preview_image_switch(request, Actor::desktop())
            .await
    }

    #[tauri::command]
    fn apply_image_version(
        request: ImageSwitchRequest,
        restoring: bool,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state
            .core
            .admit_image_operation(request, Actor::desktop(), restoring)
    }

    #[tauri::command]
    fn get_desktop_container_binding(
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<serde_json::Value, AppError> {
        let (binding, config_revision) = state.core.desktop_container_binding(&service_id)?;
        Ok(serde_json::json!({ "binding": binding, "configRevision": config_revision }))
    }

    #[tauri::command]
    fn get_container_connectivity(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<ConnectivityView, AppError> {
        state.core.container_connectivity(&lab_id, &service_id)
    }

    #[tauri::command]
    fn get_container_settings(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<ContainerSettingsView, AppError> {
        state.core.container_settings(&lab_id, &service_id)
    }

    #[tauri::command]
    fn get_container_settings_summary(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<ContainerSettingsSummary, AppError> {
        state.core.container_settings_summary(&lab_id, &service_id)
    }

    #[tauri::command]
    async fn preview_container_settings(
        request: ContainerSettingsRequest,
        state: State<'_, AppState>,
    ) -> Result<ContainerSettingsPreview, AppError> {
        state.core.preview_container_settings(request).await
    }

    #[tauri::command]
    async fn save_desktop_container_binding(
        service_id: String,
        binding: Option<ContainerBinding>,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state
            .core
            .save_container_binding(&service_id, binding, expected_config_revision)
            .await
    }

    #[tauri::command]
    fn list_approved_endpoints(state: State<'_, AppState>) -> Vec<EndpointView> {
        state.core.list_approved_endpoints()
    }

    #[tauri::command]
    fn save_approved_endpoint(
        request: SaveApprovedEndpointRequest,
        state: State<'_, AppState>,
    ) -> Result<EndpointView, AppError> {
        state.core.save_approved_endpoint(request)
    }

    #[tauri::command]
    fn remove_approved_endpoint(
        request: RemoveApprovedEndpointRequest,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state.core.remove_approved_endpoint(request)
    }

    #[tauri::command]
    async fn observe_approved_endpoint(
        id: String,
        state: State<'_, AppState>,
    ) -> Result<EndpointObservation, AppError> {
        state.core.observe_approved_endpoint(&id).await
    }

    #[tauri::command]
    fn list_image_registry_sources(
        scope: ImageCatalogScope,
        state: State<'_, AppState>,
    ) -> Result<Vec<RegistrySource>, AppError> {
        state.core.list_image_registry_sources(scope)
    }

    #[tauri::command]
    fn save_image_registry_source(
        request: RegistrySourceSave,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state.core.save_image_registry_source(request)
    }

    #[tauri::command]
    async fn discover_image_candidates(
        request: ImageDiscoverRequest,
        state: State<'_, AppState>,
    ) -> Result<ImageDiscoveryPage, AppError> {
        state.core.discover_images(request).await
    }

    #[tauri::command]
    async fn preview_local_image_build(
        request: ImageBuildPreviewRequest,
        state: State<'_, AppState>,
    ) -> Result<BuildReview, AppError> {
        state.core.preview_image_build(request).await
    }

    #[tauri::command]
    fn approve_local_image_build(
        request: ImageBuildApprovalRequest,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state.core.approve_image_build(request)
    }

    #[tauri::command]
    fn apply_local_image_build(
        request: ImageBuildApplyRequest,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state.core.admit_image_build(request, Actor::desktop())
    }

    #[tauri::command]
    fn get_readiness_settings(
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<serde_json::Value, AppError> {
        let (policy, config_revision) = state.core.readiness_settings(&service_id)?;
        Ok(serde_json::json!({ "policy": policy, "configRevision": config_revision }))
    }

    #[tauri::command]
    fn preview_readiness_settings(
        service_id: String,
        policy: ReadinessPolicy,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<DefinitionPreview, AppError> {
        state
            .core
            .preview_readiness_settings(&service_id, policy, expected_config_revision)
    }

    #[tauri::command]
    fn preview_launch_plan(
        lab_id: String,
        target: TargetRef,
        state: State<'_, AppState>,
    ) -> Result<crate::application::LaunchPlanView, AppError> {
        state.core.preview_launch_plan_details(&target, &lab_id)
    }

    #[tauri::command]
    fn preview_desktop_project(
        project: Project,
        commands: Vec<DesktopServiceChange>,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<DefinitionPreview, AppError> {
        state
            .core
            .preview_desktop_project(project, commands, expected_config_revision)
    }

    #[tauri::command]
    fn preview_desktop_recipe(
        recipe: Group,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<DefinitionPreview, AppError> {
        state
            .core
            .preview_desktop_recipe(recipe, expected_config_revision)
    }

    #[tauri::command]
    fn apply_definition(
        request: DefinitionApplyRequest,
        state: State<'_, AppState>,
    ) -> Result<DefinitionApplied, AppError> {
        state.core.apply_definition(request, Actor::desktop())
    }

    #[tauri::command]
    fn review_definition_trust(
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<DefinitionTrustReview, AppError> {
        state.core.review_definition_trust(&service_id)
    }

    #[tauri::command]
    fn approve_definition_trust(
        service_id: String,
        expected_config_revision: u64,
        execution_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<DefinitionTrustReview, AppError> {
        state.core.approve_definition_trust(
            &service_id,
            expected_config_revision,
            execution_revision,
        )
    }

    #[tauri::command]
    fn detect_commands(
        base_dir: String,
        state: State<'_, AppState>,
    ) -> Result<Vec<crate::detector::CommandSuggestion>, String> {
        state.core.detect(&base_dir)
    }

    #[tauri::command]
    fn save_project(
        project: Project,
        commands: Vec<HandyCommand>,
        expected_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<Config, AppError> {
        state
            .core
            .save_project(project, commands, expected_revision)
    }

    #[tauri::command]
    fn delete_project(
        id: String,
        expected_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<Config, AppError> {
        state.core.delete_project(&id, expected_revision)
    }

    #[tauri::command]
    fn save_group(
        group: Group,
        expected_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<Config, AppError> {
        state.core.save_group(group, expected_revision)
    }

    #[tauri::command]
    fn delete_group(
        id: String,
        expected_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<Config, AppError> {
        state.core.delete_group(&id, expected_revision)
    }

    #[tauri::command]
    async fn start_target(
        target: TargetRef,
        request_id: String,
        expected_session_id: String,
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state.core.submit_in_lab(
            OperationRequest {
                request_id,
                expected_session_id,
                action: Action::Start,
                target: Some(target),
                activation_id: None,
            },
            Actor::desktop(),
            lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
        )
    }

    #[tauri::command]
    async fn stop_target(
        target: TargetRef,
        request_id: String,
        expected_session_id: String,
        lab_id: Option<String>,
        external_revision: Option<u64>,
        state: State<'_, AppState>,
    ) -> Result<Vec<Operation>, AppError> {
        if let Some(revision) = external_revision {
            return Ok(vec![state.core.submit_external_stop(
                OperationRequest {
                    request_id,
                    expected_session_id,
                    action: Action::Stop,
                    target: Some(target),
                    activation_id: None,
                },
                Actor::desktop(),
                lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
                revision,
            )?]);
        }
        state.core.stop_desktop_target_in_lab(
            &target,
            &request_id,
            &expected_session_id,
            lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
        )
    }

    #[tauri::command]
    async fn stop_activation(
        activation_id: String,
        request_id: String,
        expected_session_id: String,
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state.core.submit_in_lab(
            OperationRequest {
                request_id,
                expected_session_id,
                action: Action::Stop,
                target: None,
                activation_id: Some(activation_id),
            },
            Actor::desktop(),
            lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
        )
    }

    #[tauri::command]
    fn clear_logs(lab_id: Option<String>, state: State<'_, AppState>) -> Result<u64, AppError> {
        state
            .core
            .clear_logs_for_lab(lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID))
    }

    #[tauri::command]
    fn create_lab(
        request: LabCreateRequest,
        state: State<'_, AppState>,
    ) -> Result<LabRecord, AppError> {
        state.core.create_lab(request)
    }

    #[tauri::command]
    fn inspect_lab(
        lab_id: String,
        state: State<'_, AppState>,
    ) -> Result<serde_json::Value, AppError> {
        let lab = state.core.inspect_lab(&lab_id)?;
        let manifest = state.core.lab_resource_manifest(&lab_id)?;
        let recovery = state.core.recovery_reviews(&manifest);
        Ok(serde_json::json!({ "lab": lab, "manifest": manifest, "recovery": recovery }))
    }

    #[tauri::command]
    fn confirm_process_stopped(
        lab_id: String,
        resource_id: String,
        expected_session_id: String,
        expected_manifest_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state.core.confirm_process_stopped(
            &lab_id,
            &resource_id,
            &expected_session_id,
            expected_manifest_revision,
        )
    }

    #[tauri::command]
    fn preview_lab_cleanup(
        request: LabCleanupRequest,
        state: State<'_, AppState>,
    ) -> Result<CleanupReview, AppError> {
        state.core.preview_lab_cleanup(request)
    }

    #[tauri::command]
    async fn apply_lab_cleanup(
        request: LabCleanupApply,
        state: State<'_, AppState>,
    ) -> Result<LabCleanupResult, AppError> {
        state.core.apply_lab_cleanup(request).await
    }

    #[tauri::command]
    fn save_lab_snapshot(
        lab_id: String,
        path: std::path::PathBuf,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        let snapshot = state.core.snapshot_lab(&lab_id)?;
        crate::store::write_selected_json(&path, &snapshot)
            .map_err(|_| AppError::new("SNAPSHOT_WRITE_FAILED", "Could not save the lab snapshot"))
    }

    #[tauri::command]
    async fn preview_lab_restore_file(
        lab_id: String,
        path: std::path::PathBuf,
        selected_service_ids: Option<Vec<String>>,
        expected_session_id: String,
        state: State<'_, AppState>,
    ) -> Result<RestoreReview, AppError> {
        use std::io::Read;

        const MAX_BYTES: usize = 2 * 1024 * 1024;
        let file = std::fs::File::open(path).map_err(|_| {
            AppError::new(
                "SNAPSHOT_READ_FAILED",
                "Could not open the selected lab snapshot",
            )
        })?;
        let mut bytes = Vec::new();
        file.take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                AppError::new(
                    "SNAPSHOT_READ_FAILED",
                    "Could not read the selected lab snapshot",
                )
            })?;
        if bytes.len() > MAX_BYTES {
            return Err(AppError::new(
                "SNAPSHOT_LIMIT_EXCEEDED",
                "Lab snapshot exceeds 2 MiB",
            ));
        }
        let snapshot: LabSnapshot = serde_json::from_slice(&bytes).map_err(|_| {
            AppError::new(
                "INVALID_SNAPSHOT",
                "The selected file is not a supported lab snapshot",
            )
        })?;
        let service_ids =
            selected_service_ids.unwrap_or_else(|| snapshot.services.keys().cloned().collect());
        state
            .core
            .preview_lab_restore(LabRestoreRequest {
                lab_id,
                expected_session_id,
                snapshot,
                selected_service_ids: service_ids.into_iter().collect(),
            })
            .await
    }

    #[tauri::command]
    async fn apply_lab_restore(
        request: LabRestoreApply,
        state: State<'_, AppState>,
    ) -> Result<RestoreIntent, AppError> {
        state.core.apply_lab_restore(request).await
    }

    #[tauri::command]
    fn get_lab_process_settings(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<serde_json::Value, AppError> {
        let (binding, manifest_revision) = state.core.lab_process_settings(&lab_id, &service_id)?;
        Ok(serde_json::json!({ "binding": binding, "manifestRevision": manifest_revision }))
    }

    #[tauri::command]
    fn configure_lab_process(
        request: LabProcessBindingRequest,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        state.core.configure_lab_process(request)
    }

    #[tauri::command]
    fn preview_portable_export(
        target: PortableTargetRef,
        state: State<'_, AppState>,
    ) -> Result<PortableExportPreview, AppError> {
        state
            .core
            .export_portable_recipe(PortableExportRequest { target })
    }

    #[tauri::command]
    fn save_portable_export(
        path: std::path::PathBuf,
        target: PortableTargetRef,
        expected_session_id: String,
        expected_config_revision: u64,
        state: State<'_, AppState>,
    ) -> Result<(), AppError> {
        let preview = state
            .core
            .export_portable_recipe(PortableExportRequest { target })?;
        if preview.session_id != expected_session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Review the export in the current desktop session",
            ));
        }
        if preview.config_revision != expected_config_revision {
            return Err(AppError::new(
                "CONFIG_CONFLICT",
                "Review the export against the current definitions",
            ));
        }
        crate::store::write_selected_json(&path, &preview.projection.bundle).map_err(|_| {
            AppError::new(
                "PORTABLE_WRITE_FAILED",
                "Could not save the portable bundle",
            )
        })
    }

    #[tauri::command]
    fn preview_portable_import_file(
        path: std::path::PathBuf,
        reuse: Vec<ReuseChoice>,
        state: State<'_, AppState>,
    ) -> Result<PortableImportPreview, AppError> {
        use std::io::Read;

        if !path.is_absolute() || !path.is_file() {
            return Err(AppError::new(
                "PORTABLE_READ_FAILED",
                "Choose a regular portable bundle file",
            ));
        }
        let file = std::fs::File::open(path).map_err(|_| {
            AppError::new("PORTABLE_READ_FAILED", "Could not open the selected bundle")
        })?;
        let mut bytes = Vec::new();
        file.take((MAX_PORTABLE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                AppError::new("PORTABLE_READ_FAILED", "Could not read the selected bundle")
            })?;
        if bytes.len() > MAX_PORTABLE_BYTES {
            return Err(AppError::new(
                "PORTABLE_LIMIT_EXCEEDED",
                "The portable bundle exceeds 256 KiB",
            ));
        }
        let bundle_json = String::from_utf8(bytes).map_err(|_| {
            AppError::new(
                "INVALID_PORTABLE_JSON",
                "The portable bundle must be UTF-8 JSON",
            )
        })?;
        state.core.preview_portable_import(
            PortableImportRequest { bundle_json, reuse },
            Actor::desktop(),
        )
    }

    #[tauri::command]
    fn apply_portable_import(
        request: DefinitionApplyRequest,
        state: State<'_, AppState>,
    ) -> Result<PortableImportApplied, AppError> {
        state.core.apply_portable_import(request, Actor::desktop())
    }

    #[tauri::command]
    fn list_portable_binding_requirements(
        service_id: String,
        lab_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<PortableBindingView, AppError> {
        state.core.list_portable_binding_requirements_for_lab(
            &service_id,
            lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
        )
    }

    #[tauri::command]
    fn preview_portable_binding(
        request: PortableBindingRequest,
        state: State<'_, AppState>,
    ) -> Result<DefinitionPreview, AppError> {
        state.core.preview_portable_binding(request)
    }

    #[tauri::command]
    fn preview_integration_check(
        scenario: IntegrationRequest,
        state: State<'_, AppState>,
    ) -> Result<IntegrationPreview, AppError> {
        state.core.preview_integration(scenario)
    }

    #[tauri::command]
    async fn apply_integration_check(
        request: IntegrationApply,
        state: State<'_, AppState>,
    ) -> Result<IntegrationReceipt, AppError> {
        state.core.apply_integration(request).await
    }

    #[tauri::command]
    fn get_integration_receipt(
        request_id: String,
        state: State<'_, AppState>,
    ) -> Result<IntegrationReceipt, AppError> {
        state.core.integration_receipt(&request_id)
    }

    #[tauri::command]
    async fn resource_status(
        lab_id: String,
        state: State<'_, AppState>,
    ) -> Result<ResourceStatus, AppError> {
        state.core.resource_status(&lab_id).await
    }

    #[tauri::command]
    async fn resource_usage(
        lab_id: String,
        state: State<'_, AppState>,
    ) -> Result<ResourceUsageView, AppError> {
        state.core.resource_usage(&lab_id).await
    }

    #[tauri::command]
    async fn resource_plan(
        lab_id: String,
        target: TargetRef,
        state: State<'_, AppState>,
    ) -> Result<ResourcePlan, AppError> {
        state.core.resource_plan(&lab_id, &target).await
    }

    #[tauri::command]
    fn resource_policy(
        lab_id: String,
        state: State<'_, AppState>,
    ) -> Result<ResourcePolicyView, AppError> {
        state.core.resource_policy(&lab_id)
    }

    #[tauri::command]
    fn preview_resource_policy(
        request: ResourcePreviewRequest,
        state: State<'_, AppState>,
    ) -> Result<ResourcePolicyPreview, AppError> {
        state
            .core
            .preview_resource_policy(request, Actor::desktop())
    }

    #[tauri::command]
    fn apply_resource_policy(
        request: ResourceApplyRequest,
        state: State<'_, AppState>,
    ) -> Result<ResourcePolicyApplied, AppError> {
        state.core.apply_resource_policy(request, Actor::desktop())
    }

    #[tauri::command]
    async fn resource_storage(
        lab_id: String,
        engine_service_id: Option<String>,
        state: State<'_, AppState>,
    ) -> Result<StorageInventory, AppError> {
        state
            .core
            .resource_storage(&lab_id, engine_service_id.as_deref())
            .await
    }

    fn show_main(app: &AppHandle) {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }

    #[cfg(target_os = "linux")]
    fn close_linux(window: tauri::Window) {
        use gio::glib::{self, variant::ToVariant};
        use gio::prelude::*;

        const TRAY: &str = "org.kde.StatusNotifierWatcher";
        let finish = move |has_host| {
            if window.state::<AppState>().automation.is_quitting() {
                return;
            }
            if has_host && window.app_handle().tray_by_id("handy").is_some() {
                let _ = window.hide();
            } else {
                // If the window manager declines minimize, keep the window visible.
                let _ = window.minimize();
            }
        };

        let cancel = gio::Cancellable::new();
        let deadline = cancel.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || deadline.cancel());
        let pending = cancel.clone();
        gio::bus_get(gio::BusType::Session, Some(&cancel), move |bus| {
            let Ok(bus) = bus else {
                finish(false);
                return;
            };
            bus.call(
                Some(TRAY),
                "/StatusNotifierWatcher",
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&(TRAY, "IsStatusNotifierHostRegistered").to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                350,
                Some(&pending),
                move |reply| {
                    let has_host = reply
                        .ok()
                        .and_then(|value| value.get::<(glib::Variant,)>())
                        .and_then(|(value,)| value.get::<bool>())
                        .unwrap_or(false);
                    finish(has_host);
                },
            );
        });
    }

    #[tauri::command]
    fn quit_handy(app: AppHandle) {
        begin_quit(&app);
    }

    fn begin_quit(app: &AppHandle) {
        let state = app.state::<AppState>();
        let Some(revocation) = state
            .automation
            .begin_shutdown(&state.endpoint, &state.core.changes)
        else {
            return;
        };
        if let Err(error) = revocation {
            // The accepted token was revoked even when unlinking the file failed.
            eprintln!("Handy local automation cleanup: {error}");
        }
        let core = state.core.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if core.shutdown().await {
                app.state::<AppState>()
                    .shutdown_complete
                    .store(true, Ordering::SeqCst);
                app.exit(0);
            } else {
                app.state::<AppState>().automation.cancel_shutdown();
                show_main(&app);
                app.dialog()
                    .message("One or more managed services still need cleanup. Check the Console in each lab, release any remaining activations, then try Quit again. Local automation is paused for this session until you enable it again.")
                    .title("Handy could not quit")
                    .kind(MessageDialogKind::Error)
                    .show(|_| {});
            }
        });
    }

    #[cfg_attr(mobile, tauri::mobile_entry_point)]
    pub fn run() {
        let context = tauri::generate_context!();
        let Some(directory) = dirs::data_dir().map(|base| base.join(&context.config().identifier))
        else {
            eprintln!("Could not locate Handy's application data directory");
            std::process::exit(1);
        };
        let owner = match crate::ipc::InstanceGuard::acquire(&directory) {
            Ok(owner) => owner,
            Err(error) if error == crate::ipc::ALREADY_RUNNING => {
                let reopened = tauri::async_runtime::block_on(
                    crate::ipc::activate_running_profile(&directory),
                );
                if reopened.is_ok() {
                    return;
                }
                // The old desktop might have finished quitting while activation was retried.
                match crate::ipc::InstanceGuard::acquire(&directory) {
                    Ok(owner) => owner,
                    Err(_) => {
                        eprintln!("{}", reopened.unwrap_err());
                        std::process::exit(1);
                    }
                }
            }
            Err(error) => {
                eprintln!("Could not open Handy's application data: {error}");
                std::process::exit(1);
            }
        };
        if let Err(error) = fix_path_env::fix() {
            eprintln!("Could not load the user's shell PATH: {error}");
        }
        tauri::Builder::default()
            .plugin(tauri_plugin_dialog::init())
            .setup(move |app| {
                let (quit_sender, mut agent_quits) = tokio::sync::mpsc::channel(1);
                let (activate_sender, mut activations) = tokio::sync::mpsc::channel(1);
                let (core, endpoint) = tauri::async_runtime::block_on(async {
                    let core = HandyApplication::open_with_owner(
                        directory.clone(),
                        Arc::new(crate::security::Environment::capture()),
                        owner,
                    )?;
                    let endpoint = LocalEndpoint::start_with_desktop_controls(
                        core.clone(),
                        &directory,
                        Some(quit_sender),
                        Some(activate_sender),
                    )?;
                    Ok::<_, String>((core, endpoint))
                })
                .map_err(std::io::Error::other)?;
                let mut changes = core.changes.subscribe();
                let events_app = app.handle().clone();
                let events = core.changes.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match changes.recv().await {
                            Ok(change) => {
                                let _ = events_app.emit("application-changed", change);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                let _ = events_app.emit("application-changed", events.current());
                            }
                            Err(_) => break,
                        }
                    }
                });
                let monitor = core.clone();
                tauri::async_runtime::spawn(async move {
                    let mut ticks = interval(Duration::from_secs(15));
                    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    loop {
                        ticks.tick().await;
                        monitor.reconcile().await;
                    }
                });
                let automation =
                    super::desktop_automation::AutomationLifecycle::new(endpoint.startup_warning());
                app.manage(AppState {
                    core,
                    endpoint,
                    automation,
                    shutdown_complete: AtomicBool::new(false),
                });
                let quit_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    while agent_quits.recv().await.is_some() {
                        begin_quit(&quit_app);
                    }
                });
                let activate_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    while activations.recv().await.is_some() {
                        if !activate_app.state::<AppState>().automation.is_quitting() {
                            show_main(&activate_app);
                        }
                    }
                });
                let open = MenuItem::with_id(app, "open", "Open Handy", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Quit Handy", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open, &quit])?;
                let mut tray = TrayIconBuilder::with_id("handy")
                    .tooltip("Handy")
                    .menu(&menu)
                    .show_menu_on_left_click(true)
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "open" => show_main(app),
                        "quit" => begin_quit(app),
                        _ => {}
                    });
                if let Some(icon) = app.default_window_icon() {
                    tray = tray.icon(icon.clone());
                }
                if let Err(error) = tray.build(app) {
                    #[cfg(target_os = "linux")]
                    eprintln!("Handy could not create a tray icon: {error}");
                    #[cfg(not(target_os = "linux"))]
                    return Err(error.into());
                }
                Ok(())
            })
            .on_window_event(|window, event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if !window
                        .state::<AppState>()
                        .shutdown_complete
                        .load(Ordering::SeqCst)
                    {
                        api.prevent_close();
                        #[cfg(target_os = "linux")]
                        close_linux(window.clone());
                        #[cfg(not(target_os = "linux"))]
                        let _ = window.hide();
                    }
                }
            })
            .invoke_handler(tauri::generate_handler![
                quit_handy,
                get_snapshot,
                resource_status,
                resource_usage,
                resource_plan,
                resource_policy,
                preview_resource_policy,
                apply_resource_policy,
                resource_storage,
                preview_integration_check,
                apply_integration_check,
                get_integration_receipt,
                preview_portable_export,
                save_portable_export,
                preview_portable_import_file,
                apply_portable_import,
                list_portable_binding_requirements,
                preview_portable_binding,
                create_lab,
                inspect_lab,
                confirm_process_stopped,
                preview_lab_cleanup,
                apply_lab_cleanup,
                save_lab_snapshot,
                preview_lab_restore_file,
                apply_lab_restore,
                get_lab_process_settings,
                configure_lab_process,
                read_logs,
                read_log_history,
                get_operation,
                set_mcp_access,
                set_definition_edits,
                set_full_agent_control,
                list_execution_bindings,
                preview_binding_change,
                preview_binding_switch,
                submit_binding_operation,
                list_image_candidates,
                refresh_image_candidates,
                preview_image_version,
                apply_image_version,
                get_desktop_container_binding,
                save_desktop_container_binding,
                get_container_connectivity,
                get_container_settings,
                get_container_settings_summary,
                preview_container_settings,
                list_approved_endpoints,
                save_approved_endpoint,
                remove_approved_endpoint,
                observe_approved_endpoint,
                list_image_registry_sources,
                save_image_registry_source,
                discover_image_candidates,
                preview_local_image_build,
                approve_local_image_build,
                apply_local_image_build,
                get_readiness_settings,
                preview_readiness_settings,
                preview_launch_plan,
                preview_desktop_project,
                preview_desktop_recipe,
                apply_definition,
                review_definition_trust,
                approve_definition_trust,
                detect_commands,
                save_project,
                delete_project,
                save_group,
                delete_group,
                start_target,
                stop_target,
                stop_activation,
                clear_logs
            ])
            .build(context)
            .expect("error while building Handy")
            .run(|app, event| {
                #[cfg(target_os = "macos")]
                if let tauri::RunEvent::Reopen { .. } = event {
                    if app
                        .try_state::<AppState>()
                        .is_some_and(|state| !state.automation.is_quitting())
                    {
                        show_main(app);
                    }
                    return;
                }
                if let tauri::RunEvent::ExitRequested { api, .. } = event {
                    if !app
                        .state::<AppState>()
                        .shutdown_complete
                        .load(Ordering::SeqCst)
                    {
                        api.prevent_exit();
                        begin_quit(app);
                    }
                }
            });
    }
}

#[cfg(feature = "desktop")]
pub use desktop::run;

#[cfg(not(feature = "desktop"))]
pub fn run() {}
