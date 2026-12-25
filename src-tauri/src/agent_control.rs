//! Explicit, permission-gated desktop operations exposed to local automation.
use crate::application::{
    Action, Actor, AppError, DesktopLogHistoryRequest, HandyApplication, LogRequest,
    OperationRequest,
};
use crate::instance::DEFAULT_LAB_ID;
use crate::ipc::Access;
use crate::model::TargetRef;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[cfg(test)]
#[path = "agent_control_stop_target_test.rs"]
mod stop_target_tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    action: String,
    input: Value,
    #[serde(default)]
    confirm: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lab {
    lab_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Logs {
    lab_id: Option<String>,
    request: LogRequest,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct History {
    lab_id: Option<String>,
    request: DesktopLogHistoryRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    external_revision: Option<u64>,
    target: TargetRef,
    request_id: String,
    expected_session_id: String,
    lab_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stop {
    activation_id: String,
    request_id: String,
    expected_session_id: String,
    lab_id: Option<String>,
}
fn parse<T: DeserializeOwned>(input: Value) -> Result<T, AppError> {
    serde_json::from_value(input)
        .map_err(|_| AppError::new("INVALID_ARGUMENTS", "Invalid control action input"))
}
fn encode<T: serde::Serialize>(value: T) -> Result<Value, AppError> {
    serde_json::to_value(value)
        .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode control result"))
}
fn descriptor(action: &str, description: &str, input: Value, destructive: bool) -> Value {
    let mut schema = match action {
        "get_snapshot" | "clear_logs" => {
            json!({"type":"object","properties":{"labId":{"type":"string"}},"additionalProperties":false})
        }
        "read_logs" | "read_log_history" => {
            json!({"type":"object","properties":{"labId":{"type":"string"},"request":{"type":"object"}},"required":["request"],"additionalProperties":false})
        }
        "get_operation" => {
            json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false})
        }
        "start_target" | "stop_target" => {
            json!({"type":"object","properties":{"labId":{"type":"string"},"target":{"type":"object","properties":{"kind":{"enum":["project","group","command"]},"id":{"type":"string"}},"required":["kind","id"],"additionalProperties":false},"requestId":{"type":"string","format":"uuid"},"expectedSessionId":{"type":"string","format":"uuid"}},"required":["target","requestId","expectedSessionId"],"additionalProperties":false})
        }
        "stop_activation" => {
            json!({"type":"object","properties":{"labId":{"type":"string"},"activationId":{"type":"string"},"requestId":{"type":"string","format":"uuid"},"expectedSessionId":{"type":"string","format":"uuid"}},"required":["activationId","requestId","expectedSessionId"],"additionalProperties":false})
        }
        _ => unreachable!(),
    };
    if action == "stop_target" {
        schema["properties"]["externalRevision"] = json!({"type":"integer","minimum":0});
    }
    json!({"action":action,"description":description,"inputExample":input,"inputSchema":schema,"destructive":destructive})
}
fn core_actions() -> Vec<Value> {
    vec![
        descriptor(
            "get_snapshot",
            "Read the selected lab's sanitized desktop snapshot",
            json!({"labId":"default"}),
            false,
        ),
        descriptor(
            "read_logs",
            "Read a bounded forward log page",
            json!({"labId":"default","request":{}}),
            false,
        ),
        descriptor(
            "read_log_history",
            "Read a bounded reverse desktop log page",
            json!({"labId":"default","request":{}}),
            false,
        ),
        descriptor(
            "get_operation",
            "Read a receipt by exact ID",
            json!({"id":"OPERATION_ID"}),
            false,
        ),
        descriptor(
            "start_target",
            "Admit a start with an exact request and session ID",
            json!({"labId":"default","target":{"kind":"command","id":"SERVICE_ID"},"requestId":"REQUEST_UUID","expectedSessionId":"SESSION_ID"}),
            false,
        ),
        descriptor(
            "stop_target",
            "Release the desktop activation for an exact target. For a reviewed external stop in Default only, provide one command and externalRevision matching configRevision",
            json!({"labId":"default","target":{"kind":"command","id":"SERVICE_ID"},"requestId":"REQUEST_UUID","expectedSessionId":"SESSION_ID"}),
            true,
        ),
        descriptor(
            "stop_activation",
            "Release an exact activation",
            json!({"labId":"default","activationId":"ACTIVATION_ID","requestId":"REQUEST_UUID","expectedSessionId":"SESSION_ID"}),
            true,
        ),
        descriptor(
            "clear_logs",
            "Clear retained logs for the selected lab",
            json!({"labId":"default"}),
            true,
        ),
    ]
}

pub async fn invoke(
    app: &Arc<HandyApplication>,
    access: &Access,
    generation: &str,
    actor: Actor,
    arguments: Value,
) -> Result<Value, AppError> {
    let envelope: Envelope = parse(arguments)?;
    if !envelope.input.is_object() {
        return Err(AppError::new(
            "INVALID_ARGUMENTS",
            "input must be an object",
        ));
    }
    access.require_full_agent_control(generation)?;
    let mut descriptors = core_actions();
    descriptors.extend(crate::agent_control_definitions::actions());
    descriptors.extend(crate::agent_control_docker::actions());
    descriptors.extend(crate::agent_control_lab::actions());
    descriptors.push(crate::agent_control_quit::action());
    if envelope.action == "list" {
        if !envelope.input.as_object().unwrap().is_empty() || envelope.confirm {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "list takes an empty input",
            ));
        }
        return Ok(json!({"sessionId":app.changes.session_id,"data":{"actions":descriptors}}));
    }
    let desc = descriptors
        .iter()
        .find(|d| d["action"] == envelope.action)
        .ok_or_else(|| AppError::new("ACTION_NOT_FOUND", "Unknown control action"))?;
    if desc["destructive"] == true && !envelope.confirm {
        return Err(AppError::new(
            "CONTROL_CONFIRMATION_REQUIRED",
            "Set confirm to true for this destructive action",
        ));
    }
    if envelope.action == "quit_handy" {
        return finish(
            app,
            crate::agent_control_quit::dispatch(
                access,
                generation,
                envelope.input,
                envelope.confirm,
            )?,
        );
    }
    if crate::agent_control_definitions::handles(&envelope.action) {
        let data = access.with_full_agent_control(generation, || {
            crate::agent_control_definitions::dispatch(app, &envelope.action, envelope.input, actor)
                .expect("registered action")
        })?;
        return finish(app, data);
    }
    if envelope.action == "preview_binding_switch" {
        let data =
            crate::agent_control_definitions::preview_binding_switch(app, envelope.input).await?;
        access.require_full_agent_control(generation)?;
        return finish(app, data);
    }
    if let Some(result) = crate::agent_control_docker::dispatch(
        app,
        access,
        generation,
        actor.clone(),
        &envelope.action,
        envelope.input.clone(),
        envelope.confirm,
    )
    .await
    {
        return finish(app, result?);
    }
    if let Some(result) = crate::agent_control_lab::dispatch(
        app,
        access,
        generation,
        actor.clone(),
        &envelope.action,
        envelope.input.clone(),
        envelope.confirm,
    )
    .await
    {
        return finish(app, result?);
    }
    let lab = |lab: Option<String>| lab.unwrap_or_else(|| DEFAULT_LAB_ID.to_owned());
    let project_operation = matches!(
        envelope.action.as_str(),
        "start_target" | "stop_target" | "stop_activation"
    );
    let mut data = match envelope.action.as_str() {
        "get_snapshot" => {
            let a: Lab = parse(envelope.input)?;
            let (mut snapshot, _) = app.compact_desktop_snapshot_for_lab(&lab(a.lab_id))?;
            snapshot.reuse_facts.clear();
            let mut value = encode(snapshot)?;
            app.runtime.environment.project_agent(&mut value);
            value["labs"] = encode(app.list_labs()?)?;
            value["desktopExecutionsWithheld"] = json!(true);
            value
        }
        "read_logs" => {
            let a: Logs = parse(envelope.input)?;
            encode(app.logs_for_lab(&lab(a.lab_id), a.request)?)?
        }
        "read_log_history" => {
            let a: History = parse(envelope.input)?;
            encode(app.desktop_log_history(&lab(a.lab_id), a.request)?)?
        }
        "get_operation" => {
            let a: Id = parse(envelope.input)?;
            let mut value = encode(app.operation(&a.id)?)?;
            app.runtime.environment.project_agent(&mut value);
            value
        }
        "start_target" => {
            let a: Start = parse(envelope.input)?;
            if a.external_revision.is_some() {
                return Err(AppError::new(
                    "INVALID_ARGUMENTS",
                    "External review applies only to stop_target",
                ));
            }
            access.with_full_agent_control(generation, || {
                encode(app.submit_in_lab(
                    OperationRequest {
                        request_id: a.request_id,
                        expected_session_id: a.expected_session_id,
                        action: Action::Start,
                        target: Some(a.target),
                        activation_id: None,
                    },
                    actor,
                    &lab(a.lab_id),
                )?)
            })?
        }
        "stop_target" => {
            let a: Start = parse(envelope.input)?;
            access.with_full_agent_control(generation, || {
                let request = OperationRequest {
                    request_id: a.request_id,
                    expected_session_id: a.expected_session_id,
                    action: Action::Stop,
                    target: Some(a.target),
                    activation_id: None,
                };
                let lab_id = lab(a.lab_id);
                let operation = match a.external_revision {
                    Some(revision) => {
                        app.submit_external_stop(request, actor, &lab_id, revision)?
                    }
                    None => app.submit_desktop_target_for_agent(request, actor, &lab_id)?,
                };
                encode(vec![operation])
            })?
        }
        "stop_activation" => {
            let a: Stop = parse(envelope.input)?;
            access.with_full_agent_control(generation, || {
                encode(app.submit_in_lab(
                    OperationRequest {
                        request_id: a.request_id,
                        expected_session_id: a.expected_session_id,
                        action: Action::Stop,
                        target: None,
                        activation_id: Some(a.activation_id),
                    },
                    actor,
                    &lab(a.lab_id),
                )?)
            })?
        }
        "clear_logs" => {
            let a: Lab = parse(envelope.input)?;
            access.with_full_agent_control(generation, || {
                encode(app.clear_logs_for_lab(&lab(a.lab_id))?)
            })?
        }
        _ => unreachable!(),
    };
    if project_operation {
        app.runtime.environment.project_agent(&mut data);
    }
    finish(app, data)
}

