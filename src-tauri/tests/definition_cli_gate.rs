#![cfg(feature = "core")]

use handy_lib::application::HandyApplication;
use handy_lib::ipc::LocalEndpoint;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn cli(connection: &Path, args: &[&str], stdin: Option<&[u8]>) -> Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_handy"));
    process.arg("--connection").arg(connection).args(args);
    process
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if stdin.is_some() {
        process.stdin(Stdio::piped());
    }
    let mut child = process.spawn().unwrap();
    let result = timeout(Duration::from_secs(10), async {
        if let Some(data) = stdin {
            let mut input = child.stdin.take().unwrap();
            input.write_all(data).await.unwrap();
        }
        child.wait_with_output().await
    })
    .await
    .expect("definition CLI did not exit in time")
    .unwrap();
    result
}

async fn machine(connection: &Path, args: &[&str], stdin: Option<&[u8]>, exit: i32) -> Value {
    let output = cli(connection, args, stdin).await;
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(exit), "{stdout}");
    assert_eq!(stdout.lines().count(), 1);
    let response: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(response["ok"], exit == 0);
    response
}

#[tokio::test]
async fn help_and_input_errors_are_offline() {
    let profile = Profile::new();
    let missing = profile.0.join("connection.json");
    let help = cli(&missing, &["definitions", "preview", "--help"], None).await;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--stdin"));

    for payload in [b"[]".as_slice(), b"{".as_slice()] {
        let result = machine(
            &missing,
            &["definitions", "validate", "--stdin", "--json"],
            Some(payload),
            2,
        )
        .await;
        assert_eq!(result["error"]["code"], "INVALID_ARGUMENTS");
    }
    let oversized = vec![b' '; 256 * 1024 + 1];
    let result = machine(
        &missing,
        &["definitions", "validate", "--stdin", "--json"],
        Some(&oversized),
        2,
    )
    .await;
    assert_eq!(result["error"]["code"], "INVALID_ARGUMENTS");
    assert!(result["error"]["message"]
        .as_str()
        .unwrap()
        .contains("256 KiB"));
}

#[tokio::test]
async fn preview_and_apply_require_separate_edit_access() {
    let profile = Profile::new();
    let config = json!({
        "schemaVersion": 1,
        "projects": {"p": {
            "id":"p","name":"Fixture project","baseDir":profile.0,"commandIds":["service"],
        }},
        "commands": {"service": {
            "id":"service","projectId":"p","name":"Fixture service","command":"echo fixture","cwd":".",
        }}
    });
    fs::write(
        profile.0.join("config.v1.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    let recipe = json!({"kind":"recipe","name":"Fixture recipe","targets":[{"kind":"command","id":"service"}]});
    let change_path = profile.0.join("recipe change.json");
    fs::write(&change_path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let change_file = change_path.to_str().unwrap();
    let validation = machine(
        &connection,
        &["definitions", "validate", "--file", change_file, "--json"],
        None,
        0,
    )
    .await;
    assert!(validation["data"].is_object());
    let denied = machine(
        &connection,
        &["definitions", "preview", "--file", change_file, "--json"],
        None,
        3,
    )
    .await;
    assert_eq!(denied["error"]["code"], "DEFINITION_EDITS_DISABLED");

    endpoint.set_definition_edits(true).unwrap();
    let preview = machine(
        &connection,
        &["definitions", "preview", "--file", change_file, "--json"],
        None,
        0,
    )
    .await;
    let preview_id = preview["data"]["previewId"].as_str().unwrap();
    let session_id = preview["sessionId"].as_str().unwrap();
    let revision = preview["data"]["configRevision"]
        .as_u64()
        .unwrap()
        .to_string();
    let key = Uuid::new_v4().to_string();
    let apply = [
        "definitions",
        "apply",
        "--preview",
        preview_id,
        "--session",
        session_id,
        "--config-revision",
        &revision,
        "--request-id",
        &key,
        "--json",
    ];
    let competitor = machine(
        &connection,
        &["definitions", "preview", "--file", change_file, "--json"],
        None,
        0,
    )
    .await;
    let first = machine(&connection, &apply, None, 0).await;
    let competing_preview = competitor["data"]["previewId"].as_str().unwrap();
    let competing_key = Uuid::new_v4().to_string();
    let stale = machine(
        &connection,
        &[
            "definitions",
            "apply",
            "--preview",
            competing_preview,
            "--session",
            session_id,
            "--config-revision",
            &revision,
            "--request-id",
            &competing_key,
            "--json",
        ],
        None,
        4,
    )
    .await;
    assert!(stale["error"]["code"].is_string());
    assert_eq!(machine(&connection, &apply, None, 0).await, first);
    let id = first["data"]["targets"][0]["id"].as_str().unwrap();
    let inspected = machine(
        &connection,
        &["definitions", "inspect", "--recipe", id, "--json"],
        None,
        0,
    )
    .await;
    assert!(inspected["data"].is_object());
    endpoint.set_definition_edits(false).unwrap();
    let revoked = machine(&connection, &apply, None, 3).await;
    assert_eq!(revoked["error"]["code"], "DEFINITION_EDITS_DISABLED");

    drop(endpoint);
    app.shutdown().await;
    let closed = Arc::downgrade(&app);
    drop(app);
    timeout(Duration::from_secs(5), async {
        while closed.strong_count() != 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("desktop did not release its profile");

    let restarted = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(restarted.clone(), &profile.0).unwrap();
    assert!(!endpoint.set_enabled(true).unwrap().definition_edits_enabled);
    let denied_after_restart = machine(&connection, &apply, None, 3).await;
    assert_eq!(
        denied_after_restart["error"]["code"],
        "DEFINITION_EDITS_DISABLED"
    );
    endpoint.set_definition_edits(true).unwrap();
    assert_eq!(machine(&connection, &apply, None, 0).await, first);
    drop(endpoint);
    restarted.shutdown().await;
}

#[tokio::test]
async fn edit_access_clears_on_disable_and_only_current_credentials_survive_rotation() {
    let profile = Profile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().definition_edits_enabled);
    assert!(endpoint.set_definition_edits(true).is_err());

    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    let old_connection = profile.0.join("ipc/old.json");
    fs::copy(&connection, &old_connection).unwrap();

    assert!(
        endpoint
            .set_definition_edits(true)
            .unwrap()
            .definition_edits_enabled
    );
    assert!(endpoint.set_enabled(true).unwrap().definition_edits_enabled);
    assert!(handy_lib::ipc::connect(&old_connection).await.is_err());
    assert!(handy_lib::ipc::connect(&connection).await.is_ok());

    assert!(
        !endpoint
            .set_enabled(false)
            .unwrap()
            .definition_edits_enabled
    );
    assert!(!endpoint.set_enabled(true).unwrap().definition_edits_enabled);
    drop(endpoint);
    app.shutdown().await;
}
