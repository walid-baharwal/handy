#![cfg(feature = "core")]

use handy_lib::application::{HandyApplication, LogRequest};
use handy_lib::ipc::LocalEndpoint;
use handy_lib::security::Environment;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use uuid::Uuid;

struct TempProfile(PathBuf);

impl TempProfile {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn run(connection: Option<&Path>, arguments: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_handy"));
    if let Some(path) = connection {
        command.arg("--connection").arg(path);
    }
    let child = command.args(arguments).kill_on_drop(true).output();
    timeout(Duration::from_secs(40), child)
        .await
        .expect("Handy CLI did not exit")
        .expect("Could not launch the Handy CLI test binary")
}

async fn machine(connection: &Path, arguments: &[&str], exit: i32) -> Value {
    let output = run(Some(connection), arguments).await;
    machine_output(output, exit)
}

fn machine_output(output: std::process::Output, exit: i32) -> Value {
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(exit), "{stdout}");
    assert_eq!(stdout.lines().count(), 1);
    let result: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(result["version"], 1);
    assert_eq!(result["ok"], exit == 0);
    result
}

#[tokio::test]
async fn offline_help_and_machine_errors_do_not_start_the_desktop() {
    let profile = TempProfile::new();
    let missing = profile.0.join("does not exist.json");

    let help = run(Some(&missing), &["logs", "--help"]).await;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--since"));
    let control_help = run(Some(&missing), &["control", "--help"]).await;
    assert!(control_help.status.success());
    let control_help = String::from_utf8_lossy(&control_help.stdout);
    assert!(control_help.contains("control list") && control_help.contains("--confirm"));
    let version = run(Some(&missing), &["--version"]).await;
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains(env!("CARGO_PKG_VERSION")));

    let unknown = machine(&missing, &["services", "list", "--wat", "--json"], 2).await;
    assert_eq!(unknown["error"]["code"], "INVALID_ARGUMENTS");
    let image_scope = machine(
        &missing,
        &[
            "images",
            "preview",
            "--service",
            "fixture-service",
            "--candidate",
            "fixture-candidate",
            "--all-labs",
            "--json",
        ],
        2,
    )
    .await;
    assert_eq!(image_scope["error"]["code"], "INVALID_ARGUMENTS");

    let unavailable = machine(&missing, &["status", "--json"], 3).await;
    assert_eq!(unavailable["error"]["code"], "HANDY_UNAVAILABLE");
    assert!(std::fs::read_dir(&profile.0).unwrap().next().is_none());
}

#[tokio::test]
async fn control_rejects_malformed_json_before_connecting() {
    let profile = TempProfile::new();
    let missing = profile.0.join("missing-connection.json");
    let malformed = profile.0.join("malformed.json");
    std::fs::write(&malformed, b"[\"fixture\"]").unwrap();
    let response = machine(
        &missing,
        &[
            "control",
            "get_snapshot",
            "--file",
            malformed.to_str().unwrap(),
            "--json",
        ],
        2,
    )
    .await;
    assert_eq!(response["error"]["code"], "INVALID_ARGUMENTS");
    assert_eq!(
        response["error"]["message"],
        "Provide one UTF-8 JSON object"
    );
}

