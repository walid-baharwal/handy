//! End-to-end phase-one tests: the same application object backs desktop calls and a real MCP socket.
#[path = "external_workflow_tests.rs"]
mod external_workflow_tests;

#[path = "portable_transfer_tests.rs"]
mod portable_transfer_tests;

#[cfg(target_os = "linux")]
#[path = "live_container_settings_test.rs"]
mod live_container_settings_test;

use crate::application::{
    Action, Actor, HandyApplication, LogCursor, LogRequest, Operation, OperationRequest,
};
use crate::ipc::{connect, InstanceGuard, LocalEndpoint};
use crate::model::{Group, HandyCommand, Project, TargetKind, TargetRef};
use crate::runtime::ProcessStatus;
use crate::security::Environment;
use rmcp::{model::CallToolRequestParams, ServiceExt};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

pub(crate) struct Fixture {
    pub(crate) directory: PathBuf,
    pub(crate) app: Arc<HandyApplication>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        // Short paths also exercise macOS's 104-byte Unix socket path limit.
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut values: BTreeMap<_, _> = std::env::vars_os().collect();
        #[cfg(unix)]
        values.insert("SHELL".into(), "/bin/sh".into());
        let app = HandyApplication::with_environment(
            directory.clone(),
            Arc::new(Environment::from_values(values)),
        )
        .unwrap();
        let project = Project {
            id: "p".into(),
            name: "Lab".into(),
            base_dir: directory.display().to_string(),
            command_ids: vec![],
        };
        let commands = ["api", "db", "worker"]
            .into_iter()
            .map(|id| HandyCommand {
                id: id.into(),
                project_id: "p".into(),
                name: id.into(),
                command: long_running(id),
                cwd: ".".into(),
                stop_command: None,
                status_command: None,
            })
            .collect();
        app.save_project(project, commands, 1).unwrap();
        for (id, commands) in [
            ("first", vec!["api", "db"]),
            ("second", vec!["worker", "db"]),
        ] {
            app.save_group(
                Group {
                    id: id.into(),
                    name: id.into(),
                    targets: commands.into_iter().map(command_target).collect(),
                },
                app.snapshot().config_revision,
            )
            .unwrap();
        }
        Self { directory, app }
    }

    pub(crate) async fn close(self) {
        let Fixture { directory, app } = self;
        close_profile(app, &directory).await;
    }
}

pub(crate) async fn close_profile(app: Arc<HandyApplication>, directory: &std::path::Path) {
    shutdown_owner(app, directory).await;
    timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::remove_dir_all(directory) {
                Ok(()) => return,
                #[cfg(windows)]
                Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
                    // Process-tree shutdown can finish before Windows releases a
                    // descendant's last directory or file handle.
                    sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("Could not remove the fixture profile: {error}"),
            }
        }
    })
    .await
    .expect("Windows did not release the fixture profile handles");
}

pub(crate) async fn shutdown_owner(app: Arc<HandyApplication>, directory: &std::path::Path) {
    app.shutdown().await;
    drop(app);
    timeout(Duration::from_secs(5), async {
        loop {
            match InstanceGuard::acquire(directory) {
                Ok(_owner) => return,
                Err(error) if error.contains("HANDY_ALREADY_RUNNING") => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Could not reacquire fixture profile ownership: {error}"),
            }
        }
    })
    .await
    .expect("fixture owner did not close its receipt database");
}

#[cfg(unix)]
fn long_running(id: &str) -> String {
    format!("printf started >> {id}.starts; printf '{id} ready\\n'; sleep 300")
}
#[cfg(windows)]
fn long_running(id: &str) -> String {
    format!("Add-Content -Path '{id}.starts' -Value 'started'; Write-Output '{id} ready'; Start-Sleep -Seconds 300")
}

fn command_target(id: &str) -> TargetRef {
    TargetRef {
        kind: TargetKind::Command,
        id: id.into(),
    }
}
fn group_target(id: &str) -> TargetRef {
    TargetRef {
        kind: TargetKind::Group,
        id: id.into(),
    }
}

fn start_request(app: &HandyApplication, target: TargetRef) -> OperationRequest {
    OperationRequest {
        request_id: Uuid::new_v4().to_string(),
        expected_session_id: app.changes.session_id.clone(),
        action: Action::Start,
        target: Some(target),
        activation_id: None,
    }
}

