#![cfg(feature = "core")]

use handy_lib::application::HandyApplication;
use handy_lib::ipc::{connect, LocalEndpoint};
use rmcp::{model::CallToolRequestParams, ServiceExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct TempProfile(PathBuf);

impl Drop for TempProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn arguments(name: &'static str, payload: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name).with_arguments(payload.as_object().unwrap().clone())
}

fn definition_apply(preview: &Value) -> Value {
    json!({
        "previewId": preview["previewId"],
        "expectedSessionId": preview["sessionId"],
        "expectedConfigRevision": preview["configRevision"],
        "requestId": Uuid::new_v4().to_string(),
    })
}

#[tokio::test]
async fn revoke_full_control_blocks_applying_its_pending_preview_over_ordinary_mcp() {
    let profile = TempProfile(std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple())));
    std::fs::create_dir(&profile.0).unwrap();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    app.save_project(
        serde_json::from_value(json!({
            "id":"project", "name":"Fixture stack", "baseDir":profile.0.canonicalize().unwrap(),
        }))
        .unwrap(),
        serde_json::from_value(json!([{
            "id":"api", "projectId":"project", "name":"Fixture API", "command":"echo ready",
        }]))
        .unwrap(),
        app.snapshot().config_revision,
    )
    .unwrap();
    let revision = app.snapshot().config_revision;
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    endpoint.set_definition_edits(true).unwrap();
    endpoint.set_full_agent_control(true).unwrap();
    let client =
        ().serve(connect(Path::new(&status.connection_file)).await.unwrap())
            .await
            .unwrap();

    let readiness = |revision| {
        arguments(
            "handy_control",
            json!({
                "action": "preview_readiness_settings",
                "input": {
                    "serviceId": "api",
                    "expectedConfigRevision": revision,
                    "policy": {"timing":{"deadlineMs":45000}},
                },
            }),
        )
    };
    let preview = client.call_tool(readiness(revision)).await.unwrap();
    assert_ne!(preview.is_error, Some(true), "{preview:?}");
    let preview = preview.structured_content.unwrap();
    let lowered = endpoint.set_full_agent_control(false).unwrap();
    assert!(lowered.definition_edits_enabled && !lowered.full_agent_control_enabled);
    let blocked = client
        .call_tool(arguments(
            "handy_definition_apply",
            definition_apply(&preview["data"]),
        ))
        .await
        .unwrap();
    assert_eq!(blocked.is_error, Some(true), "{blocked:?}");
    assert_eq!(
        blocked.structured_content.unwrap()["error"]["code"],
        "PREVIEW_EXPIRED"
    );
    assert_eq!(app.snapshot().config_revision, revision);
    assert_eq!(
        app.readiness_settings("api").unwrap().0.timing.deadline_ms,
        30_000
    );

    let ordinary = client
        .call_tool(arguments(
            "handy_definition_preview",
            json!({
                "kind": "recipe",
                "name": "Ordinary editing remains available",
                "targets": [{"kind":"command","id":"api"}],
            }),
        ))
        .await
        .unwrap();
    assert_ne!(ordinary.is_error, Some(true), "{ordinary:?}");
    let ordinary = ordinary.structured_content.unwrap();
    let allowed = client
        .call_tool(arguments(
            "handy_definition_apply",
            definition_apply(&ordinary),
        ))
        .await
        .unwrap();
    assert_ne!(allowed.is_error, Some(true), "{allowed:?}");
    assert_eq!(app.snapshot().config_revision, revision + 1);

    endpoint.set_full_agent_control(true).unwrap();
    let fresh = client.call_tool(readiness(revision + 1)).await.unwrap();
    assert_ne!(fresh.is_error, Some(true), "{fresh:?}");
    let fresh = fresh.structured_content.unwrap();
    let request = definition_apply(&fresh["data"]);
    let unconfirmed = client
        .call_tool(arguments(
            "handy_control",
            json!({
                "action": "apply_definition",
                "input": {"request": request},
            }),
        ))
        .await
        .unwrap();
    assert_eq!(
        unconfirmed.structured_content.unwrap()["error"]["code"],
        "CONTROL_CONFIRMATION_REQUIRED"
    );
    assert_eq!(app.snapshot().config_revision, revision + 1);
    let applied = client
        .call_tool(arguments(
            "handy_control",
            json!({
                "action": "apply_definition",
                "input": {"request": request},
                "confirm": true
            }),
        ))
        .await
        .unwrap();
    assert_ne!(applied.is_error, Some(true), "{applied:?}");
    assert_eq!(
        app.readiness_settings("api").unwrap().0.timing.deadline_ms,
        45_000
    );

    client.cancel().await.unwrap();
    drop(endpoint);
    assert!(app.shutdown().await);
}
