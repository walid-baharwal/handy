#[cfg(feature = "core")]
pub mod application;
#[cfg(feature = "core")]
pub mod cli;
#[cfg(all(test, feature = "core"))]
mod core_tests;
#[cfg(feature = "core")]
pub mod bindings;
#[cfg(feature = "core")]
mod definition_store;
#[cfg(feature = "core")]
pub mod definitions;
#[cfg(feature = "core")]
mod detector;
#[cfg(feature = "core")]
pub mod events;
#[cfg(feature = "core")]
pub mod execution_bindings;
#[cfg(feature = "core")]
mod instance;
#[cfg(feature = "core")]
pub mod ipc;
#[cfg(feature = "core")]
pub mod mcp;
mod model;
#[cfg(feature = "core")]
mod receipt_store;
#[cfg(feature = "core")]
mod runtime;
#[cfg(feature = "core")]
pub mod security;
#[cfg(feature = "core")]
mod store;

#[cfg(feature = "desktop")]
mod desktop {
    use crate::application::{
        Action, Actor, AppError, HandyApplication, LogPage, LogRequest, Operation, OperationRequest,
    };
    use crate::bindings::{
        BindingChangeRequest, BindingOperationRequest, BindingSwitchPreview, BindingView,
    };
    use crate::definitions::{
        DefinitionApplied, DefinitionApplyRequest, DefinitionPreview, DefinitionTrustReview,
        DesktopServiceChange,
    };
    use crate::execution_bindings::image_catalog_app::{
        ImageCandidatePage, ImageCatalogRequest, ImagePreviewRequest, ImageSwitchRequest,
        ImageVersionPreview,
    };
    use crate::ipc::{ConnectionStatus, LocalEndpoint};
    use crate::model::{Config, Group, HandyCommand, Project, TargetRef};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;
    use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
    use tokio::time::{interval, Duration, MissedTickBehavior};

    struct AppState {
        core: Arc<HandyApplication>,
        endpoint: LocalEndpoint,
        quitting: AtomicBool,
    }

    #[tauri::command]
    fn get_snapshot(state: State<'_, AppState>) -> Result<serde_json::Value, AppError> {
        let (snapshot, executions) = state.core.compact_desktop_snapshot()?;
        let mut snapshot = serde_json::to_value(snapshot).unwrap();
        snapshot["mcp"] = serde_json::to_value(state.endpoint.status()).unwrap();
        snapshot["desktopExecutions"] = serde_json::to_value(executions).unwrap();
        Ok(snapshot)
    }

    #[tauri::command]
    fn read_logs(request: LogRequest, state: State<'_, AppState>) -> Result<LogPage, AppError> {
        state.core.logs(request)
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
        let status = state.endpoint.set_enabled(enabled)?;
        state.core.changes.notify();
        Ok(status)
    }

    #[tauri::command]
    fn set_definition_edits(
        enabled: bool,
        state: State<'_, AppState>,
    ) -> Result<ConnectionStatus, String> {
        let status = state.endpoint.set_definition_edits(enabled)?;
        state.core.changes.notify();
        Ok(status)
    }

    #[tauri::command]
    fn list_execution_bindings(
        lab_id: String,
        service_id: String,
        state: State<'_, AppState>,
    ) -> Result<Vec<BindingView>, AppError> {
        state
            .core
            .list_desktop_bindings(&lab_id, Some(&service_id))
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
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state.core.submit(
            OperationRequest {
                request_id,
                expected_session_id,
                action: Action::Start,
                target: Some(target),
                activation_id: None,
            },
            Actor::desktop(),
        )
    }

    #[tauri::command]
    async fn stop_target(
        target: TargetRef,
        request_id: String,
        expected_session_id: String,
        state: State<'_, AppState>,
    ) -> Result<Vec<Operation>, AppError> {
        state
            .core
            .stop_desktop_target(&target, &request_id, &expected_session_id)
    }

    #[tauri::command]
    async fn stop_activation(
        activation_id: String,
        request_id: String,
        expected_session_id: String,
        state: State<'_, AppState>,
    ) -> Result<Operation, AppError> {
        state.core.submit(
            OperationRequest {
                request_id,
                expected_session_id,
                action: Action::Stop,
                target: None,
                activation_id: Some(activation_id),
            },
            Actor::desktop(),
        )
    }

    #[tauri::command]
    fn clear_logs(state: State<'_, AppState>) -> u64 {
        state.core.clear_logs()
    }

    fn show_main(app: &AppHandle) {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }

    fn begin_quit(app: &AppHandle) {
        let state = app.state::<AppState>();
        if state.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = state.endpoint.set_enabled(false);
        let core = state.core.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            core.shutdown().await;
            app.exit(0);
        });
    }

    #[cfg_attr(mobile, tauri::mobile_entry_point)]
    pub fn run() {
        tauri::Builder::default()
            .plugin(tauri_plugin_dialog::init())
            .setup(|app| {
                let directory = app.path().app_data_dir()?;
                let (core, endpoint) = tauri::async_runtime::block_on(async {
                    let core = HandyApplication::open(directory.clone())?;
                    let endpoint = LocalEndpoint::start(core.clone(), &directory)?;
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
                app.manage(AppState {
                    core,
                    endpoint,
                    quitting: AtomicBool::new(false),
                });
                let open = MenuItem::with_id(app, "open", "Open Handy", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Quit Handy", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open, &quit])?;
                let mut tray = TrayIconBuilder::new()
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
                tray.build(app)?;
                Ok(())
            })
            .on_window_event(|window, event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if !window.state::<AppState>().quitting.load(Ordering::SeqCst) {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
            })
            .invoke_handler(tauri::generate_handler![
                get_snapshot,
                read_logs,
                get_operation,
                set_mcp_access,
                set_definition_edits,
                list_execution_bindings,
                preview_binding_change,
                preview_binding_switch,
                submit_binding_operation,
                list_image_candidates,
                refresh_image_candidates,
                preview_image_version,
                apply_image_version,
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
            .build(tauri::generate_context!())
            .expect("error while building Handy")
            .run(|app, event| {
                if let tauri::RunEvent::ExitRequested { api, .. } = event {
                    if !app.state::<AppState>().quitting.load(Ordering::SeqCst) {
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