async fn finished(app: &HandyApplication, receipt: &Operation) -> Operation {
    timeout(Duration::from_secs(30), async {
        loop {
            let operation = app.operation(&receipt.id).unwrap();
            if !matches!(operation.state.as_str(), "queued" | "running") {
                return operation;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("operation did not finish")
}

async fn wait_started(directory: &std::path::Path, id: &str) {
    let marker = directory.join(format!("{id}.starts"));
    let deadline = Duration::from_secs(if cfg!(windows) { 60 } else { 20 });
    timeout(deadline, async {
        loop {
            if std::fs::read_to_string(&marker).is_ok_and(|text| text.contains("started")) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("shell did not write the {id} launch marker"));
}

async fn release(app: &Arc<HandyApplication>, activation: &str, actor: Actor) -> Operation {
    let receipt = app
        .submit(
            OperationRequest {
                request_id: Uuid::new_v4().to_string(),
                expected_session_id: app.changes.session_id.clone(),
                action: Action::Stop,
                target: None,
                activation_id: Some(activation.into()),
            },
            actor,
        )
        .unwrap();
    finished(app, &receipt).await
}

#[tokio::test]
async fn ui_and_real_mcp_share_services_and_preserve_two_recipe_owners_after_disconnect() {
    let fixture = Fixture::new();
    let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
    assert!(!endpoint.status().enabled);
    let status = endpoint.set_enabled(true).unwrap();
    let client = ()
        .serve(
            connect(&PathBuf::from(status.connection_file.clone()))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let tools = client.list_all_tools().await.unwrap();
    for name in [
        "handy_snapshot",
        "handy_effective_config",
        "handy_list_projects",
        "handy_list_recipes",
        "handy_list_services",
        "handy_health",
        "handy_start",
        "handy_stop",
        "handy_operation",
        "handy_logs",
        "handy_list_activations",
        "handy_list_operations",
    ] {
        assert!(
            tools.iter().any(|tool| tool.name == name),
            "missing MCP tool {name}"
        );
    }
    for (name, arguments) in [
        ("handy_start", ["requestId", "expectedSessionId", "target"]),
        (
            "handy_stop",
            ["requestId", "expectedSessionId", "activationId"],
        ),
    ] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let required = tool.input_schema["required"].as_array().unwrap();
        assert_eq!(required.len(), arguments.len());
        for argument in arguments {
            assert!(required.contains(&json!(argument)));
        }
    }

    // The desktop adapter submits directly to the shared layer.
    let ui = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &ui).await.state, "succeeded");
    let request_id = Uuid::new_v4().to_string();
    let arguments = json!({"requestId":request_id,"expectedSessionId":fixture.app.changes.session_id,"target":{"kind":"group","id":"second"}});
    let call = || {
        CallToolRequestParams::new("handy_start")
            .with_arguments(arguments.as_object().unwrap().clone())
    };
    let response = client.call_tool(call()).await.unwrap();
    assert_eq!(response.is_error, Some(false));
    let agent: Operation = serde_json::from_value(response.structured_content.unwrap()).unwrap();
    let retried: Operation = serde_json::from_value(
        client
            .call_tool(call())
            .await
            .unwrap()
            .structured_content
            .unwrap(),
    )
    .unwrap();
    assert_eq!(agent.id, retried.id);
    assert_eq!(agent.activation_id, retried.activation_id);
    assert_eq!(finished(&fixture.app, &agent).await.state, "succeeded");

    let snapshot = client
        .call_tool(CallToolRequestParams::new("handy_snapshot"))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(
        snapshot["runtime"],
        serde_json::to_value(&fixture.app.snapshot().runtime).unwrap()
    );
    let mut projected_activations =
        serde_json::to_value(&fixture.app.snapshot().activations).unwrap();
    fixture
        .app
        .runtime
        .environment
        .project_agent(&mut projected_activations);
    assert_eq!(snapshot["activations"], projected_activations);
    wait_started(&fixture.directory, "db").await;
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("db.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );
    assert_eq!(fixture.app.snapshot().activations.len(), 2);
    client.cancel().await.unwrap();
    sleep(Duration::from_millis(30)).await;
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );

    let stopped = release(
        &fixture.app,
        ui.activation_id.as_ref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert!(stopped
        .results
        .iter()
        .any(|result| result.command_id == "db" && result.outcome == "retained"));
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    assert_eq!(
        fixture.app.runtime.entry("worker").status,
        ProcessStatus::Running
    );

    // Reconnect with a new connection identity and explicitly release the durable activation ID.
    let reconnected = ()
        .serve(
            connect(&PathBuf::from(status.connection_file))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let response = reconnected
        .call_tool(CallToolRequestParams::new("handy_snapshot"))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(response["sessionId"], fixture.app.changes.session_id);
    let response = reconnected.call_tool(CallToolRequestParams::new("handy_stop").with_arguments(json!({"requestId":Uuid::new_v4().to_string(),"expectedSessionId":fixture.app.changes.session_id,"activationId":agent.activation_id}).as_object().unwrap().clone())).await.unwrap();
    let stop: Operation = serde_json::from_value(response.structured_content.unwrap()).unwrap();
    assert_eq!(finished(&fixture.app, &stop).await.state, "succeeded");
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        fixture.app.runtime.entry("worker").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("db.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );
    reconnected.cancel().await.unwrap();
    drop(endpoint);
    fixture.close().await;
}

#[tokio::test]
async fn concurrent_identical_requests_have_one_activation_and_conflicting_retry_is_rejected() {
    let fixture = Fixture::new();
    let request = start_request(&fixture.app, command_target("api"));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let app = fixture.app.clone();
        let request = request.clone();
        tasks.spawn(async move { app.submit(request, Actor::agent()).unwrap() });
    }
    let mut receipts = Vec::new();
    while let Some(receipt) = tasks.join_next().await {
        receipts.push(receipt.unwrap());
    }
    assert!(receipts.iter().all(|receipt| receipt.id == receipts[0].id));
    assert_eq!(fixture.app.snapshot().activations.len(), 1);
    assert_eq!(
        finished(&fixture.app, &receipts[0]).await.state,
        "succeeded"
    );
    let mut conflict = request;
    conflict.target = Some(command_target("worker"));
    assert_eq!(
        fixture
            .app
            .submit(conflict, Actor::agent())
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    wait_started(&fixture.directory, "api").await;
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("api.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );
    fixture.close().await;
}

#[tokio::test]
async fn two_runs_of_the_same_recipe_have_independent_acquisitions_and_one_process() {
    let fixture = Fixture::new();
    let first = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    let second = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    assert_ne!(first.activation_id, second.activation_id);
    finished(&fixture.app, &first).await;
    finished(&fixture.app, &second).await;
    wait_started(&fixture.directory, "db").await;
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("db.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );
    let released = release(
        &fixture.app,
        first.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert!(released
        .results
        .iter()
        .all(|result| result.outcome == "retained"));
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    release(
        &fixture.app,
        second.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simultaneous_agents_acquire_one_service_generation_and_release_independently() {
    let fixture = Fixture::new();
    let ready = Arc::new(tokio::sync::Barrier::new(3));
    let [first, second] = [Actor::agent(), Actor::agent()].map(|actor| {
        let app = fixture.app.clone();
        let ready = ready.clone();
        let request = start_request(&app, command_target("db"));
        tokio::spawn(async move {
            ready.wait().await;
            app.submit(request, actor).unwrap()
        })
    });
    ready.wait().await;
    let (first, second) = tokio::join!(first, second);
    let first = finished(&fixture.app, &first.unwrap()).await;
    let second = finished(&fixture.app, &second.unwrap()).await;

    assert_eq!(first.state, "succeeded");
    assert_eq!(second.state, "succeeded");
    assert_ne!(first.request_id, second.request_id);
    assert_ne!(first.actor.session_id, second.actor.session_id);
    assert_ne!(first.activation_id, second.activation_id);
    let generation = first.results[0].generation_id.as_deref().unwrap();
    assert_eq!(second.results[0].generation_id.as_deref(), Some(generation));
    wait_started(&fixture.directory, "db").await;
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("db.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );

    let first_release = release(
        &fixture.app,
        first.activation_id.as_deref().unwrap(),
        first.actor.clone(),
    )
    .await;
    assert_eq!(first_release.results[0].outcome, "retained");
    let retained = fixture.app.runtime.entry("db");
    assert_eq!(retained.generation_id.as_deref(), Some(generation));
    assert_eq!(retained.status, ProcessStatus::Running);

    let second_release = release(
        &fixture.app,
        second.activation_id.as_deref().unwrap(),
        second.actor.clone(),
    )
    .await;
    assert_eq!(second_release.results[0].outcome, "stopped");
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

fn legacy_snapshot(app: &HandyApplication) -> serde_json::Value {
    let snapshot = app.snapshot();
    let operations: BTreeMap<_, _> = snapshot
        .operations
        .into_iter()
        .map(|operation| (operation.request_id.clone(), operation))
        .collect();
    let activations: BTreeMap<_, _> = snapshot
        .activations
        .into_iter()
        .map(|activation| (activation.id.clone(), activation))
        .collect();
    json!({"operations": operations, "activations": activations})
}

fn install_legacy_snapshot(directory: &std::path::Path, journal: &serde_json::Value) {
    std::fs::remove_file(directory.join("operations.v2.sqlite3")).unwrap();
    std::fs::write(
        directory.join("operations.v1.json"),
        serde_json::to_vec(journal).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn migrated_full_journal_accepts_fresh_ui_and_mcp_work_and_retries_after_reopen() {
    let Fixture { directory, app } = Fixture::new();
    let historical = app
        .submit(start_request(&app, command_target("api")), Actor::desktop())
        .unwrap();
    finished(&app, &historical).await;
    let mut journal = legacy_snapshot(&app);
    shutdown_owner(app, &directory).await;

    let history = journal["operations"].as_object_mut().unwrap();
    while history.len() < 4097 {
        let mut entry = historical.clone();
        entry.id = Uuid::new_v4().to_string();
        entry.request_id = Uuid::new_v4().to_string();
        history.insert(
            entry.request_id.clone(),
            serde_json::to_value(entry).unwrap(),
        );
    }
    install_legacy_snapshot(&directory, &journal);

    let fixture = Fixture {
        app: HandyApplication::open(directory.clone()).unwrap(),
        directory,
    };
    let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    let client = ()
        .serve(
            connect(&PathBuf::from(status.connection_file))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let ui = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::desktop(),
        )
        .unwrap();
    finished(&fixture.app, &ui).await;
    let start_arguments = json!({
        "requestId": Uuid::new_v4().to_string(),
        "expectedSessionId": fixture.app.changes.session_id,
        "target": {"kind": "group", "id": "second"}
    });
    let agent: Operation = serde_json::from_value(
        client
            .call_tool(
                CallToolRequestParams::new("handy_start")
                    .with_arguments(start_arguments.as_object().unwrap().clone()),
            )
            .await
            .unwrap()
            .structured_content
            .unwrap(),
    )
    .unwrap();
    finished(&fixture.app, &agent).await;
    assert_eq!(fixture.app.snapshot().operations.len(), 4099);
    assert_eq!(fixture.app.compact_snapshot().unwrap().operations.len(), 12);

    let envelope_budget = 64 * 1024;
    let legacy_error = fixture
        .app
        .bounded_agent_snapshot(true, envelope_budget)
        .unwrap_err();
    assert_eq!(legacy_error.code, "RESPONSE_TOO_LARGE");
    let inventory = fixture
        .app
        .bounded_agent_snapshot(false, envelope_budget)
        .unwrap();
    assert!(inventory["operations"].as_array().unwrap().is_empty());
    let full_budget = 16 * 1024 * 1024 - 4096;
    let complete = fixture
        .app
        .bounded_agent_snapshot(true, full_budget)
        .unwrap();
    assert_eq!(complete["operations"].as_array().unwrap().len(), 4099);
    assert!(
        serde_json::to_vec(&rmcp::model::CallToolResult::structured(complete))
            .unwrap()
            .len()
            < full_budget
    );

    let ui_stop_key = Uuid::new_v4().to_string();
    let ui_stop = fixture
        .app
        .stop_desktop_target(
            &group_target("first"),
            &ui_stop_key,
            &fixture.app.changes.session_id,
        )
        .unwrap()
        .remove(0);
    let ui_result = finished(&fixture.app, &ui_stop).await;
    assert_eq!(ui_result.state, "succeeded");
    assert!(ui_result
        .results
        .iter()
        .any(|result| result.command_id == "db" && result.outcome == "retained"));
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    assert_eq!(
        fixture.app.runtime.entry("worker").status,
        ProcessStatus::Running
    );
    assert_eq!(
        fixture
            .app
            .stop_desktop_target(
                &group_target("first"),
                &ui_stop_key,
                &fixture.app.changes.session_id
            )
            .unwrap()[0]
            .id,
        ui_stop.id
    );

    let stop_arguments = json!({
        "requestId": Uuid::new_v4().to_string(),
        "expectedSessionId": fixture.app.changes.session_id,
        "activationId": agent.activation_id
    });
    let stop_call = || {
        CallToolRequestParams::new("handy_stop")
            .with_arguments(stop_arguments.as_object().unwrap().clone())
    };
    let stopped: Operation = serde_json::from_value(
        client
            .call_tool(stop_call())
            .await
            .unwrap()
            .structured_content
            .unwrap(),
    )
    .unwrap();
    assert_eq!(finished(&fixture.app, &stopped).await.state, "succeeded");
    let retry: Operation = serde_json::from_value(
        client
            .call_tool(stop_call())
            .await
            .unwrap()
            .structured_content
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retry.id, stopped.id);
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        fixture.app.runtime.entry("worker").status,
        ProcessStatus::Stopped
    );
    assert_eq!(fixture.app.snapshot().operations.len(), 4101);
    assert_eq!(
        fixture.app.operation(&historical.request_id).unwrap().id,
        historical.id
    );
    client.cancel().await.unwrap();
    drop(endpoint);
    let old_session = fixture.app.changes.session_id.clone();
    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    let app = HandyApplication::open(directory.clone()).unwrap();
    assert_eq!(
        app.stop_desktop_target(&group_target("first"), &ui_stop_key, &old_session)
            .unwrap()[0]
            .id,
        ui_stop.id
    );
    let endpoint = LocalEndpoint::start(app.clone(), &directory).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    let client = ()
        .serve(
            connect(&PathBuf::from(status.connection_file))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let retried: Operation = serde_json::from_value(
        client
            .call_tool(stop_call())
            .await
            .unwrap()
            .structured_content
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retried.id, stopped.id);
    let mut stale = start_request(&app, command_target("api"));
    stale.expected_session_id = old_session;
    assert_eq!(
        app.submit(stale, Actor::desktop()).unwrap_err().code,
        "SESSION_CHANGED"
    );
    client.cancel().await.unwrap();
    drop(endpoint);
    Fixture { directory, app }.close().await;
}

#[tokio::test]
async fn pending_start_limit_keeps_release_admission_and_fifo_order() {
    let fixture = Fixture::new();
    let existing = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &existing).await.state, "succeeded");
    wait_started(&fixture.directory, "db").await;

    fixture.app.set_start_limit(1);
    let pending = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(
        fixture
            .app
            .submit(
                start_request(&fixture.app, command_target("worker")),
                Actor::agent()
            )
            .unwrap_err()
            .code,
        "RUNTIME_BUSY"
    );
    let released = fixture
        .app
        .stop_desktop_target(
            &command_target("db"),
            &Uuid::new_v4().to_string(),
            &fixture.app.changes.session_id,
        )
        .unwrap()
        .remove(0);
    assert_eq!(released.state, "queued");
    assert_eq!(
        finished(&fixture.app, &released).await.results[0].outcome,
        "stopped"
    );
    assert_eq!(
        fixture.app.operation(&pending.id).unwrap().state,
        "succeeded"
    );
    fixture.close().await;
}

#[tokio::test]
async fn start_returns_before_slow_checks_and_stop_is_ordered_after_start() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        let probe = "printf started > ordered-probe.starts; while [ ! -f ordered-probe.finish ]; do sleep 0.05; done; exit 1";
        #[cfg(windows)]
        let probe = "Set-Content ordered-probe.starts started; while (!(Test-Path ordered-probe.finish)) { Start-Sleep -Milliseconds 50 }; exit 1";
        command.status_command = Some(probe.into());
    });
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(receipt.state, "queued");
    assert_eq!(
        fixture.app.operation(&receipt.request_id).unwrap().id,
        receipt.id
    );
    let stop = fixture
        .app
        .submit(
            OperationRequest {
                request_id: Uuid::new_v4().to_string(),
                expected_session_id: fixture.app.changes.session_id.clone(),
                action: Action::Stop,
                target: None,
                activation_id: receipt.activation_id.clone(),
            },
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(stop.state, "queued");
    wait_started(&fixture.directory, "ordered-probe").await;
    std::fs::write(fixture.directory.join("ordered-probe.finish"), "allow exit").unwrap();
    assert_eq!(finished(&fixture.app, &receipt).await.state, "succeeded");
    let stopped = finished(&fixture.app, &stop).await;
    assert_eq!(stopped.state, "succeeded");
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test]
async fn individual_stop_cannot_break_another_recipe_and_edits_are_guarded() {
    let fixture = Fixture::new();
    let group = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    finished(&fixture.app, &group).await;
    let stop = fixture
        .app
        .stop_desktop_target(
            &command_target("db"),
            &Uuid::new_v4().to_string(),
            &fixture.app.changes.session_id,
        )
        .unwrap();
    let stop = finished(&fixture.app, &stop[0]).await;
    assert_eq!(stop.results[0].outcome, "retained");
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    commands
        .iter_mut()
        .find(|command| command.id == "api")
        .unwrap()
        .command = "different".into();
    assert!(fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision
        )
        .is_err());
    assert_eq!(
        fixture.app.delete_group("second", 1).unwrap_err().code,
        "CONFIG_CONFLICT"
    );
    fixture.close().await;
}

#[tokio::test]
async fn partial_launch_failure_keeps_successes_visible_and_can_be_released() {
    let fixture = Fixture::new();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    commands
        .iter_mut()
        .find(|command| command.id == "api")
        .unwrap()
        .cwd = "missing-directory".into();
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    let operation = finished(&fixture.app, &receipt).await;
    assert_eq!(operation.state, "partial");
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Failed
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    release(
        &fixture.app,
        receipt.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test]
async fn receipts_survive_restart_without_replay_and_epoch_changes_require_refresh() {
    let fixture = Fixture::new();
    let request = start_request(&fixture.app, command_target("api"));
    let receipt = fixture.app.submit(request.clone(), Actor::agent()).unwrap();
    finished(&fixture.app, &receipt).await;
    wait_started(&fixture.directory, "api").await;
    let old_session = fixture.app.changes.session_id.clone();
    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    let restarted = HandyApplication::open(directory.clone()).unwrap();
    assert_ne!(old_session, restarted.changes.session_id);
    let retried = restarted.submit(request, Actor::agent()).unwrap();
    assert_eq!(retried.id, receipt.id);
    assert_eq!(
        restarted.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    assert_eq!(restarted.snapshot().activations[0].state, "interrupted");
    let mut stale = start_request(&restarted, command_target("api"));
    stale.expected_session_id = old_session;
    assert_eq!(
        restarted.submit(stale, Actor::agent()).unwrap_err().code,
        "SESSION_CHANGED"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("api.starts"))
            .unwrap()
            .matches("started")
            .count(),
        1
    );
    Fixture {
        directory,
        app: restarted,
    }
    .close()
    .await;
}

#[tokio::test]
async fn unavailable_disabled_and_revoked_connections_do_not_create_a_runtime() {
    let fixture = Fixture::new();
    let path = fixture.directory.join("ipc/connection.json");
    assert!(connect(&path)
        .await
        .err()
        .unwrap()
        .contains("HANDY_UNAVAILABLE"));
    let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
    endpoint.set_enabled(true).unwrap();
    let client = ().serve(connect(&path).await.unwrap()).await.unwrap();
    endpoint.set_enabled(false).unwrap();
    if let Ok(response) = client
        .call_tool(CallToolRequestParams::new("handy_snapshot"))
        .await
    {
        assert_eq!(response.is_error, Some(true));
        assert_eq!(
            response.structured_content.unwrap()["error"]["code"],
            "ACCESS_REVOKED"
        );
    }
    assert!(fixture.app.snapshot().activations.is_empty());
    let _ = client.cancel().await;
    drop(endpoint);
    fixture.close().await;
}

#[test]
fn only_one_runtime_owner_can_hold_a_data_directory() {
    let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
    let owner = InstanceGuard::acquire(&directory).unwrap();
    assert!(InstanceGuard::acquire(&directory).is_err());
    drop(owner);
    let owner = InstanceGuard::acquire(&directory).unwrap();
    drop(owner);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn log_limits_redaction_and_cursors_survive_clear_and_restart() {
    let fixture = Fixture::new();
    let mut values: BTreeMap<_, _> = std::env::vars_os().collect();
    values.insert("HANDY_TEST_SECRET".into(), "private-fixture-value".into());
    let env = Arc::new(Environment::from_values(values));
    let directory = fixture.directory.join("secrets");
    let app = HandyApplication::with_environment(directory.clone(), env).unwrap();
    let project = Project {
        id: "p".into(),
        name: "p".into(),
        base_dir: directory.display().to_string(),
        command_ids: vec![],
    };
    #[cfg(unix)]
    let script = "printf '%s\\n' \"$HANDY_TEST_SECRET\"; i=0; while [ $i -lt 100 ]; do printf 'éééééééééééééééééééé\\n'; i=$((i+1)); done";
    #[cfg(windows)]
    let script =
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new(); Write-Output $env:HANDY_TEST_SECRET; 1..100 | ForEach-Object { Write-Output ('é' * 20) }";
    app.save_project(
        project,
        vec![HandyCommand {
            id: "logs".into(),
            project_id: "p".into(),
            name: "logs".into(),
            command: script.into(),
            cwd: ".".into(),
            stop_command: None,
            status_command: None,
        }],
        1,
    )
    .unwrap();
    let receipt = app
        .submit(
            start_request(&app, command_target("logs")),
            Actor::desktop(),
        )
        .unwrap();
    finished(&app, &receipt).await;
    timeout(Duration::from_secs(20), async {
        while app.runtime.log_snapshot().len() < 100 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Expected the fixture to emit its UTF-8 log lines");
    let mut cursor = None;
    let mut count = 0;
    loop {
        let page = app
            .logs(LogRequest {
                cursor,
                max_entries: Some(7),
                max_bytes: Some(1024),
                ..Default::default()
            })
            .unwrap();
        assert!(page.entries.len() <= 7);
        assert!(
            page.entries
                .iter()
                .map(|entry| serde_json::to_vec(entry).unwrap().len())
                .sum::<usize>()
                <= 1024
        );
        assert!(!serde_json::to_string(&page)
            .unwrap()
            .contains("private-fixture-value"));
        count += page.entries.len();
        cursor = Some(page.cursor);
        if !page.has_more {
            break;
        }
    }
    assert!(count >= 100);
    assert!(!app.agent_snapshot().to_string().contains(script));
    app.clear_logs();
    let gap = app
        .logs(LogRequest {
            cursor: Some(LogCursor {
                lab_id: None,
                session_id: app.changes.session_id.clone(),
                sequence: 0,
            }),
            ..Default::default()
        })
        .unwrap();
    assert!(gap.gap);
    let reset = app
        .logs(LogRequest {
            cursor: Some(LogCursor {
                lab_id: None,
                session_id: "old-runtime".into(),
                sequence: u64::MAX,
            }),
            ..Default::default()
        })
        .unwrap();
    assert!(reset.reset);
    assert_eq!(
        app.logs(LogRequest {
            max_entries: Some(1001),
            ..Default::default()
        })
        .err()
        .unwrap()
        .code,
        "INVALID_LIMIT"
    );
    close_profile(app, &directory).await;
    fixture.close().await;
}

#[tokio::test]
async fn interrupted_receipts_are_not_replayed_and_live_owners_cannot_be_duplicated() {
    let fixture = Fixture::new();
    assert!(HandyApplication::open(fixture.directory.clone()).is_err());
    let request = start_request(&fixture.app, command_target("api"));
    let receipt = fixture.app.submit(request.clone(), Actor::agent()).unwrap();
    finished(&fixture.app, &receipt).await;
    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    // Simulate the last checkpoint being the accepted receipt when the process crashes.
    let database = rusqlite::Connection::open(directory.join("operations.v2.sqlite3")).unwrap();
    database.execute(
        "UPDATE operations SET state = 'queued', payload = json_set(payload, '$.state', 'queued') WHERE request_id = ?1",
        [&receipt.request_id],
    ).unwrap();
    drop(database);
    let restarted = HandyApplication::open(directory.clone()).unwrap();
    let retried = restarted.submit(request, Actor::agent()).unwrap();
    assert_eq!(retried.id, receipt.id);
    assert_eq!(retried.state, "interrupted");
    assert_eq!(retried.error.unwrap().code, "RUNTIME_RESTARTED");
    assert_eq!(
        restarted.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    Fixture {
        directory,
        app: restarted,
    }
    .close()
    .await;
}

#[tokio::test]
async fn externally_surviving_service_is_observed_but_recipe_release_does_not_stop_it() {
    let fixture = Fixture::new();
    std::fs::write(fixture.directory.join("external.marker"), "running").unwrap();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    let command = commands
        .iter_mut()
        .find(|command| command.id == "db")
        .unwrap();
    #[cfg(unix)]
    {
        command.status_command = Some("test -f external.marker".into());
        command.stop_command = Some("rm external.marker".into());
    }
    #[cfg(windows)]
    {
        command.status_command =
            Some("if (Test-Path external.marker) { exit 0 } else { exit 1 }".into());
        command.stop_command = Some("Remove-Item external.marker".into());
    }
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    timeout(Duration::from_secs(20), async {
        loop {
            fixture.app.reconcile().await;
            if fixture.app.runtime.entry("db").status == ProcessStatus::Running {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("external status did not converge to running");
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    assert!(!fixture.app.runtime.entry("db").managed);
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::agent(),
        )
        .unwrap();
    finished(&fixture.app, &receipt).await;
    assert!(!fixture.directory.join("db.starts").exists());
    let stopped = release(
        &fixture.app,
        receipt.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(stopped.results[0].outcome, "external_or_stopped");
    assert!(fixture.directory.join("external.marker").exists());
    fixture.app.shutdown().await;
    assert!(fixture.directory.join("external.marker").exists());
    // An explicit desktop target stop retains the existing configured cleanup capability.
    let direct = fixture.app.stop_desktop_target(
        &command_target("db"),
        &Uuid::new_v4().to_string(),
        &fixture.app.changes.session_id,
    );
    assert_eq!(direct.err().unwrap().code, "SHUTTING_DOWN");
    fixture.close().await;
}

#[tokio::test]
async fn oversized_log_lines_are_bounded_and_response_truncation_advances_the_cursor() {
    let fixture = Fixture::new();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    let command = commands
        .iter_mut()
        .find(|command| command.id == "api")
        .unwrap();
    #[cfg(unix)]
    {
        command.command = "head -c 200000 /dev/zero | tr '\\0' 'x'; printf '\\n'; head -c 8000 /dev/zero | tr '\\0' 'é'; printf '\\n'".into();
    }
    #[cfg(windows)]
    {
        command.command = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new(); Write-Output ('x' * 200000); Write-Output ('é' * 8000)".into();
    }
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::desktop(),
        )
        .unwrap();
    finished(&fixture.app, &receipt).await;
    timeout(Duration::from_secs(20), async {
        while !fixture
            .app
            .runtime
            .log_snapshot()
            .iter()
            .any(|entry| entry.text == "[oversized log line omitted]")
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Expected the oversized line fixture to be captured");
    let mut cursor = None;
    for _ in 0..10 {
        let page = fixture
            .app
            .logs(LogRequest {
                cursor: cursor.clone(),
                max_bytes: Some(1024),
                ..Default::default()
            })
            .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 1024);
        if let Some(previous) = &cursor {
            assert!(page.cursor.sequence >= previous.sequence);
        }
        cursor = Some(page.cursor);
        if !page.has_more {
            fixture.close().await;
            return;
        }
    }
    panic!("log cursor did not advance past a large entry");
}

#[tokio::test]
async fn legacy_projection_remains_v1_and_runtime_does_not_write_v2_definitions() {
    let fixture = Fixture::new();
    let saved = std::fs::read(fixture.directory.join("config.v2.json")).unwrap();
    let snapshot = fixture.app.snapshot();
    assert_eq!(snapshot.config.schema_version, 1);
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    finished(&fixture.app, &receipt).await;
    assert_eq!(
        std::fs::read(fixture.directory.join("config.v2.json")).unwrap(),
        saved
    );
    let agent = fixture.app.agent_snapshot();
    assert!(!agent.to_string().contains("printf started"));
    assert_eq!(
        agent["runtime"],
        serde_json::to_value(&snapshot_runtime(&fixture.app)).unwrap()
    );
    fixture.close().await;
}

fn snapshot_runtime(app: &HandyApplication) -> Vec<crate::runtime::RuntimeEntry> {
    app.snapshot().runtime
}

fn edit_command(fixture: &Fixture, id: &str, edit: impl FnOnce(&mut HandyCommand)) {
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    edit(
        commands
            .iter_mut()
            .find(|command| command.id == id)
            .unwrap(),
    );
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
}

fn activation_services(app: &HandyApplication, operation: &Operation) -> Vec<String> {
    app.snapshot()
        .activations
        .into_iter()
        .find(|activation| Some(&activation.id) == operation.activation_id.as_ref())
        .unwrap()
        .service_ids
}

#[tokio::test]
async fn partial_release_keeps_only_failed_cleanup_after_child_exit() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        {
            command.command =
                "printf started > api.starts; while [ ! -f api.exit ]; do sleep 0.05; done; touch api.exited".into();
            command.stop_command = Some("printf run >> cleanup.calls; if [ ! -f api.exit ]; then touch api.exit; while [ ! -f api.exited ]; do sleep 0.05; done; exit 1; fi; printf done > cleanup.done".into());
            command.status_command = Some("exit 1".into());
        }
        #[cfg(windows)]
        {
            command.command = "Set-Content api.starts started; while (!(Test-Path -LiteralPath api.exit)) { Start-Sleep -Milliseconds 50 }; Set-Content api.exited exiting".into();
            command.stop_command = Some("Add-Content cleanup.calls run; if (!(Test-Path api.exit)) { New-Item api.exit | Out-Null; while (!(Test-Path -LiteralPath api.exited)) { Start-Sleep -Milliseconds 50 }; exit 1 }; Set-Content cleanup.done done".into());
            command.status_command = Some("exit 1".into());
        }
    });
    let first = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::desktop(),
        )
        .unwrap();
    let second = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("second")),
            Actor::agent(),
        )
        .unwrap();
    finished(&fixture.app, &first).await;
    finished(&fixture.app, &second).await;
    wait_started(&fixture.directory, "api").await;
    wait_started(&fixture.directory, "db").await;
    let request = OperationRequest {
        request_id: Uuid::new_v4().to_string(),
        expected_session_id: fixture.app.changes.session_id.clone(),
        action: Action::Stop,
        target: None,
        activation_id: first.activation_id.clone(),
    };
    let receipt = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap();
    let failed = finished(&fixture.app, &receipt).await;
    assert_eq!(failed.state, "partial");
    assert_eq!(failed.results[0].outcome, "failed");
    assert_eq!(failed.results[1].outcome, "retained");
    assert_eq!(activation_services(&fixture.app, &first), ["api"]);
    fixture.app.reconcile().await;
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    assert!(fixture.app.runtime.entry("api").cleanup_pending);
    let retry = fixture.app.submit(request, Actor::desktop()).unwrap();
    assert_eq!(retry.id, failed.id);
    assert_eq!(retry.state, "partial");
    release(
        &fixture.app,
        second.activation_id.as_deref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("cleanup.calls"))
            .unwrap()
            .matches("run")
            .count(),
        1
    );
    let recovered = release(
        &fixture.app,
        first.activation_id.as_deref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert_eq!(recovered.service_ids, ["api"]);
    assert_eq!(recovered.state, "succeeded");
    assert!(activation_services(&fixture.app, &first).is_empty());
    assert!(!fixture.app.runtime.entry("api").cleanup_pending);
    assert!(fixture.directory.join("cleanup.done").exists());
    assert_eq!(
        std::fs::read_to_string(fixture.directory.join("cleanup.calls"))
            .unwrap()
            .matches("run")
            .count(),
        2
    );
    fixture.close().await;
}

#[tokio::test]
async fn failed_spawn_holds_nothing_and_does_not_retain_a_later_launch() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| command.cwd = "absent".into());
    let first = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &first).await.state, "failed");
    assert!(activation_services(&fixture.app, &first).is_empty());
    edit_command(&fixture, "api", |command| command.cwd = ".".into());
    let second = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &second).await.state, "succeeded");
    wait_started(&fixture.directory, "api").await;
    let stopped = release(
        &fixture.app,
        second.activation_id.as_deref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(stopped.results[0].outcome, "stopped");
    fixture.close().await;
}

#[tokio::test]
async fn later_queued_start_does_not_retain_an_earlier_stop_or_change_its_retry() {
    let fixture = Fixture::new();
    let target = command_target("db");
    let first = fixture
        .app
        .submit(
            start_request(&fixture.app, target.clone()),
            Actor::desktop(),
        )
        .unwrap();
    finished(&fixture.app, &first).await;
    wait_started(&fixture.directory, "db").await;
    let key = Uuid::new_v4().to_string();
    let session = &fixture.app.changes.session_id;
    let stop = fixture
        .app
        .stop_desktop_target(&target, &key, session)
        .unwrap()
        .remove(0);
    let second = fixture
        .app
        .submit(
            start_request(&fixture.app, target.clone()),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(
        finished(&fixture.app, &stop).await.results[0].outcome,
        "stopped"
    );
    finished(&fixture.app, &second).await;
    timeout(Duration::from_secs(10), async {
        while !std::fs::read_to_string(fixture.directory.join("db.starts"))
            .is_ok_and(|text| text.matches("started").count() >= 2)
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let retried = fixture
        .app
        .stop_desktop_target(
            &target,
            &key.to_ascii_uppercase(),
            &session.to_ascii_uppercase(),
        )
        .unwrap()
        .remove(0);
    assert_eq!(retried.id, stop.id);
    assert_eq!(retried.activation_id, first.activation_id);
    assert_eq!(
        fixture
            .app
            .stop_desktop_target(&command_target("api"), &key, session)
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    let mut bad_retry = start_request(&fixture.app, target);
    bad_retry.request_id = key;
    assert_eq!(
        fixture
            .app
            .submit(bad_retry, Actor::desktop())
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    fixture.close().await;
}

#[tokio::test]
async fn stale_status_probe_does_not_publish_after_configuration_edit() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        let probe = "printf started > probe.starts; while [ ! -f probe.finish ]; do sleep 0.05; done; exit 0";
        #[cfg(windows)]
        let probe = "Set-Content probe.starts started; while (!(Test-Path probe.finish)) { Start-Sleep -Milliseconds 50 }; exit 0";
        command.status_command = Some(probe.into());
    });
    let app = fixture.app.clone();
    let probe = tokio::spawn(async move { app.reconcile().await });
    wait_started(&fixture.directory, "probe").await;
    edit_command(&fixture, "api", |command| command.status_command = None);
    let edited = fixture.app.snapshot();
    std::fs::write(fixture.directory.join("probe.finish"), "allow exit").unwrap();
    probe.await.unwrap();
    let reconciled = fixture.app.snapshot();
    assert_eq!(edited.revision, reconciled.revision);
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test]
async fn unrecordable_receipt_has_no_effect_and_can_be_retried_after_storage_recovers() {
    let fixture = Fixture::new();
    fixture.app.forbid_receipt_writes(true);
    let request = start_request(&fixture.app, command_target("api"));
    let error = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap_err();
    assert_eq!(error.code, "RECEIPT_WRITE_FAILED");
    assert!(fixture.app.snapshot().operations.is_empty());
    assert!(fixture.app.snapshot().activations.is_empty());
    assert!(!fixture.directory.join("api.starts").exists());
    fixture.app.forbid_receipt_writes(false);
    let receipt = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap();
    assert_eq!(finished(&fixture.app, &receipt).await.state, "succeeded");
    wait_started(&fixture.directory, "api").await;
    let retry = fixture.app.submit(request, Actor::desktop()).unwrap();
    assert_eq!(retry.id, receipt.id);
    assert_eq!(fixture.app.snapshot().activations.len(), 1);
    fixture.close().await;
}

#[tokio::test]
async fn uncertain_receipt_confirms_identity_without_dispatching_effects() {
    let fixture = Fixture::new();
    let request = start_request(&fixture.app, command_target("api"));
    fixture.app.fail_receipt_confirmation_after_commit();
    let error = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap_err();
    assert_eq!(error.code, "RECEIPT_DURABILITY_UNCERTAIN");
    assert!(error.message.contains(&request.request_id));
    let original = fixture.app.operation(&request.request_id).unwrap();
    let retry = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap();
    assert_eq!(original.id, retry.id);
    assert_eq!(retry.state, "interrupted");
    assert!(!fixture.directory.join("api.starts").exists());

    let next = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &next).await.state, "succeeded");
    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    let reopened = HandyApplication::open(directory.clone()).unwrap();
    let recovered = reopened.submit(request, Actor::desktop()).unwrap();
    assert_eq!(recovered.id, original.id);
    assert_eq!(recovered.state, "interrupted");
    assert!(!directory.join("api.starts").exists());
    Fixture {
        directory,
        app: reopened,
    }
    .close()
    .await;
}

#[tokio::test]
async fn live_progress_stays_visible_when_receipt_checkpoint_cannot_be_saved() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        let probe = "printf started > checkpoint.starts; while [ ! -f checkpoint.finish ]; do sleep 0.05; done; exit 1";
        #[cfg(windows)]
        let probe = "Set-Content checkpoint.starts started; while (!(Test-Path checkpoint.finish)) { Start-Sleep -Milliseconds 50 }; exit 1";
        command.status_command = Some(probe.into());
    });
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::desktop(),
        )
        .unwrap();
    wait_started(&fixture.directory, "checkpoint").await;
    fixture.app.forbid_receipt_writes(true);
    std::fs::write(fixture.directory.join("checkpoint.finish"), "continue").unwrap();
    let result = finished(&fixture.app, &receipt).await;
    assert_eq!(result.state, "succeeded");
    assert_eq!(result.durable_state.as_deref(), Some("running"));
    assert_eq!(result.durable_result_count, Some(0));
    assert_eq!(
        fixture.app.compact_snapshot().unwrap().operations[0].id,
        receipt.id
    );

    fixture.app.forbid_receipt_writes(false);
    let next = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &next).await.state, "succeeded");
    assert!(fixture
        .app
        .operation(&receipt.id)
        .unwrap()
        .durable_state
        .is_none());
    fixture.close().await;
}

#[tokio::test]
async fn legacy_desktop_release_receipt_is_readable_but_ambiguous_retry_conflicts() {
    let Fixture { directory, app } = Fixture::new();
    let started = app
        .submit(start_request(&app, command_target("api")), Actor::desktop())
        .unwrap();
    finished(&app, &started).await;
    let session = app.changes.session_id.clone();
    let key = Uuid::new_v4().to_string();
    let stopped = app
        .stop_desktop_target(&command_target("api"), &key, &session)
        .unwrap()
        .remove(0);
    finished(&app, &stopped).await;
    let mut journal = legacy_snapshot(&app);
    shutdown_owner(app, &directory).await;
    let legacy = journal["operations"][&key].as_object_mut().unwrap();
    legacy.remove("originalIntent");
    legacy.insert("target".into(), json!(null));
    install_legacy_snapshot(&directory, &journal);
    let app = HandyApplication::open(directory.clone()).unwrap();
    assert_eq!(app.operation(&key).unwrap().id, stopped.id);
    assert_eq!(
        app.stop_desktop_target(&command_target("api"), &key, &session)
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    let explicit = OperationRequest {
        request_id: key,
        expected_session_id: session,
        action: Action::Stop,
        target: None,
        activation_id: stopped.activation_id,
    };
    assert_eq!(
        app.submit(explicit, Actor::desktop()).unwrap_err().code,
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(app.snapshot().operations.len(), 2);
    Fixture { directory, app }.close().await;
}

#[tokio::test]
async fn lab_scope_keeps_same_service_processes_and_claims_independent() {
    let fixture = Fixture::new();
    let lab = "fixture-secondary";
    fixture.app.register_fixture_lab(lab);
    let default_request = start_request(&fixture.app, command_target("db"));
    let first = fixture
        .app
        .submit(default_request.clone(), Actor::desktop())
        .unwrap();
    let other_request = start_request(&fixture.app, command_target("db"));
    let other = fixture
        .app
        .submit_in_lab(other_request, Actor::agent(), lab)
        .unwrap();
    let shared = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::agent(),
        )
        .unwrap();

    let first_result = finished(&fixture.app, &first).await;
    let other_result = finished(&fixture.app, &other).await;
    let shared_result = finished(&fixture.app, &shared).await;
    assert_eq!(
        first_result.results[0].generation_id,
        shared_result.results[0].generation_id
    );
    assert_ne!(
        first_result.results[0].generation_id,
        other_result.results[0].generation_id
    );
    assert_ne!(
        first_result.results[0].instance_id,
        other_result.results[0].instance_id
    );
    assert_eq!(
        fixture
            .app
            .submit_in_lab(default_request, Actor::desktop(), lab)
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(fixture.app.compact_snapshot().unwrap().activations.len(), 2);
    let scoped = fixture.app.compact_snapshot_for_lab(lab).unwrap();
    assert_eq!(scoped.activations.len(), 1);
    assert_eq!(
        scoped.activations[0].instance_ids[0],
        other_result.results[0].instance_id.clone().unwrap()
    );
    assert_eq!(scoped.operations.len(), 1);
    let stop = OperationRequest {
        request_id: Uuid::new_v4().to_string(),
        expected_session_id: fixture.app.changes.session_id.clone(),
        action: Action::Stop,
        target: None,
        activation_id: other.activation_id.clone(),
    };
    assert_eq!(
        fixture
            .app
            .submit_in_lab(
                stop.clone(),
                Actor::agent(),
                crate::instance::DEFAULT_LAB_ID
            )
            .unwrap_err()
            .code,
        "ACTIVATION_NOT_FOUND"
    );
    let released = fixture.app.submit(stop.clone(), Actor::agent()).unwrap();
    assert_eq!(released.lab_id, lab);
    let retry = fixture
        .app
        .submit_in_lab(stop, Actor::agent(), lab)
        .unwrap();
    assert_eq!(retry.id, released.id);
    assert_eq!(
        finished(&fixture.app, &released).await.results[0].outcome,
        "stopped"
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    assert_eq!(
        fixture
            .app
            .runtime
            .entry_instance(&crate::instance::InstanceKey::new(lab, "db"))
            .status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test]
async fn a_stale_activation_cannot_retain_a_replacement_generation() {
    let fixture = Fixture::new();
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        {
            command.command = "if [ -f previous-api.starts ]; then printf started > api.starts; sleep 30; else printf started > previous-api.starts; while [ ! -f api.advance ]; do sleep 0.05; done; fi".into();
        }
        #[cfg(windows)]
        {
            command.command = "if (Test-Path previous-api.starts) { Set-Content api.starts started; Start-Sleep -Seconds 30 } else { Set-Content previous-api.starts started; while (!(Test-Path api.advance)) { Start-Sleep -Milliseconds 50 } }".into();
        }
    });
    let older = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::desktop(),
        )
        .unwrap();
    let older = finished(&fixture.app, &older).await;
    assert_eq!(older.state, "succeeded");
    wait_started(&fixture.directory, "previous-api").await;
    std::fs::write(
        fixture.directory.join("api.advance"),
        "complete old generation",
    )
    .unwrap();
    let deadline = Duration::from_secs(if cfg!(windows) { 30 } else { 10 });
    timeout(deadline, async {
        while fixture.app.runtime.entry("api").status != ProcessStatus::Completed {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first generation did not complete after its exit marker");
    let newer = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    let newer = finished(&fixture.app, &newer).await;
    wait_started(&fixture.directory, "api").await;
    assert_ne!(
        older.results[0].generation_id,
        newer.results[0].generation_id
    );
    let snapshot = fixture.app.compact_snapshot().unwrap();
    let current = |operation: &Operation| {
        snapshot
            .activations
            .iter()
            .find(|activation| Some(&activation.id) == operation.activation_id.as_ref())
            .unwrap()
            .current_instance_ids
            .as_ref()
            .unwrap()
    };
    assert!(current(&older).is_empty());
    assert_eq!(
        current(&newer),
        &[newer.results[0].instance_id.clone().unwrap()]
    );

    let stopped = release(
        &fixture.app,
        newer.activation_id.as_deref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(stopped.results[0].outcome, "stopped");
    let stale = release(
        &fixture.app,
        older.activation_id.as_deref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert_eq!(stale.results[0].outcome, "already_released");
    fixture.close().await;
}

fn definition_apply_request(
    preview: &crate::definitions::DefinitionPreview,
) -> crate::definitions::DefinitionApplyRequest {
    crate::definitions::DefinitionApplyRequest {
        preview_id: preview.preview_id.clone(),
        expected_session_id: preview.validation.session_id.clone(),
        expected_config_revision: preview.validation.config_revision,
        request_id: Uuid::new_v4().to_string(),
    }
}

fn fixture_program(unix: &str, windows: &str) -> crate::definitions::Program {
    let _ = (unix, windows);
    #[cfg(unix)]
    let (executable, args) = ("/bin/sh", vec!["-c".into(), unix.into()]);
    #[cfg(windows)]
    let (executable, args) = (
        "powershell.exe",
        vec!["-NoProfile".into(), "-Command".into(), windows.into()],
    );
    crate::definitions::Program {
        executable: executable.into(),
        args,
    }
}

#[tokio::test]
async fn pending_trust_blocks_status_start_and_cleanup_through_restart() {
    use crate::definitions::{DefinitionChange, DefinitionKind, ProcessExecution};

    let fixture = Fixture::new();
    let preview = fixture
        .app
        .preview_definition(
            DefinitionChange::Service {
                id: None,
                project_id: Some("p".into()),
                name: Some("Agent program".into()),
                cwd: Some(".".into()),
                root_slot: None,
                required_bindings: None,
                execution: Some(ProcessExecution {
                    start: fixture_program(
                        "printf started > typed.starts; sleep 30",
                        "Set-Content typed.starts started; Start-Sleep -Seconds 30",
                    ),
                    status: Some(fixture_program(
                        "printf started > typed-probe.starts; exit 1",
                        "Set-Content typed-probe.starts started; exit 1",
                    )),
                    cleanup: Some(fixture_program(
                        "printf cleaned > typed-cleaned",
                        "Set-Content typed-cleaned cleaned",
                    )),
                }),
            },
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(preview.validation.trust_changes.len(), 1);
    assert!(!preview.validation.trust_changes[0].approved);
    assert!(!fixture.directory.join("typed-probe.starts").exists());
    let request = definition_apply_request(&preview);
    let applied = fixture
        .app
        .apply_definition(request.clone(), Actor::agent())
        .unwrap();
    let id = &applied.targets[0].id;
    fixture.app.reconcile().await;
    assert!(!fixture.directory.join("typed-probe.starts").exists());
    let blocked = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target(id)),
            Actor::agent(),
        )
        .unwrap_err();
    assert_eq!(blocked.code, "EXECUTION_UNAPPROVED");
    let stop = fixture
        .app
        .stop_desktop_target(
            &command_target(id),
            &Uuid::new_v4().to_string(),
            &fixture.app.changes.session_id,
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &stop[0]).await.state, "failed");
    assert!(!fixture.directory.join("typed-cleaned").exists());

    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    let fixture = Fixture {
        app: HandyApplication::open(directory.clone()).unwrap(),
        directory,
    };
    fixture.app.reconcile().await;
    assert!(!fixture.directory.join("typed-probe.starts").exists());
    let replay = fixture
        .app
        .apply_definition(request, Actor::agent())
        .unwrap();
    assert_eq!(replay.config_revision, applied.config_revision);
    assert_eq!(replay.targets, applied.targets);
    let remote = fixture
        .app
        .inspect_definition(DefinitionKind::Service, id)
        .unwrap();
    assert_eq!(remote["approved"], false);
    assert!(!remote.to_string().contains("typed-probe"));
    let before = fixture.app.review_definition_trust(id).unwrap();
    let approved = fixture
        .app
        .approve_definition_trust(id, before.config_revision, before.execution_revision)
        .unwrap();
    assert!(approved.approved);
    assert!(!fixture.directory.join("typed.starts").exists());
    assert!(!fixture.directory.join("typed-probe.starts").exists());

    let launched = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target(id)),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &launched).await.state, "succeeded");
    wait_started(&fixture.directory, "typed").await;
    wait_started(&fixture.directory, "typed-probe").await;
    let stopped = release(
        &fixture.app,
        launched.activation_id.as_deref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert_eq!(stopped.state, "succeeded");
    assert!(fixture.directory.join("typed-cleaned").exists());
    fixture.close().await;
}

#[tokio::test]
async fn definition_apply_reconciles_uncertain_commit_and_preserves_exact_retry_after_later_edit() {
    use crate::definitions::DefinitionChange;

    let fixture = Fixture::new();
    let actor = Actor::agent();
    let first = fixture
        .app
        .preview_definition(
            DefinitionChange::Recipe {
                id: Some("first".into()),
                name: Some("Updated".into()),
                targets: None,
            },
            actor.clone(),
        )
        .unwrap();
    let competing = fixture
        .app
        .preview_definition(
            DefinitionChange::Recipe {
                id: Some("first".into()),
                name: Some("Competing".into()),
                targets: None,
            },
            actor.clone(),
        )
        .unwrap();
    let key = definition_apply_request(&first);
    let blocked_stage = fixture.directory.join("config.v2.stage.tmp");
    std::fs::create_dir(&blocked_stage).unwrap();
    let before_replace = fixture
        .app
        .apply_definition(key.clone(), actor.clone())
        .unwrap_err();
    assert_eq!(before_replace.code, "CONFIG_WRITE_FAILED");
    assert_eq!(fixture.app.snapshot().config.groups["first"].name, "first");
    std::fs::remove_dir(&blocked_stage).unwrap();

    fixture.app.fail_definition_directory_sync(true);
    let uncertain = fixture
        .app
        .apply_definition(key.clone(), actor.clone())
        .unwrap_err();
    assert_eq!(uncertain.code, "CONFIG_DURABILITY_UNCERTAIN");
    assert!(uncertain.message.contains(&key.request_id));
    assert_eq!(fixture.app.snapshot().config.groups["first"].name, "first");
    assert_eq!(
        fixture
            .app
            .apply_definition(definition_apply_request(&competing), actor.clone())
            .unwrap_err()
            .code,
        "CONFIG_DURABILITY_UNCERTAIN"
    );
    fixture.app.fail_definition_directory_sync(false);
    let resolved = fixture
        .app
        .apply_definition(key.clone(), Actor::agent())
        .unwrap();
    assert_eq!(
        fixture.app.snapshot().config.groups["first"].name,
        "Updated"
    );
    assert_eq!(
        fixture
            .app
            .apply_definition(definition_apply_request(&competing), actor.clone())
            .unwrap_err()
            .code,
        "CONFIG_CONFLICT"
    );

    let later = fixture
        .app
        .preview_definition(
            DefinitionChange::Recipe {
                id: Some("first".into()),
                name: Some("Later".into()),
                targets: None,
            },
            actor.clone(),
        )
        .unwrap();
    fixture
        .app
        .apply_definition(definition_apply_request(&later), actor.clone())
        .unwrap();
    let Fixture { directory, app } = fixture;
    shutdown_owner(app, &directory).await;
    let app = HandyApplication::open(directory.clone()).unwrap();
    let retry = app.apply_definition(key, Actor::agent()).unwrap();
    assert_eq!(retry.config_revision, resolved.config_revision);
    assert_eq!(app.snapshot().config.groups["first"].name, "Later");
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn definition_edit_protects_indirect_active_recipe_membership_but_permits_a_new_name() {
    use crate::definitions::DefinitionChange;

    let fixture = Fixture::new();
    fixture
        .app
        .save_group(
            Group {
                id: "parent".into(),
                name: "Parent".into(),
                targets: vec![group_target("first")],
            },
            fixture.app.snapshot().config_revision,
        )
        .unwrap();
    let started = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("parent")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &started).await.state, "succeeded");

    let actor = Actor::agent();
    let membership = fixture
        .app
        .preview_definition(
            DefinitionChange::Recipe {
                id: Some("first".into()),
                name: None,
                targets: Some(vec![command_target("api")]),
            },
            actor.clone(),
        )
        .unwrap();
    assert_eq!(membership.validation.affected_active_instances.len(), 2);
    assert_eq!(
        fixture
            .app
            .apply_definition(definition_apply_request(&membership), actor.clone())
            .unwrap_err()
            .code,
        "SERVICE_IN_USE"
    );
    let display = fixture
        .app
        .preview_definition(
            DefinitionChange::Recipe {
                id: Some("first".into()),
                name: Some("Renamed".into()),
                targets: None,
            },
            actor.clone(),
        )
        .unwrap();
    assert!(display.validation.affected_active_instances.is_empty());
    fixture
        .app
        .apply_definition(definition_apply_request(&display), actor)
        .unwrap();
    assert_eq!(
        fixture.app.snapshot().config.groups["first"].name,
        "Renamed"
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn definition_apply_rechecks_a_working_directory_symlink_after_preview() {
    use crate::definitions::DefinitionChange;
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let root = fixture.directory.join("workspace");
    let inside = root.join("inside");
    let outside = fixture.directory.join("outside");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let moved = root.join("selected");
    symlink(&inside, &moved).unwrap();
    let snapshot = fixture.app.snapshot();
    let mut project = snapshot.config.projects["p"].clone();
    project.base_dir = root.to_string_lossy().into_owned();
    fixture
        .app
        .save_project(
            project,
            snapshot.config.commands.into_values().collect(),
            snapshot.config_revision,
        )
        .unwrap();

    let preview = fixture
        .app
        .preview_definition(
            DefinitionChange::Service {
                id: Some("api".into()),
                project_id: None,
                name: None,
                cwd: Some("selected".into()),
                root_slot: None,
                required_bindings: None,
                execution: None,
            },
            Actor::agent(),
        )
        .unwrap();
    std::fs::remove_file(&moved).unwrap();
    symlink(outside, &moved).unwrap();
    let error = fixture
        .app
        .apply_definition(definition_apply_request(&preview), Actor::agent())
        .unwrap_err();
    assert_eq!(error.code, "VALIDATION_ERROR");
    assert!(error.message.contains("outside its approved root"));
    assert_eq!(fixture.app.snapshot().config.commands["api"].cwd, ".");
    fixture.close().await;
}

fn apply_readiness_policy(
    fixture: &Fixture,
    service_id: &str,
    policy: crate::dependency_graph::ReadinessPolicy,
) {
    let (_, config_revision) = fixture.app.readiness_settings(service_id).unwrap();
    let preview = fixture
        .app
        .preview_readiness_settings(service_id, policy, config_revision)
        .unwrap();
    fixture
        .app
        .apply_definition(
            crate::definitions::DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.validation.session_id,
                expected_config_revision: config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap();
}

#[tokio::test]
async fn graph_dry_run_and_launch_share_dependencies_with_reverse_release() {
    use crate::dependency_graph::{DependencyCondition, DependencyEdge, ReadinessPolicy};

    let fixture = Fixture::new();
    apply_readiness_policy(
        &fixture,
        "api",
        ReadinessPolicy {
            dependencies: vec![DependencyEdge {
                service_id: "db".into(),
                condition: DependencyCondition::Started,
            }],
            ..ReadinessPolicy::default()
        },
    );
    let target = command_target("api");
    let preview = fixture
        .app
        .preview_launch_plan(&target, crate::instance::DEFAULT_LAB_ID)
        .unwrap();
    assert_eq!(preview.start_order, ["db", "api"]);
    assert_eq!(preview.release_order, ["api", "db"]);
    assert!(fixture.app.snapshot().operations.is_empty());
    assert!(fixture.app.snapshot().activations.is_empty());

    let requests = [Actor::desktop(), Actor::agent()].map(|actor| {
        fixture
            .app
            .submit(start_request(&fixture.app, target.clone()), actor)
            .unwrap()
    });
    let first = finished(&fixture.app, &requests[0]).await;
    let second = finished(&fixture.app, &requests[1]).await;
    assert_eq!(first.state, "succeeded");
    assert_eq!(second.state, "succeeded");
    assert_eq!(first.results[0].command_id, "db");
    assert_eq!(
        first.results[0].generation_id,
        second.results[0].generation_id
    );

    for (operation, expected) in [(first, "retained"), (second, "stopped")] {
        let release = fixture
            .app
            .submit(
                OperationRequest {
                    request_id: Uuid::new_v4().to_string(),
                    expected_session_id: fixture.app.changes.session_id.clone(),
                    action: Action::Stop,
                    target: None,
                    activation_id: operation.activation_id,
                },
                Actor::desktop(),
            )
            .unwrap();
        let released = finished(&fixture.app, &release).await;
        assert_eq!(released.state, "succeeded");
        assert_eq!(released.results[0].command_id, "api");
        assert_eq!(released.results[1].command_id, "db");
        assert!(released
            .results
            .iter()
            .all(|result| result.outcome == expected));
    }
    let fresh = fixture
        .app
        .submit(start_request(&fixture.app, target), Actor::desktop())
        .unwrap();
    assert_eq!(finished(&fixture.app, &fresh).await.state, "succeeded");
    assert!(fixture.app.runtime.entry("api").managed);
    assert!(fixture.app.runtime.entry("db").managed);
    assert!(fixture.app.shutdown().await);
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[tokio::test]
async fn readiness_timeout_blocks_only_its_descendants_and_keeps_acquisitions() {
    use crate::dependency_graph::{
        DependencyCondition, DependencyEdge, ReadinessPolicy, ReadinessProbe, ReadinessTiming,
    };
    use crate::readiness_scheduler::NodePhase;

    let fixture = Fixture::new();
    edit_command(&fixture, "db", |command| {
        command.status_command = Some("exit 1".into());
    });
    apply_readiness_policy(
        &fixture,
        "db",
        ReadinessPolicy {
            probe: Some(ReadinessProbe::Command),
            timing: ReadinessTiming {
                deadline_ms: 150,
                attempt_ms: 50,
                interval_ms: 20,
            },
            ..ReadinessPolicy::default()
        },
    );
    apply_readiness_policy(
        &fixture,
        "api",
        ReadinessPolicy {
            dependencies: vec![DependencyEdge {
                service_id: "db".into(),
                condition: DependencyCondition::Ready,
            }],
            ..ReadinessPolicy::default()
        },
    );
    let snapshot = fixture.app.snapshot();
    fixture
        .app
        .save_group(
            Group {
                id: "all".into(),
                name: "all".into(),
                targets: vec![command_target("api"), command_target("worker")],
            },
            snapshot.config_revision,
        )
        .unwrap();
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("all")),
            Actor::desktop(),
        )
        .unwrap();
    let final_operation = finished(&fixture.app, &receipt).await;
    assert_eq!(final_operation.state, "partial");
    let phases: BTreeMap<_, _> = final_operation
        .readiness
        .iter()
        .map(|result| (result.service_id.as_str(), result.phase))
        .collect();
    assert_eq!(phases["db"], NodePhase::Failed);
    assert_eq!(phases["api"], NodePhase::Blocked);
    assert_eq!(phases["worker"], NodePhase::Started);
    assert_eq!(fixture.app.runtime.entry("db").health, "unhealthy");
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    let mut acquired = activation_services(&fixture.app, &final_operation);
    acquired.sort();
    assert_eq!(acquired, ["db", "worker"]);
    fixture.close().await;
}

#[tokio::test]
async fn a_shared_generation_remains_monitored_until_its_final_release() {
    use crate::dependency_graph::{ReadinessPolicy, ReadinessProbe, ReadinessTiming};

    let fixture = Fixture::new();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let accepts = tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });
    apply_readiness_policy(
        &fixture,
        "worker",
        ReadinessPolicy {
            probe: Some(ReadinessProbe::Tcp {
                host: address.ip(),
                port: address.port(),
            }),
            timing: ReadinessTiming {
                deadline_ms: 10_000,
                attempt_ms: 500,
                interval_ms: 50,
            },
            ..ReadinessPolicy::default()
        },
    );
    let [first, second] = [Actor::desktop(), Actor::agent()].map(|actor| {
        fixture
            .app
            .submit(start_request(&fixture.app, command_target("worker")), actor)
            .unwrap()
    });
    let first = finished(&fixture.app, &first).await;
    let second = finished(&fixture.app, &second).await;
    assert_eq!(first.state, "succeeded");
    assert_eq!(second.state, "succeeded");
    assert_eq!(
        first.results[0].generation_id,
        second.results[0].generation_id
    );
    assert_eq!(fixture.app.runtime.entry("worker").health, "healthy");

    let released = release(
        &fixture.app,
        first.activation_id.as_deref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert_eq!(released.results[0].outcome, "retained");
    assert_eq!(
        fixture.app.runtime.entry("worker").status,
        ProcessStatus::Running
    );

    accepts.abort();
    let _ = accepts.await;
    timeout(Duration::from_secs(15), async {
        loop {
            if fixture.app.runtime.entry("worker").health == "unhealthy" {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the retained generation was not monitored");

    let released = release(
        &fixture.app,
        second.activation_id.as_deref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(released.results[0].outcome, "stopped");
    assert_eq!(fixture.app.runtime.entry("worker").health, "unknown");
    fixture.close().await;
}

#[tokio::test]
async fn completed_one_shot_generation_is_shared_until_final_release() {
    let fixture = Fixture::new();
    edit_command(&fixture, "db", |command| {
        #[cfg(unix)]
        {
            command.command = "printf 'job\\n' >> db.starts; exit 0".into();
        }
        #[cfg(windows)]
        {
            command.command = "Add-Content -LiteralPath db.starts -Value job; exit 0".into();
        }
    });
    apply_readiness_policy(
        &fixture,
        "db",
        crate::dependency_graph::ReadinessPolicy {
            one_shot: true,
            ..Default::default()
        },
    );
    let mut acquisitions = Vec::new();
    for actor in [Actor::desktop(), Actor::agent()] {
        let receipt = fixture
            .app
            .submit(start_request(&fixture.app, command_target("db")), actor)
            .unwrap();
        let receipt = finished(&fixture.app, &receipt).await;
        assert_eq!(receipt.state, "succeeded");
        assert_eq!(
            receipt.readiness[0].phase,
            crate::readiness_scheduler::NodePhase::Completed
        );
        acquisitions.push(receipt);
    }
    assert_eq!(
        acquisitions[0].results[0].generation_id,
        acquisitions[1].results[0].generation_id
    );
    let launches = std::fs::read_to_string(fixture.directory.join("db.starts")).unwrap();
    assert_eq!(launches.lines().collect::<Vec<_>>(), ["job"]);

    for (receipt, expected) in acquisitions.iter().zip(["retained", "stopped"]) {
        let outcome = release(
            &fixture.app,
            receipt.activation_id.as_deref().unwrap(),
            Actor::desktop(),
        )
        .await;
        assert_eq!(outcome.results[0].outcome, expected);
    }
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn non_default_lab_switch_keeps_its_neighbor_and_metadata_restore_reselects_next_launch() {
    use crate::application::{
        ContainerBinding, ContainerConnectivity, LabRestoreApply, LabRestoreRequest,
    };
    use crate::application::{ContainerDataSettings, ContainerSettings, ContainerSettingsRequest};
    use crate::definitions::DefinitionApplyRequest;
    use crate::dependency_graph::{DependencyCondition, DependencyEdge, ReadinessPolicy};
    use crate::execution_bindings::docker_network::PeerSetting;
    use crate::execution_bindings::image_catalog_app::{
        ImageArtifactRef, ImageCandidateRecord, ImageCatalogScope, ImageEvidence,
        ImagePreviewRequest, ImageSwitchRequest,
    };
    use crate::instance::InstanceKey;
    use crate::lab_isolation::lab_records::LabCreateRequest;
    use crate::lab_isolation::lab_snapshots::VersionReference;
    use crate::local_service_inputs::{LocalConfigFile, LocalSecretBinding, LocalServiceInputs};

    const OLD: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const NEW: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    fn image(id: &str) -> ImageArtifactRef {
        ImageArtifactRef::Local {
            image_id: id.into(),
            platform: "linux/amd64".into(),
            exact_build: None,
        }
    }

    let fixture = Fixture::new();
    let app = &fixture.app;
    let fake_config = fixture.directory.join("fake-docker-config");
    std::fs::create_dir(&fake_config).unwrap();
    std::fs::write(fake_config.join("mode"), "mixed_lab").unwrap();
    let fake_docker = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/execution_bindings/docker_lifecycle_fixture.py");
    let compose_preview = app
        .preview_binding_change(
            crate::bindings::BindingChangeRequest {
                id: Some("compose-fixture".into()),
                name: "Compose fixture".into(),
                slot: "p".into(),
                root: fixture.directory.clone(),
                git: fake_docker.clone(),
                expected_head: None,
                environment: Vec::new(),
                service_id: None,
                recipe_id: None,
            },
            app.snapshot().config_revision,
        )
        .unwrap();
    app.apply_definition(definition_apply_request(&compose_preview), Actor::desktop())
        .unwrap();
    std::fs::write(
        fixture.directory.join("compose.json"),
        serde_json::to_vec(&json!({
            "services": {
                "api": {"image": OLD},
                "db": {"image": OLD},
                "neighbor": {"image": NEW, "network_mode": "none"}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let candidate = ImageCandidateRecord {
        candidate_id: "new-api".into(),
        source_id: "fixtures".into(),
        pull_request: Some(17),
        commit: None,
        tag: None,
        recorded_at: 1,
        evidence: ImageEvidence::InspectedLocalImage,
        artifact: Some(image(NEW)),
    };
    let wrong_platform = ImageCandidateRecord {
        candidate_id: "arm-api".into(),
        artifact: Some(ImageArtifactRef::Local {
            image_id: NEW.into(),
            platform: "linux/arm64".into(),
            exact_build: None,
        }),
        ..candidate.clone()
    };
    let session = app.changes.session_id.clone();
    let create = || {
        app.create_lab(LabCreateRequest {
            name: "Mixed use".into(),
            expected_session_id: session.clone(),
            request_id: Uuid::new_v4().to_string(),
        })
        .unwrap()
    };
    let lab = create();
    let neighbor_lab = create();
    for service in ["db", "api"] {
        app.save_container_binding(
            service,
            Some(ContainerBinding {
                compose: Some(crate::application::ComposeSourceBinding {
                    worktree_binding_id: "compose-fixture".into(),
                    compose_path: PathBuf::from("compose.json"),
                    service_id: service.into(),
                }),
                docker_executable: fake_docker.clone(),
                docker_config: fake_config.clone(),
                docker_context: "fixture".into(),
                artifact: image(OLD),
                candidates: if service == "api" {
                    vec![candidate.clone(), wrong_platform.clone()]
                } else {
                    Vec::new()
                },
                connectivity: Some(ContainerConnectivity {
                    lab_id: lab.lab_id.clone(),
                    alias: service.into(),
                    peers: if service == "api" {
                        vec![PeerSetting {
                            variable: "DB_HOST".into(),
                            alias: "db".into(),
                        }]
                    } else {
                        Vec::new()
                    },
                }),
                list_local_images: false,
            }),
            app.snapshot().config_revision,
        )
        .await
        .unwrap();
    }
    apply_readiness_policy(
        &fixture,
        "api",
        ReadinessPolicy {
            dependencies: vec![DependencyEdge {
                service_id: "db".into(),
                condition: DependencyCondition::Started,
            }],
            ..ReadinessPolicy::default()
        },
    );
    let config = fixture.directory.join("approved-api.txt");
    std::fs::write(&config, "approved fixture").unwrap();
    // macOS temporary paths can pass through /var, a symlink to /private/var.
    let config = config.canonicalize().unwrap();
    let configure = |lab_id: &str, service_id: &str, settings, candidate: Option<&str>| {
        ContainerSettingsRequest {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
            expected_config_revision: app.snapshot().config_revision,
            settings,
            approved_candidate_id: candidate.map(str::to_owned),
            approve_restore: false,
        }
    };
    let apply = |preview: crate::application::ContainerSettingsPreview| {
        app.apply_definition(
            DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.session_id,
                expected_config_revision: preview.config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap()
    };
    let api_settings = ContainerSettings {
        inputs: LocalServiceInputs {
            files: vec![LocalConfigFile {
                source: config.clone(),
                target: "/app/settings.txt".into(),
            }],
            ..LocalServiceInputs::default()
        },
        ..ContainerSettings::default()
    };
    for (id, settings) in [
        ("api", api_settings.clone()),
        (
            "db",
            ContainerSettings {
                data: Some(ContainerDataSettings {
                    target: "/data".into(),
                    format: "fixture-v1".into(),
                    fresh: false,
                    volume_id: None,
                }),
                ..ContainerSettings::default()
            },
        ),
    ] {
        let preview = app
            .preview_container_settings(configure(&lab.lab_id, id, Some(settings), None))
            .await
            .unwrap();
        apply(preview);
    }
    let missing_secret = ContainerSettings {
        inputs: LocalServiceInputs {
            secrets: vec![LocalSecretBinding {
                name: "FIXTURE_PASSWORD".into(),
                reference: format!("HANDY_MISSING_FIXTURE_{}", Uuid::new_v4().simple()),
                target: Some("/app/fixture-secret".into()),
                allow_environment: false,
            }],
            ..LocalServiceInputs::default()
        },
        ..ContainerSettings::default()
    };
    let preview = app
        .preview_container_settings(configure(
            &neighbor_lab.lab_id,
            "api",
            Some(missing_secret),
            None,
        ))
        .await
        .unwrap();
    apply(preview);
    let failed = app
        .submit_in_lab(
            start_request(app, command_target("api")),
            Actor::desktop(),
            &neighbor_lab.lab_id,
        )
        .unwrap();
    let failed = finished(app, &failed).await;
    assert_ne!(failed.state, "succeeded");
    assert!(
        !app.runtime
            .entry_instance(&InstanceKey::new(&neighbor_lab.lab_id, "api"))
            .managed
    );
    let preview = app
        .preview_container_settings(configure(&neighbor_lab.lab_id, "api", None, None))
        .await
        .unwrap();
    apply(preview);
    let baseline = app.desktop_container_binding("api").unwrap().0;
    let first = app
        .submit_in_lab(
            start_request(app, group_target("first")),
            Actor::desktop(),
            &lab.lab_id,
        )
        .unwrap();
    let first_receipt = finished(app, &first).await;
    assert_eq!(
        first_receipt.state, "succeeded",
        "{:?}",
        first_receipt.results
    );
    let second = app
        .submit_in_lab(
            start_request(app, group_target("first")),
            Actor::desktop(),
            &neighbor_lab.lab_id,
        )
        .unwrap();
    assert_eq!(finished(app, &second).await.state, "succeeded");
    let key = InstanceKey::new(&lab.lab_id, "api");
    let db = InstanceKey::new(&lab.lab_id, "db");
    let neighbor = InstanceKey::new(&neighbor_lab.lab_id, "api");
    let observed = |key: &InstanceKey| {
        let entry = app.runtime.entry_instance(key);
        let container = entry.container.unwrap();
        (
            entry.generation_id.unwrap(),
            container.runtime_id.unwrap(),
            container.image_id,
        )
    };
    let original_api = observed(&key);
    let original_db = observed(&db);
    let summary = serde_json::to_value(app.inspect_lab_resources(&lab.lab_id).unwrap()).unwrap();
    assert_eq!(
        summary["resources"]["images"],
        json!({
            "configuredServiceCount": 2, "managedKnownCount": 2, "runningKnownCount": 2,
            "managedUnknownCount": 0, "distinctManagedImageCount": 1
        })
    );
    let docker_container = |id: &str| {
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fake_config.join("state")).unwrap()).unwrap();
        state[id].clone()
    };
    let db_volume = docker_container(&original_db.1)["Mounts"][0]["Name"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(docker_container(&original_api.1)["Mounts"][0]["RW"], false);
    assert_eq!(
        docker_container(&original_api.1)["Mounts"][0]["Destination"],
        "/app/settings.txt"
    );
    let volumes = fake_config.join("volume-state");
    let mut volume_state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&volumes).unwrap()).unwrap();
    volume_state[&db_volume]["FixtureMarker"] = "preserved marker".into();
    std::fs::write(&volumes, serde_json::to_vec(&volume_state).unwrap()).unwrap();
    let compose_manifest = app.lab_resource_manifest(&lab.lab_id).unwrap();
    assert!(compose_manifest.resources.values().any(|resource| {
        matches!(&resource.state, crate::lab_isolation::lab_resources::ResourceState::Owned { identity }
            if identity.backend_id == original_db.1
                && identity.docker.as_ref().and_then(|docker| docker.compose_service.as_deref()) == Some("db"))
    }));

    let compose_project = |lab_id: &str, runtime_id: &str| {
        use crate::lab_isolation::lab_resources::ResourceState;
        app.lab_resource_manifest(lab_id)
            .unwrap()
            .resources
            .into_values()
            .find_map(|resource| match resource.state {
                ResourceState::Owned { identity } if identity.backend_id == runtime_id => {
                    identity.docker.and_then(|docker| {
                        (docker.compose_service.as_deref() == Some("api"))
                            .then_some(docker.compose_project)
                            .flatten()
                    })
                }
                _ => None,
            })
            .expect("the selected service has a verified Compose project")
    };
    let attachment = |id: &str, alias: &str| {
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fake_config.join("state")).unwrap()).unwrap();
        state[id]["NetworkSettings"]["Networks"]
            .as_object()
            .unwrap()
            .values()
            .find(|endpoint| {
                endpoint["Aliases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value.as_str() == Some(alias))
            })
            .and_then(|endpoint| endpoint["NetworkID"].as_str())
            .map(str::to_owned)
    };
    let original_neighbor = observed(&neighbor);
    let network = attachment(&original_api.1, "api").expect("API attaches to the lab bridge");
    assert_eq!(
        attachment(&original_db.1, "db").as_deref(),
        Some(network.as_str())
    );
    assert_eq!(attachment(&original_neighbor.1, "api"), None);
    assert!(
        app.container_connectivity(&lab.lab_id, "api")
            .unwrap()
            .attached
    );
    let original_project = compose_project(&lab.lab_id, &original_api.1);
    assert_ne!(
        original_project,
        compose_project(&neighbor_lab.lab_id, &original_neighbor.1)
    );
    let saved = app.snapshot_lab(&lab.lab_id).unwrap();
    let scope = ImageCatalogScope {
        lab_id: lab.lab_id.clone(),
        service_id: "api".into(),
    };
    let pick = || ImagePreviewRequest {
        scope: scope.clone(),
        candidate_id: Some("new-api".into()),
        restore: false,
        pull_requested: false,
        expected_session_id: session.clone(),
    };

    let shared = app
        .submit_in_lab(
            start_request(app, command_target("api")),
            Actor::agent(),
            &lab.lab_id,
        )
        .unwrap();
    assert_eq!(finished(app, &shared).await.state, "succeeded");
    let blocked = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap_err();
    assert_eq!(blocked.code, "INSTANCE_SHARED");
    assert_eq!(
        release(
            app,
            shared.activation_id.as_deref().unwrap(),
            Actor::agent()
        )
        .await
        .state,
        "succeeded"
    );
    assert_eq!(observed(&key), original_api);
    let incompatible = app
        .preview_image_switch(
            ImagePreviewRequest {
                candidate_id: Some("arm-api".into()),
                ..pick()
            },
            Actor::desktop(),
        )
        .await
        .unwrap_err();
    assert_eq!(incompatible.code, "COMPOSE_PLATFORM_CONFLICT");
    assert_eq!(observed(&key), original_api);
    let unapproved = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap_err();
    assert_eq!(unapproved.code, "LOCAL_INPUT_APPROVAL_REQUIRED");
    let approval = app
        .preview_container_settings(configure(
            &lab.lab_id,
            "api",
            Some(api_settings),
            Some("new-api"),
        ))
        .await
        .unwrap();
    assert!(!approval.restart_required);
    apply(approval);

    std::fs::write(&config, "changed fixture").unwrap();
    let changed = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap_err();
    assert_eq!(changed.code, "LOCAL_INPUT_CHANGED");
    assert_eq!(observed(&key), original_api);
    std::fs::write(&config, "approved fixture").unwrap();

    // A failed background read invalidates the cache, not the exact held claim.
    app.runtime.fixture_pause_container_observation(&db, true);
    assert!(!app.runtime.entry_instance(&db).container.unwrap().verified);
    let summary = serde_json::to_value(app.inspect_lab_resources(&lab.lab_id).unwrap()).unwrap();
    assert_eq!(summary["resources"]["images"]["managedKnownCount"], 1);
    assert_eq!(summary["resources"]["images"]["runningKnownCount"], 1);
    assert_eq!(summary["resources"]["images"]["managedUnknownCount"], 1);
    let preview = app.preview_image_switch(pick(), Actor::desktop()).await;
    app.runtime.fixture_pause_container_observation(&db, false);
    let preview = preview.expect("the exact known database attachment can be freshly verified");

    // The final selected image can expose mount requirements only at apply
    // (for example, when an explicitly approved pull installs its metadata).
    let declared_volume = fake_config.join("unapproved-image-volume");
    std::fs::write(&declared_volume, NEW).unwrap();
    let denied = app
        .admit_image_operation(
            ImageSwitchRequest {
                preview_id: preview.preview_id,
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
            false,
        )
        .unwrap();
    let denied = finished(app, &denied).await;
    let still_running = app.runtime.entry_instance(&key);
    assert_eq!(
        still_running.generation_id.as_deref(),
        Some(original_api.0.as_str()),
        "unapproved candidate mounts must fail before stopping the prior generation"
    );
    assert_eq!(still_running.status, ProcessStatus::Running);
    assert_eq!(observed(&key), original_api);
    assert_eq!(observed(&db), original_db);
    assert_eq!(denied.state, "failed");
    assert_eq!(denied.error.unwrap().code, "IMAGE_MOUNTS_UNAPPROVED");
    std::fs::remove_file(declared_volume).unwrap();

    let preview = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap();
    let switched = app
        .admit_image_operation(
            ImageSwitchRequest {
                preview_id: preview.preview_id,
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
            false,
        )
        .unwrap();
    assert_eq!(finished(app, &switched).await.state, "succeeded");
    let replacement = observed(&key);
    assert_ne!(replacement.0, original_api.0);
    assert_eq!(replacement.2, NEW);
    assert_eq!(
        attachment(&replacement.1, "api").as_deref(),
        Some(network.as_str())
    );
    assert_eq!(app.desktop_container_binding("api").unwrap().0, baseline);
    assert_eq!(
        compose_project(&lab.lab_id, &replacement.1),
        original_project
    );
    let redundant = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap_err();
    assert_eq!(redundant.code, "IMAGE_ALREADY_SELECTED");
    assert_eq!(observed(&key), replacement);
    let switched_snapshot = app.snapshot_lab(&lab.lab_id).unwrap();
    assert!(
        matches!(&switched_snapshot.services["api"].desired, VersionReference::LocalImage { image_id, .. } if image_id == NEW)
    );
    assert_eq!(observed(&db), original_db);
    assert_eq!(observed(&neighbor), original_neighbor);

    let previous = app
        .preview_image_switch(
            ImagePreviewRequest {
                candidate_id: None,
                restore: true,
                ..pick()
            },
            Actor::desktop(),
        )
        .await
        .unwrap();
    let restored = app
        .admit_image_operation(
            ImageSwitchRequest {
                preview_id: previous.preview_id,
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
            true,
        )
        .unwrap();
    assert_eq!(finished(app, &restored).await.state, "succeeded");
    let restored_api = observed(&key);
    assert_eq!(restored_api.2, OLD);
    assert_eq!(
        attachment(&restored_api.1, "api").as_deref(),
        Some(network.as_str())
    );
    assert_eq!(app.desktop_container_binding("api").unwrap().0, baseline);
    assert_eq!(
        compose_project(&lab.lab_id, &restored_api.1),
        original_project
    );
    assert_eq!(observed(&db), original_db);

    let preview = app
        .preview_image_switch(pick(), Actor::desktop())
        .await
        .unwrap();
    let switched = app
        .admit_image_operation(
            ImageSwitchRequest {
                preview_id: preview.preview_id,
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
            false,
        )
        .unwrap();
    assert_eq!(finished(app, &switched).await.state, "succeeded");
    let replacement = observed(&key);
    let review = app
        .preview_lab_restore(LabRestoreRequest {
            lab_id: lab.lab_id.clone(),
            expected_session_id: session.clone(),
            snapshot: saved,
            selected_service_ids: ["api".into()].into_iter().collect(),
        })
        .await
        .unwrap();
    assert!(review.blockers.is_empty());
    app.apply_lab_restore(LabRestoreApply {
        lab_id: lab.lab_id.clone(),
        expected_session_id: session,
        preview_id: review.preview_id,
    })
    .await
    .unwrap();
    assert_eq!(observed(&key), replacement);
    assert_eq!(observed(&db), original_db);
    assert_eq!(observed(&neighbor), original_neighbor);
    let restored_snapshot = app.snapshot_lab(&lab.lab_id).unwrap();
    assert!(
        matches!(&restored_snapshot.services["api"].desired, VersionReference::LocalImage { image_id, .. } if image_id == OLD)
    );
    assert!(
        matches!(&restored_snapshot.services["api"].observed, Some(VersionReference::LocalImage { image_id, .. }) if image_id == NEW)
    );

    let temporary_share = app
        .submit_in_lab(
            start_request(app, command_target("api")),
            Actor::agent(),
            &lab.lab_id,
        )
        .unwrap();
    assert_eq!(finished(app, &temporary_share).await.state, "succeeded");
    assert_eq!(observed(&key), replacement);
    assert_eq!(
        release(
            app,
            temporary_share.activation_id.as_deref().unwrap(),
            Actor::agent()
        )
        .await
        .state,
        "succeeded"
    );
    assert_eq!(
        release(
            app,
            first.activation_id.as_deref().unwrap(),
            Actor::desktop()
        )
        .await
        .state,
        "succeeded"
    );
    let declared_volume = fake_config.join("unapproved-image-volume");
    std::fs::write(&declared_volume, OLD).unwrap();
    let blocked_start = app
        .submit_in_lab(
            start_request(app, group_target("first")),
            Actor::desktop(),
            &lab.lab_id,
        )
        .unwrap();
    let blocked_start = finished(app, &blocked_start).await;
    assert!(blocked_start.results.iter().any(|result| {
        result.command_id == "db" && result.message.as_deref() == Some("IMAGE_MOUNTS_UNAPPROVED")
    }));
    assert!(!app.runtime.entry_instance(&db).managed);
    assert!(!app.runtime.entry_instance(&key).managed);
    std::fs::remove_file(declared_volume).unwrap();

    let relaunched = app
        .submit_in_lab(
            start_request(app, group_target("first")),
            Actor::desktop(),
            &lab.lab_id,
        )
        .unwrap();
    assert_eq!(finished(app, &relaunched).await.state, "succeeded");
    assert_eq!(observed(&key).2, OLD);
    assert_eq!(observed(&neighbor), original_neighbor);
    let new_db = observed(&db);
    assert_ne!(new_db.1, original_db.1);
    assert_eq!(docker_container(&new_db.1)["Mounts"][0]["Name"], db_volume);
    let volume_state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(volumes).unwrap()).unwrap();
    assert_eq!(
        volume_state[&db_volume]["FixtureMarker"],
        "preserved marker"
    );
    fixture.close().await;
}

#[tokio::test]
async fn failed_shutdown_cleanup_preserves_transitive_prerequisites_and_resumes_monitoring() {
    use crate::dependency_graph::{
        DependencyCondition, DependencyEdge, ReadinessPolicy, ReadinessProbe, ReadinessTiming,
    };

    let fixture = Fixture::new();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let accepts = tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });
    edit_command(&fixture, "worker", |command| {
        command.status_command = Some("exit 0".into());
    });
    apply_readiness_policy(
        &fixture,
        "db",
        ReadinessPolicy {
            probe: Some(ReadinessProbe::Tcp {
                host: address.ip(),
                port: address.port(),
            }),
            timing: ReadinessTiming {
                deadline_ms: 15_000,
                attempt_ms: 500,
                interval_ms: 50,
            },
            ..ReadinessPolicy::default()
        },
    );
    apply_readiness_policy(
        &fixture,
        "worker",
        ReadinessPolicy {
            dependencies: vec![DependencyEdge {
                service_id: "db".into(),
                condition: DependencyCondition::Ready,
            }],
            ..ReadinessPolicy::default()
        },
    );
    edit_command(&fixture, "api", |command| {
        #[cfg(unix)]
        {
            command.stop_command = Some("test -f allow-shutdown".into());
        }
        #[cfg(windows)]
        {
            command.stop_command =
                Some("if (Test-Path -LiteralPath 'allow-shutdown') { exit 0 }; exit 1".into());
        }
    });
    apply_readiness_policy(
        &fixture,
        "api",
        ReadinessPolicy {
            dependencies: vec![DependencyEdge {
                service_id: "worker".into(),
                condition: DependencyCondition::Started,
            }],
            ..ReadinessPolicy::default()
        },
    );
    let operation = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &operation).await.state, "succeeded");
    assert!(!fixture.app.runtime.entry("worker").managed);
    assert_eq!(fixture.app.runtime.entry("db").health, "healthy");
    assert!(!fixture.app.shutdown().await);
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    assert!(fixture.app.runtime.entry("api").cleanup_pending);
    accepts.abort();
    let _ = accepts.await;
    timeout(Duration::from_secs(15), async {
        loop {
            if fixture.app.runtime.entry("db").health == "unhealthy" {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the retained prerequisite should resume monitoring after a failed quit");
    std::fs::write(fixture.directory.join("allow-shutdown"), "").unwrap();
    assert!(fixture.app.shutdown().await);
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}
