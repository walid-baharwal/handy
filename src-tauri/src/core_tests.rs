//! End-to-end phase-one tests: the same application object backs desktop calls and a real MCP socket.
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
use tokio::time::{sleep, timeout, Duration, Instant};
use uuid::Uuid;

struct Fixture {
    directory: PathBuf,
    app: Arc<HandyApplication>,
}

impl Fixture {
    fn new() -> Self {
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

    async fn close(self) {
        self.app.shutdown().await;
        std::fs::remove_dir_all(self.directory).unwrap();
    }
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
    timeout(Duration::from_secs(15), async {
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
    timeout(Duration::from_secs(10), async {
        loop {
            if std::fs::read_to_string(directory.join(format!("{id}.starts")))
                .is_ok_and(|text| text.contains("started"))
            {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("shell did not reach the fixture command");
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
    assert_eq!(client.list_all_tools().await.unwrap().len(), 10);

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
    assert_eq!(
        snapshot["activations"],
        serde_json::to_value(&fixture.app.snapshot().activations).unwrap()
    );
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

#[tokio::test]
async fn full_receipt_journal_allows_ui_and_mcp_releases_with_durable_idempotent_retries() {
    let Fixture { directory, app } = Fixture::new();
    let historical = app
        .submit(start_request(&app, command_target("api")), Actor::desktop())
        .unwrap();
    finished(&app, &historical).await;
    app.shutdown().await;
    drop(app);

    // Model a long-lived journal without launching thousands of processes or issuing
    // thousands of fsyncs. Leave exactly two receipt slots for the two real recipe runs.
    let journal_path = directory.join("operations.v1.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let history = journal["operations"].as_object_mut().unwrap();
    while history.len() < 4094 {
        let mut entry = historical.clone();
        entry.id = Uuid::new_v4().to_string();
        entry.request_id = Uuid::new_v4().to_string();
        entry.state = "succeeded".into();
        history.insert(
            entry.request_id.clone(),
            serde_json::to_value(entry).unwrap(),
        );
    }
    std::fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();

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
    assert_eq!(fixture.app.snapshot().operations.len(), 4096);
    assert_eq!(
        fixture
            .app
            .submit(
                start_request(&fixture.app, command_target("api")),
                Actor::desktop()
            )
            .unwrap_err()
            .code,
        "RECEIPT_CAPACITY"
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
    assert_eq!(fixture.app.snapshot().operations.len(), 4098);
    assert_eq!(
        fixture.app.operation(&historical.request_id).unwrap().id,
        historical.id
    );
    let durable: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(durable["operations"][&ui_stop_key]["id"], ui_stop.id);
    assert_eq!(durable["operations"][&stopped.request_id]["id"], stopped.id);
    assert_eq!(durable["operations"].as_object().unwrap().len(), 4098);
    client.cancel().await.unwrap();
    drop(endpoint);
    let old_session = fixture.app.changes.session_id.clone();
    let Fixture { directory, app } = fixture;
    app.shutdown().await;
    let closed_app = Arc::downgrade(&app);
    drop(app);
    timeout(Duration::from_secs(5), async {
        while closed_app.strong_count() != 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("desktop IPC tasks did not release the owner");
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
async fn start_returns_before_slow_checks_and_stop_is_ordered_after_start() {
    let fixture = Fixture::new();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    commands
        .iter_mut()
        .find(|command| command.id == "api")
        .unwrap()
        .status_command = Some(slow_status());
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    let before = Instant::now();
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("api")),
            Actor::agent(),
        )
        .unwrap();
    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(
        fixture.app.operation(&receipt.request_id).unwrap().id,
        receipt.id
    );
    let stopped = release(
        &fixture.app,
        receipt.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    assert_eq!(stopped.state, "succeeded");
    assert_eq!(
        fixture.app.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    fixture.close().await;
}

#[cfg(unix)]
fn slow_status() -> String {
    "sleep 1; exit 1".into()
}
#[cfg(windows)]
fn slow_status() -> String {
    "Start-Sleep -Seconds 1; exit 1".into()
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
    fixture.app.shutdown().await;
    let old_session = fixture.app.changes.session_id.clone();
    let directory = fixture.directory.clone();
    drop(fixture.app);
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
    restarted.shutdown().await;
    std::fs::remove_dir_all(directory).unwrap();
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
    timeout(Duration::from_secs(5), async {
        while app.runtime.log_snapshot().len() < 100 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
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
    app.shutdown().await;
    fixture.close().await;
}

#[tokio::test]
async fn interrupted_receipts_are_not_replayed_and_live_owners_cannot_be_duplicated() {
    let fixture = Fixture::new();
    assert!(HandyApplication::open(fixture.directory.clone()).is_err());
    let request = start_request(&fixture.app, command_target("api"));
    let receipt = fixture.app.submit(request.clone(), Actor::agent()).unwrap();
    finished(&fixture.app, &receipt).await;
    fixture.app.shutdown().await;
    let directory = fixture.directory.clone();
    drop(fixture.app);
    // Simulate the last checkpoint being the accepted receipt when the process crashes.
    let journal_path = directory.join("operations.v1.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    journal["operations"][&receipt.request_id]["state"] = json!("queued");
    std::fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let restarted = HandyApplication::open(directory.clone()).unwrap();
    let retried = restarted.submit(request, Actor::agent()).unwrap();
    assert_eq!(retried.id, receipt.id);
    assert_eq!(retried.state, "interrupted");
    assert_eq!(retried.error.unwrap().code, "RUNTIME_RESTARTED");
    assert_eq!(
        restarted.runtime.entry("api").status,
        ProcessStatus::Stopped
    );
    restarted.shutdown().await;
    std::fs::remove_dir_all(directory).unwrap();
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
    std::fs::remove_dir_all(fixture.directory).unwrap();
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
        command.command = "Write-Output ('x' * 200000); Write-Output ('é' * 8000)".into();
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
    timeout(Duration::from_secs(5), async {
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
    .unwrap();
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
async fn config_v1_round_trips_without_migration_or_execution_metadata() {
    let fixture = Fixture::new();
    let saved = std::fs::read(fixture.directory.join("config.v1.json")).unwrap();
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
        std::fs::read(fixture.directory.join("config.v1.json")).unwrap(),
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
                "printf started > api.starts; while [ ! -f api.exit ]; do sleep 0.05; done".into();
            command.stop_command = Some("printf run >> cleanup.calls; if [ ! -f api.exit ]; then touch api.exit; sleep 0.2; exit 1; fi; printf done > cleanup.done".into());
            command.status_command = Some("exit 1".into());
        }
        #[cfg(windows)]
        {
            command.command = "Set-Content api.starts started; while (!(Test-Path api.exit)) { Start-Sleep -Milliseconds 50 }".into();
            command.stop_command = Some("Add-Content cleanup.calls run; if (!(Test-Path api.exit)) { New-Item api.exit; Start-Sleep -Milliseconds 200; exit 1 }; Set-Content cleanup.done done".into());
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
        while std::fs::read_to_string(fixture.directory.join("db.starts"))
            .unwrap()
            .matches("started")
            .count()
            < 2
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
async fn receipt_failure_before_replacement_has_no_effect_and_after_replacement_is_reconciled() {
    let fixture = Fixture::new();
    let temporary = fixture.directory.join("operations.v1.tmp");
    std::fs::create_dir(&temporary).unwrap();
    let request = start_request(&fixture.app, command_target("api"));
    let error = fixture
        .app
        .submit(request.clone(), Actor::desktop())
        .unwrap_err();
    assert_eq!(error.code, "RECEIPT_WRITE_FAILED");
    assert!(fixture.app.snapshot().operations.is_empty());
    assert!(fixture.app.snapshot().activations.is_empty());
    assert!(!fixture.directory.join("api.starts").exists());
    std::fs::remove_dir(&temporary).unwrap();

    fixture.app.fail_receipt_sync_after_replace();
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
    app.shutdown().await;
    drop(app);
    let path = directory.join("operations.v1.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let legacy = journal["operations"][&key].as_object_mut().unwrap();
    legacy.remove("originalIntent");
    legacy.insert("target".into(), json!(null));
    std::fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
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