fn finish(app: &HandyApplication, mut data: Value) -> Result<Value, AppError> {
    fn redact(
        app: &HandyApplication,
        value: &mut Value,
        key: Option<&str>,
    ) -> Result<(), AppError> {
        match value {
            Value::String(text) => {
                let safe = app.runtime.environment.redact(text);
                if safe != *text && key.is_some_and(|key| key == "id" || key.ends_with("Id")) {
                    return Err(AppError::new(
                        "UNSAFE_IDENTIFIER",
                        "A routing identifier cannot be exposed to automation",
                    ));
                }
                *text = safe;
            }
            Value::Array(items) => {
                for item in items {
                    redact(app, item, key)?;
                }
            }
            Value::Object(items) => {
                for (key, value) in items {
                    redact(app, value, Some(key))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    redact(app, &mut data, None)?;
    Ok(json!({"sessionId":app.changes.session_id,"data":data}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn envelope_requires_explicit_object_and_rejects_unknown_keys() {
        assert!(parse::<Envelope>(json!({"action":"list","input":{},"extra":true})).is_err());
        assert!(parse::<Envelope>(json!({"action":"list","input":{}})).is_ok());
    }
}

#[cfg(test)]
mod real_mcp_tests {
    use super::*;
    use crate::ipc::{connect, LocalEndpoint};
    use rmcp::{model::CallToolRequestParams, ServiceExt};
    use uuid::Uuid;

    #[tokio::test]
    async fn full_control_requires_owner_gate_confirmation_and_live_token() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let endpoint = LocalEndpoint::start(app.clone(), &directory).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        let client = ()
            .serve(
                connect(std::path::Path::new(&status.connection_file))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        let request = |value: Value| {
            CallToolRequestParams::new("handy_control")
                .with_arguments(value.as_object().unwrap().clone())
        };
        let denied = client
            .call_tool(request(json!({"action":"list","input":{}})))
            .await
            .unwrap();
        assert_eq!(
            denied.structured_content.unwrap()["error"]["code"],
            "FULL_AGENT_CONTROL_DISABLED"
        );
        endpoint.set_full_agent_control(true).unwrap();
        let list = client
            .call_tool(request(json!({"action":"list","input":{}})))
            .await
            .unwrap();
        assert!(list.structured_content.unwrap()["data"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["action"] == "clear_logs"));
        let unconfirmed = client
            .call_tool(request(
                json!({"action":"clear_logs","input":{"labId":"default"}}),
            ))
            .await
            .unwrap();
        assert_eq!(
            unconfirmed.structured_content.unwrap()["error"]["code"],
            "CONTROL_CONFIRMATION_REQUIRED"
        );
        let confirmed = client
            .call_tool(request(
                json!({"action":"clear_logs","input":{"labId":"default"},"confirm":true}),
            ))
            .await
            .unwrap();
        assert!(confirmed.structured_content.unwrap()["data"].is_u64());
        let unknown = client
            .call_tool(request(
                json!({"action":"set_full_agent_control","input":{"enabled":true}}),
            ))
            .await
            .unwrap();
        assert_eq!(
            unknown.structured_content.unwrap()["error"]["code"],
            "ACTION_NOT_FOUND"
        );
        endpoint.set_full_agent_control(false).unwrap();
        let revoked = client
            .call_tool(request(
                json!({"action":"clear_logs","input":{"labId":"default"},"confirm":true}),
            ))
            .await
            .unwrap();
        assert_eq!(
            revoked.structured_content.unwrap()["error"]["code"],
            "FULL_AGENT_CONTROL_DISABLED"
        );
        client.cancel().await.unwrap();
        drop(endpoint);
        crate::core_tests::close_profile(app, &directory).await;
    }
}