#[tokio::test]
async fn native_cli_control_requires_owner_consent_and_dispatches_exact_input() {
    let profile = TempProfile::new();
    let environment = Arc::new(Environment::from_values(Default::default()));
    let app = HandyApplication::with_environment(profile.0.clone(), environment).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);

    let denied = machine(&connection, &["control", "list", "--json"], 3).await;
    assert_eq!(denied["error"]["code"], "FULL_AGENT_CONTROL_DISABLED");
    endpoint.set_full_agent_control(true).unwrap();

    let list = machine(&connection, &["control", "list", "--json"], 0).await;
    let actions = list["data"]["actions"].as_array().unwrap();
    assert!(actions
        .iter()
        .any(|entry| entry["action"] == "get_snapshot"));
    assert!(actions.iter().all(|entry| entry["description"].is_string()));
    let apply_definition = actions
        .iter()
        .find(|entry| entry["action"] == "apply_definition")
        .expect("apply_definition is listed");
    assert_eq!(apply_definition["destructive"], true);

    let input = profile.0.join("exact input.json");
    std::fs::write(&input, br#"{"labId":"default"}"#).unwrap();
    let path = input.to_str().unwrap();
    let snapshot = machine(
        &connection,
        &["control", "get_snapshot", "--file", path, "--json"],
        0,
    )
    .await;
    assert_eq!(snapshot["sessionId"], app.changes.session_id.as_str());
    assert_eq!(
        snapshot["data"]["sessionId"],
        app.changes.session_id.as_str()
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_handy"))
        .arg("--connection")
        .arg(&connection)
        .args(["control", "get_snapshot", "--stdin", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"labId":"default"}"#)
        .await
        .unwrap();
    let piped = timeout(Duration::from_secs(40), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        machine_output(piped, 0)["data"]["sessionId"],
        app.changes.session_id.as_str()
    );

    let unknown = machine(
        &connection,
        &["control", "unknown_action", "--file", path, "--json"],
        4,
    )
    .await;
    assert_eq!(unknown["error"]["code"], "ACTION_NOT_FOUND");
    let unconfirmed = machine(
        &connection,
        &["control", "clear_logs", "--file", path, "--json"],
        2,
    )
    .await;
    assert_eq!(
        unconfirmed["error"]["code"],
        "CONTROL_CONFIRMATION_REQUIRED"
    );
    let confirmed = machine(
        &connection,
        &[
            "control",
            "clear_logs",
            "--file",
            path,
            "--confirm",
            "--json",
        ],
        0,
    )
    .await;
    assert!(confirmed["data"].is_u64());

    endpoint.set_full_agent_control(false).unwrap();
    let revoked = machine(
        &connection,
        &["control", "get_snapshot", "--file", path, "--json"],
        3,
    )
    .await;
    assert_eq!(revoked["error"]["code"], "FULL_AGENT_CONTROL_DISABLED");
}

#[tokio::test]
async fn native_cli_lab_inspect_preserves_identity_and_opts_into_recorded_resources() {
    let profile = TempProfile::new();
    let environment = Arc::new(Environment::from_values(Default::default()));
    let app = HandyApplication::with_environment(profile.0.clone(), environment).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);

    let legacy = machine(
        &connection,
        &["labs", "inspect", "--lab", "default", "--json"],
        0,
    )
    .await;
    assert_eq!(
        legacy["data"],
        serde_json::to_value(app.inspect_lab("default").unwrap()).unwrap()
    );

    let mut opted_in = machine(
        &connection,
        &[
            "labs",
            "inspect",
            "--lab",
            "default",
            "--resources",
            "--json",
        ],
        0,
    )
    .await;
    let resources = opted_in["data"]
        .as_object_mut()
        .unwrap()
        .remove("resources")
        .unwrap();
    assert_eq!(opted_in["data"], legacy["data"]);
    assert_eq!(resources["source"], "recordedLocalState");
    assert_eq!(resources["liveVerified"], false);
    assert_eq!(resources["status"], "noCurrentClaims");
    assert!(resources["counts"].is_array());
}

#[tokio::test]
async fn native_cli_uses_same_authenticated_receipts_and_revokes_old_connections() {
    let profile = TempProfile::new();
    #[cfg(unix)]
    let (start_script, status_script) = (
        "printf '%s\n' 'CLI fixture'",
        "while [ ! -f probe.release ]; do sleep 0.05; done; exit 1",
    );
    #[cfg(windows)]
    let (start_script, status_script) = (
        "Write-Output 'CLI fixture'",
        "while (!(Test-Path -LiteralPath 'probe.release')) { Start-Sleep -Milliseconds 50 }; exit 1",
    );
    let config = json!({
        "schemaVersion": 1,
        "projects": {"fixture": {
            "id": "fixture", "name": "CLI Test", "baseDir": profile.0, "commandIds": ["fixture-service"]
        }},
        "commands": {"fixture-service": {
            "id": "fixture-service", "projectId": "fixture", "name": "CLI Test Service",
            "command": start_script, "cwd": ".", "statusCommand": status_script
        }},
        "groups": {}
    });
    std::fs::write(
        profile.0.join("config.v1.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let values = std::env::vars_os().filter(|(key, _)| key != "SHELL");
    #[cfg(unix)]
    let values = values.chain(std::iter::once(("SHELL".into(), "/bin/sh".into())));
    let environment = Arc::new(Environment::from_values(values.collect()));
    let app = HandyApplication::with_environment(profile.0.clone(), environment).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    let copy_with_spaces = profile.0.join("ipc/connection with spaces.json");
    std::fs::copy(&connection, &copy_with_spaces).unwrap();
    let session = &app.changes.session_id;
    let health = machine(&connection, &["status", "--json"], 0).await;
    assert_eq!(health["sessionId"], session.as_str());
    assert!(health["data"]["lifecycle"].is_object());
    for key in ["operations", "commands", "runtime", "entries"] {
        assert!(health["data"].get(key).is_none());
    }
    let services = machine(
        &connection,
        &[
            "services",
            "list",
            "--project",
            "fixture",
            "--service",
            "fixture-service",
            "--managed",
            "false",
            "--fields",
            "id,name,status",
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(services["data"]["services"][0]["id"], "fixture-service");
    assert_eq!(services["data"]["services"][0]["name"], "CLI Test Service");
    assert!(services["data"]["services"][0].get("health").is_none());
    let request = Uuid::new_v4().to_string();
    let missing = machine(
        &connection,
        &[
            "start",
            "--service",
            "missing",
            "--session",
            session,
            "--request-id",
            &request,
            "--json",
        ],
        4,
    )
    .await;
    assert_eq!(missing["error"]["code"], "TARGET_NOT_FOUND");

    let accepted = machine(
        &copy_with_spaces,
        &[
            "start",
            "--service",
            "fixture-service",
            "--session",
            session,
            "--request-id",
            &request,
            "--json",
        ],
        0,
    )
    .await;
    let operation_id = accepted["data"]["operationId"].as_str().unwrap();
    let activation_id = accepted["data"]["activationId"].as_str().unwrap();
    assert_eq!(accepted["sessionId"], session.as_str());
    assert_eq!(accepted["data"]["requestId"], request);

    let timeout_result = machine(
        &connection,
        &[
            "operation",
            "wait",
            operation_id,
            "--timeout",
            "150ms",
            "--json",
        ],
        6,
    )
    .await;
    assert_eq!(timeout_result["error"]["code"], "WAIT_TIMEOUT");
    std::fs::write(profile.0.join("probe.release"), "").unwrap();
    let recovered = machine(&connection, &["operation", "wait", &request, "--json"], 0).await;
    assert_eq!(recovered["data"]["operationId"], operation_id);

    timeout(Duration::from_secs(20), async {
        loop {
            let page = app
                .logs(LogRequest {
                    command_id: Some("fixture-service".into()),
                    ..Default::default()
                })
                .unwrap();
            if page.entries.iter().any(|entry| entry.text == "CLI fixture") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("The runtime did not capture the single-line fixture output");
    let filtered = machine(
        &connection,
        &[
            "logs",
            "--service",
            "fixture-service",
            "--stream",
            "stdout",
            "--contains",
            "CLI fixture",
            "--limit",
            "1",
            "--max-bytes",
            "1024",
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(filtered["data"]["entries"][0]["text"], "CLI fixture");
    assert!(serde_json::to_vec(&filtered["data"]).unwrap().len() <= 1024);
    let cursor = filtered["data"]["cursor"].as_str().unwrap();
    let wrong_filter = machine(
        &connection,
        &["logs", "--stream", "stderr", "--cursor", cursor, "--json"],
        2,
    )
    .await;
    assert_eq!(wrong_filter["error"]["code"], "INVALID_CURSOR");

    endpoint.set_enabled(true).unwrap();
    let stale = machine(&copy_with_spaces, &["status", "--json"], 3).await;
    assert_eq!(stale["error"]["code"], "MCP_ACCESS_DENIED");
    let replay = machine(
        &connection,
        &[
            "start",
            "--service",
            "fixture-service",
            "--session",
            session,
            "--request-id",
            &request,
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(replay["data"]["operationId"], operation_id);
    let conflict = machine(
        &connection,
        &[
            "stop",
            "--activation",
            activation_id,
            "--session",
            session,
            "--request-id",
            &request,
            "--json",
        ],
        4,
    )
    .await;
    assert_eq!(conflict["error"]["code"], "IDEMPOTENCY_CONFLICT");

    let stop_request = Uuid::new_v4().to_string();
    let released = machine(
        &connection,
        &[
            "stop",
            "--activation",
            activation_id,
            "--session",
            session,
            "--request-id",
            &stop_request,
            "--wait",
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(released["data"]["state"], "succeeded");
    assert_eq!(released["data"]["activationId"], activation_id);
    assert_ne!(released["data"]["operationId"], operation_id);
    let first = machine(
        &connection,
        &[
            "operations",
            "list",
            "--state",
            "succeeded",
            "--limit",
            "1",
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(
        first["data"]["operations"][0]["id"],
        released["data"]["operationId"]
    );
    let history_cursor = first["data"]["nextCursor"].as_str().unwrap();
    let second = machine(
        &connection,
        &[
            "operations",
            "list",
            "--state",
            "succeeded",
            "--limit",
            "1",
            "--cursor",
            history_cursor,
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(second["data"]["operations"][0]["id"], operation_id);
    assert!(second["data"]["nextCursor"].is_null());
    drop(endpoint);
    app.shutdown().await;
}

#[tokio::test]
async fn binding_switch_requires_a_preview_before_connecting() {
    let profile = TempProfile::new();
    let absent = profile.0.join("absent connection.json");
    let request = Uuid::new_v4().to_string();
    let session = Uuid::new_v4().to_string();
    let instance = "7:defaultfixture-service";

    let missing_preview = machine(
        &absent,
        &[
            "switch",
            "--instance",
            instance,
            "--binding",
            "binding",
            "--request-id",
            &request,
            "--session",
            &session,
            "--json",
        ],
        2,
    )
    .await;
    assert_eq!(missing_preview["error"]["code"], "INVALID_ARGUMENTS");
    assert!(missing_preview["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--preview"));

    let preview = Uuid::new_v4().to_string();
    let unavailable = machine(
        &absent,
        &[
            "switch",
            "--instance",
            instance,
            "--binding",
            "binding",
            "--preview",
            &preview,
            "--request-id",
            &request,
            "--session",
            &session,
            "--json",
        ],
        3,
    )
    .await;
    assert_eq!(unavailable["error"]["code"], "HANDY_UNAVAILABLE");
}

#[tokio::test]
async fn image_preview_requires_one_intent_before_connecting() {
    let profile = TempProfile::new();
    let absent = profile.0.join("absent connection.json");
    let ambiguous = machine(
        &absent,
        &[
            "images",
            "preview",
            "--service",
            "fixture-service",
            "--candidate",
            "image-candidate",
            "--restore",
            "--json",
        ],
        2,
    )
    .await;
    assert_eq!(ambiguous["error"]["code"], "INVALID_ARGUMENTS");
    assert!(ambiguous["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--candidate or --restore"));

    let explicit = machine(
        &absent,
        &[
            "images",
            "preview",
            "--service",
            "fixture-service",
            "--candidate",
            "image-candidate",
            "--allow-pull",
            "--json",
        ],
        3,
    )
    .await;
    assert_eq!(explicit["error"]["code"], "HANDY_UNAVAILABLE");
}

#[tokio::test]
async fn observation_requires_an_approved_endpoint_id_instead_of_a_url() {
    let profile = TempProfile::new();
    let absent = profile.0.join("absent connection.json");
    let error = machine(
        &absent,
        &[
            "endpoints",
            "observe",
            "--url",
            "https://example.test",
            "--json",
        ],
        2,
    )
    .await;
    assert_eq!(error["error"]["code"], "INVALID_ARGUMENTS");
}

#[tokio::test]
async fn cli_previews_readiness_without_admission_and_observes_a_completed_one_shot() {
    use handy_lib::application::Actor;
    use handy_lib::definitions::DefinitionApplyRequest;
    use handy_lib::dependency_graph::ReadinessPolicy;

    let profile = TempProfile::new();
    let config = json!({
        "schemaVersion": 1,
        "projects": {"fixture": {
            "id": "fixture", "name": "CLI Test", "baseDir": profile.0, "commandIds": ["job", "legacy"]
        }},
        "commands": {
            "job": {"id": "job", "projectId": "fixture", "name": "Job", "command": "exit 0", "cwd": "."},
            "legacy": {"id": "legacy", "projectId": "fixture", "name": "Legacy", "command": "exit 0", "cwd": "."}
        },
        "groups": {}
    });
    std::fs::write(
        profile.0.join("config.v1.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let values = std::env::vars_os().filter(|(key, _)| key != "SHELL");
    #[cfg(unix)]
    let values = values.chain(std::iter::once(("SHELL".into(), "/bin/sh".into())));
    let app = HandyApplication::with_environment(
        profile.0.clone(),
        Arc::new(Environment::from_values(values.collect())),
    )
    .unwrap();
    let session = app.changes.session_id.clone();
    let (_, config_revision) = app.readiness_settings("job").unwrap();
    let preview = app
        .preview_readiness_settings(
            "job",
            ReadinessPolicy {
                one_shot: true,
                ..ReadinessPolicy::default()
            },
            config_revision,
        )
        .unwrap();
    app.apply_definition(
        DefinitionApplyRequest {
            preview_id: preview.preview_id,
            request_id: Uuid::new_v4().to_string(),
            expected_session_id: session.clone(),
            expected_config_revision: config_revision,
        },
        Actor::desktop(),
    )
    .unwrap();

    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    let preview = machine(
        &connection,
        &["start", "--service", "job", "--dry-run", "--json"],
        0,
    )
    .await;
    assert_eq!(preview["data"]["graph"]["startOrder"], json!(["job"]));
    assert_eq!(
        preview["data"]["graph"]["acquisitions"][0]["action"],
        "launch"
    );

    assert!(app.snapshot().operations.is_empty());
    assert!(app.snapshot().activations.is_empty());

    let request = Uuid::new_v4().to_string();
    let ready = machine(
        &connection,
        &[
            "start",
            "--service",
            "job",
            "--wait-for",
            "ready",
            "--session",
            &session,
            "--request-id",
            &request,
            "--json",
        ],
        0,
    )
    .await;
    assert_eq!(ready["data"]["readinessState"], "ready");
    let id = ready["data"]["activationId"].as_str().unwrap();
    let reused = machine(
        &connection,
        &["start", "--service", "job", "--dry-run", "--json"],
        0,
    )
    .await;
    assert_eq!(
        reused["data"]["graph"]["acquisitions"][0]["action"],
        "checkExisting"
    );
    assert!(reused["data"]["graph"]["acquisitions"][0]["current"]["generationId"].is_string());
    assert_eq!(app.snapshot().operations.len(), 1);

    let observed = machine(
        &connection,
        &["wait", "--activation", id, "--for", "ready", "--json"],
        0,
    )
    .await;
    assert_eq!(observed["data"]["state"], "ready");
    assert_eq!(observed["data"]["readiness"][0]["phase"], "completed");

    let request = Uuid::new_v4().to_string();
    let legacy = machine(
        &connection,
        &[
            "start",
            "--service",
            "legacy",
            "--wait-for",
            "ready",
            "--session",
            &session,
            "--request-id",
            &request,
            "--json",
        ],
        5,
    )
    .await;
    assert_eq!(legacy["error"]["code"], "READINESS_UNDEFINED");
    assert_eq!(legacy["data"]["requestId"], request);
    assert!(legacy["data"]["operationId"].is_string());

    drop(endpoint);
    app.shutdown().await;
}

#[tokio::test]
async fn native_cli_resource_policy_requires_current_edit_access_and_replays_exactly() {
    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    let policy = machine(
        &connection,
        &[
            "resources",
            "policy",
            "--lab",
            "default",
            "--fields",
            "policyRevision,configRevision",
            "--json",
        ],
        0,
    )
    .await;
    let input = profile.0.join("review with spaces.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&json!({
            "labId":"default",
            "expectedConfigRevision":policy["data"]["configRevision"],
            "expectedPolicyRevision":policy["data"]["policyRevision"],
            "changes":[],
            "reserve":{"cpuPercent":12,"memoryPercent":15,"diskBytes":0},
        }))
        .unwrap(),
    )
    .unwrap();
    let preview = [
        "resources",
        "preview",
        "--file",
        input.to_str().unwrap(),
        "--json",
    ];
    let denied = machine(&connection, &preview, 3).await;
    assert_eq!(denied["error"]["code"], "DEFINITION_EDITS_DISABLED");
    endpoint.set_definition_edits(true).unwrap();
    let first = machine(&connection, &preview, 0).await;
    let other = machine(&connection, &preview, 0).await;
    let apply = |review: &Value, key: &str| {
        vec![
            "resources".into(),
            "apply".into(),
            "--preview".into(),
            review["data"]["previewId"].as_str().unwrap().to_string(),
            "--session".into(),
            review["sessionId"].as_str().unwrap().to_string(),
            "--config-revision".into(),
            review["data"]["configRevision"].to_string(),
            "--policy-revision".into(),
            review["data"]["policyRevision"].to_string(),
            "--request-id".into(),
            key.to_string(),
            "--json".into(),
        ]
    };
    let first_args = apply(&first, &Uuid::new_v4().to_string());
    let first_args: Vec<_> = first_args.iter().map(String::as_str).collect();
    endpoint.set_definition_edits(false).unwrap();
    let denied_apply = machine(&connection, &first_args, 3).await;
    assert_eq!(denied_apply["error"]["code"], "DEFINITION_EDITS_DISABLED");
    endpoint.set_definition_edits(true).unwrap();
    let saved = machine(&connection, &first_args, 0).await;
    assert_eq!(machine(&connection, &first_args, 0).await, saved);
    let stale_args = apply(&other, &Uuid::new_v4().to_string());
    let stale_args: Vec<_> = stale_args.iter().map(String::as_str).collect();
    machine(&connection, &stale_args, 4).await;
    drop(endpoint);
    app.shutdown().await;
}
