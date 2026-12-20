use crate::application::{Action, Actor, HandyApplication, Operation, OperationRequest};
use crate::core_tests::Fixture;
use crate::ipc::{connect, LocalEndpoint};
use crate::model::{TargetKind, TargetRef};
use crate::runtime::ProcessStatus;
use rmcp::{model::CallToolRequestParams, ServiceExt};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

async fn finished(app: &HandyApplication, operation: &Operation) -> Operation {
    timeout(Duration::from_secs(10), async {
        loop {
            let result = app.operation(&operation.id).unwrap();
            if !matches!(result.state.as_str(), "queued" | "running") {
                return result;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("operation did not complete")
}

fn acquire(app: &Arc<HandyApplication>, group: &str, actor: Actor) -> Operation {
    app.submit(
        OperationRequest {
            request_id: Uuid::new_v4().to_string(),
            expected_session_id: app.changes.session_id.clone(),
            action: Action::Start,
            target: Some(TargetRef {
                kind: TargetKind::Group,
                id: group.into(),
            }),
            activation_id: None,
        },
        actor,
    )
    .unwrap()
}

#[tokio::test]
async fn full_control_target_stop_releases_only_the_desktop_claim_and_records_the_agent() {
    let fixture = Fixture::new();
    let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    endpoint.set_full_agent_control(true).unwrap();
    let client = ()
        .serve(
            connect(std::path::Path::new(&status.connection_file))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let ui = acquire(&fixture.app, "first", Actor::desktop());
    let agent = acquire(&fixture.app, "second", Actor::agent());
    assert_eq!(finished(&fixture.app, &ui).await.state, "succeeded");
    assert_eq!(finished(&fixture.app, &agent).await.state, "succeeded");
    let request_id = Uuid::new_v4().to_string();
    let input = json!({
        "labId": "default",
        "target": {"kind":"group","id":"first"},
        "requestId": request_id,
        "expectedSessionId": fixture.app.changes.session_id
    });
    let request = |confirm| {
        let envelope = json!({"action":"stop_target","input":input,"confirm":confirm});
        CallToolRequestParams::new("handy_control")
            .with_arguments(envelope.as_object().unwrap().clone())
    };

    let unconfirmed = client.call_tool(request(false)).await.unwrap();
    let before = fixture.app.snapshot();
    let response = client.call_tool(request(true)).await.unwrap();
    let response = response.structured_content.unwrap_or(Value::Null);
    let admitted = serde_json::from_value::<Operation>(response["data"][0].clone());
    let retry = client.call_tool(request(true)).await.unwrap();
    let done = if let Ok(receipt) = &admitted {
        Some(finished(&fixture.app, receipt).await)
    } else {
        None
    };
    let after = fixture.app.snapshot();
    let state = |service| fixture.app.runtime.entry(service).status;
    let runtimes = [state("api"), state("db"), state("worker")];
    client.cancel().await.unwrap();
    drop(endpoint);
    fixture.close().await;

    assert_eq!(
        unconfirmed.structured_content.unwrap_or(Value::Null)["error"]["code"],
        "CONTROL_CONFIRMATION_REQUIRED"
    );
    assert!(before
        .activations
        .iter()
        .any(|owner| { Some(&owner.id) == ui.activation_id.as_ref() && owner.state == "active" }));
    let admitted =
        admitted.unwrap_or_else(|error| panic!("No target-stop receipt: {error}. {response}"));
    assert_eq!(admitted.actor.kind, "mcp");
    assert_eq!(admitted.activation_id, ui.activation_id);
    assert_eq!(
        retry.structured_content.unwrap_or(Value::Null)["data"][0]["id"],
        admitted.id
    );

    let done = done.unwrap();
    assert_eq!(done.state, "succeeded");
    assert!(done
        .results
        .iter()
        .any(|row| row.command_id == "db" && row.outcome == "retained"));
    assert!(after.activations.iter().any(|owner| {
        Some(&owner.id) == agent.activation_id.as_ref() && owner.state == "active"
    }));
    assert!(!after
        .activations
        .iter()
        .any(|owner| { Some(&owner.id) == ui.activation_id.as_ref() && owner.state == "active" }));
    assert_eq!(
        runtimes,
        [
            ProcessStatus::Stopped,
            ProcessStatus::Running,
            ProcessStatus::Running
        ]
    );
}
