use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::future::Future;
use std::sync::Arc;

use crate::application::IntegrationApply;
use crate::application::{
    Actor, AppError, HandyApplication, LabCleanupApply, LabCleanupRequest,
    LabProcessBindingRequest, LabRestoreApply, LabRestoreRequest,
};
use crate::definitions::DefinitionApplyRequest;
use crate::integration_review::IntegrationRequest;
use crate::ipc::Access;
use crate::lab_isolation::lab_records::LabCreateRequest;
use crate::portable::{
    PortableExportRequest, PortableImportRequest, TargetRef as PortableTargetRef,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request<T> {
    request: T,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Lab {
    lab_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProcessReview {
    lab_id: String,
    resource_id: String,
    expected_session_id: String,
    expected_manifest_revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Service {
    lab_id: String,
    service_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    target: PortableTargetRef,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    scenario: IntegrationRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    request_id: String,
}

fn parse<T: DeserializeOwned>(input: Value) -> Result<T, AppError> {
    serde_json::from_value(input)
        .map_err(|_| AppError::new("INVALID_ARGUMENTS", "Invalid control action input"))
}
fn value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v)
        .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode control result"))
}

async fn restore_preview_result(
    access: &Access,
    generation: &str,
    preview: impl Future<Output = Result<Value, AppError>>,
) -> Result<Value, AppError> {
    let result = preview.await;
    access.require_full_agent_control(generation)?;
    result
}

fn safe_cleanup_review(raw: Value) -> Result<Value, AppError> {
    let fail = || AppError::new("INTERNAL_ERROR", "Could not encode cleanup review");
    let targets = raw
        .get("targets")
        .and_then(Value::as_array)
        .ok_or_else(fail)?;
    let safe_targets = targets.iter().map(|target| {
        let identity = target.get("identity").and_then(Value::as_object).ok_or_else(fail)?;
        Ok(json!({"resourceId":target.get("resourceId").ok_or_else(fail)?,
            "lifetime":target.get("lifetime").ok_or_else(fail)?,
            "kind":identity.get("kind").ok_or_else(fail)?, "name":identity.get("name").ok_or_else(fail)?}))
    }).collect::<Result<Vec<_>, AppError>>()?;
    Ok(json!({"previewId":raw.get("previewId").ok_or_else(fail)?,
        "labId":raw.get("labId").ok_or_else(fail)?,
        "manifestRevision":raw.get("manifestRevision").ok_or_else(fail)?,
        "targets":safe_targets,"retainedResourceIds":raw.get("retainedResourceIds").ok_or_else(fail)?,
        "includesDurableData":raw.get("includesDurableData").ok_or_else(fail)?}))
}

pub fn actions() -> Vec<Value> {
    [
        ("create_lab", "Create a lab", json!({"request":{"name":"Example lab","expectedSessionId":"SESSION_UUID","requestId":"REQUEST_UUID"}})),
        ("inspect_lab", "Inspect lab and recorded manifest", json!({"labId":"default"})),
        ("confirm_process_stopped", "Clear only the reviewed process after independently verifying it stopped", json!({"labId":"LAB_ID","resourceId":"GENERATION_UUID","expectedSessionId":"SESSION_UUID","expectedManifestRevision":1})),
        ("preview_lab_cleanup", "Preview cleanup", json!({"request":{"labId":"LAB_ID","expectedSessionId":"SESSION_UUID","includeDurableData":false}})),
        ("apply_lab_cleanup", "Apply reviewed cleanup", json!({"request":{"labId":"LAB_ID","expectedSessionId":"SESSION_UUID","previewId":"PREVIEW_ID","durableDataConfirmed":false}})),
        ("snapshot_lab", "Return scoped snapshot for client-side save", json!({"labId":"default"})),
        ("preview_lab_restore", "Preview an in-memory snapshot", json!({"request":{"labId":"LAB_ID","expectedSessionId":"SESSION_UUID","snapshot":{"version":1,"sourceLabId":"SOURCE_LAB_ID","definitionRevision":1,"manifestRevision":1,"services":{},"resources":{}},"selectedServiceIds":[]}})),
        ("apply_lab_restore", "Apply reviewed restore", json!({"request":{"labId":"LAB_ID","expectedSessionId":"SESSION_UUID","previewId":"PREVIEW_ID"}})),
        ("get_lab_process_settings", "Read local process settings", json!({"labId":"default","serviceId":"id"})),
        ("configure_lab_process", "Configure scoped process", json!({"request":{"labId":"LAB_ID","serviceId":"SERVICE_ID","expectedSessionId":"SESSION_UUID","expectedManifestRevision":1,"binding":{"worktreeBindingId":"BINDING_ID","dataVariable":"DATA_DIR","ports":[],"dependencyPorts":[]}}})),
        ("preview_portable_import", "Preview an in-memory portable bundle", json!({"request":{"bundleJson":"BUNDLE_JSON_FROM_CLIENT","reuse":[]}})),
        ("apply_portable_import", "Apply a reviewed portable import", json!({"request":{"previewId":"PREVIEW_UUID","expectedSessionId":"SESSION_UUID","expectedConfigRevision":1,"requestId":"REQUEST_UUID"}})),
        ("preview_portable_export", "Preview portable export", json!({"target":{"kind":"recipe","id":"RECIPE_ID"}})),
        ("preview_integration_check", "Preview integration", json!({"scenario":{"purpose":"baseline","labId":"LAB_ID","target":{"kind":"group","id":"RECIPE_ID"},"components":[],"auxiliary":[],"observedHeadroom":{},"datasets":[],"networks":[],"sample":{"gatewayServiceId":"GATEWAY_ID","endpointId":"ENDPOINT_ID","testIdentity":"TEST_IDENTITY","expectedEffect":"EXPECTED_EFFECT","expectedRefusal":403}}})),
        ("apply_integration_check", "Apply reviewed integration", json!({"request":{"previewId":"PREVIEW_UUID","expectedSessionId":"SESSION_UUID","expectedConfigRevision":1,"requestId":"REQUEST_UUID","syntheticBearer":"SYNTHETIC_TOKEN"}})),
        ("get_integration_receipt", "Read integration receipt", json!({"requestId":"id"})),
    ].into_iter().map(|(action, description, input)| {
        let properties = input.as_object().unwrap().iter().map(|(name, value)| {
            let kind = if value.is_object() { "object" } else if value.is_array() { "array" } else if value.is_boolean() { "boolean" } else if value.is_number() { "integer" } else { "string" };
            (name.clone(), json!({"type":kind}))
        }).collect::<serde_json::Map<String, Value>>();
        let required = input.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        json!({"action":action,"description":description,"inputExample":input,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "destructive":matches!(action,"confirm_process_stopped" | "configure_lab_process" | "apply_lab_cleanup" | "apply_lab_restore" | "apply_integration_check")})
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inputs_reject_unknown_fields() {
        assert!(parse::<Lab>(json!({"labId":"default","extra":true})).is_err());
        assert!(parse::<Service>(json!({"labId":"default","serviceId":"x"})).is_ok());
    }
    #[tokio::test]
    async fn in_flight_restore_preview_is_withheld_when_full_control_is_revoked() {
        use crate::ipc::LocalEndpoint;
        use tokio::sync::oneshot;
        use uuid::Uuid;

        let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(profile.clone()).unwrap();
        let endpoint = LocalEndpoint::start(app.clone(), &profile).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        endpoint.set_definition_edits(true).unwrap();
        endpoint.set_full_agent_control(true).unwrap();
        let credential: Value =
            serde_json::from_slice(&std::fs::read(status.connection_file).unwrap()).unwrap();
        let generation = credential["token"].as_str().unwrap();
        let projected = json!({"previewId":"fixture-preview"});
        assert_eq!(
            restore_preview_result(&endpoint.access, generation, async {
                Ok(projected.clone())
            })
            .await
            .unwrap(),
            projected,
        );

        let (started, saw_start) = oneshot::channel();
        let (resume, may_finish) = oneshot::channel();
        let in_flight = restore_preview_result(&endpoint.access, generation, async {
            started.send(()).unwrap();
            may_finish.await.unwrap();
            Ok(projected)
        });
        let revoke = async {
            saw_start.await.unwrap();
            let status = endpoint.set_full_agent_control(false).unwrap();
            assert!(
                status.enabled
                    && status.definition_edits_enabled
                    && !status.full_agent_control_enabled
            );
            resume.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(in_flight, revoke);
        assert_eq!(result.unwrap_err().code, "FULL_AGENT_CONTROL_DISABLED");

        drop(endpoint);
        crate::core_tests::close_profile(app, &profile).await;
    }
    #[test]
    fn cleanup_review_omits_backend_identity_and_owner_token() {
        let raw = json!({"previewId":"p","labId":"l","manifestRevision":1,
            "targets":[{"resourceId":"r","lifetime":"durable","identity":{"kind":"dockerVolume","name":"fixture","backendId":"private","docker":{"ownerToken":"secret"}}}],
            "retainedResourceIds":[],"includesDurableData":true});
        let safe = safe_cleanup_review(raw).unwrap();
        assert_eq!(
            safe["targets"][0],
            json!({"resourceId":"r","lifetime":"durable","kind":"dockerVolume","name":"fixture"})
        );
        assert!(!safe.to_string().contains("secret"));
        assert!(!safe.to_string().contains("backendId"));
    }
    #[test]
    fn action_examples_deserialize_to_documented_inputs() {
        for descriptor in actions() {
            let input = descriptor["inputExample"].clone();
            let valid = match descriptor["action"].as_str().unwrap() {
                "create_lab" => parse::<Request<LabCreateRequest>>(input).is_ok(),
                "inspect_lab" | "snapshot_lab" => parse::<Lab>(input).is_ok(),
                "confirm_process_stopped" => parse::<ProcessReview>(input).is_ok(),
                "preview_lab_cleanup" => parse::<Request<LabCleanupRequest>>(input).is_ok(),
                "apply_lab_cleanup" => parse::<Request<LabCleanupApply>>(input).is_ok(),
                "preview_lab_restore" => parse::<Request<LabRestoreRequest>>(input).is_ok(),
                "apply_lab_restore" => parse::<Request<LabRestoreApply>>(input).is_ok(),
                "get_lab_process_settings" => parse::<Service>(input).is_ok(),
                "configure_lab_process" => {
                    parse::<Request<LabProcessBindingRequest>>(input).is_ok()
                }
                "preview_portable_import" => parse::<Request<PortableImportRequest>>(input).is_ok(),
                "apply_portable_import" => parse::<Request<DefinitionApplyRequest>>(input).is_ok(),
                "preview_portable_export" => parse::<Target>(input).is_ok(),
                "preview_integration_check" => parse::<Scenario>(input).is_ok(),
                "apply_integration_check" => parse::<Request<IntegrationApply>>(input).is_ok(),
                "get_integration_receipt" => parse::<Receipt>(input).is_ok(),
                _ => false,
            };
            assert!(valid, "invalid example for {}", descriptor["action"]);
        }
    }
    #[test]
    fn file_picker_actions_are_not_exposed_as_unrestricted_paths() {
        let list = actions();
        assert!(!list
            .iter()
            .any(|v| v["action"] == "save_lab_snapshot"
                || v["action"] == "preview_portable_import_file"));
    }
}

pub async fn dispatch(
    app: &Arc<HandyApplication>,
    access: &Access,
    generation: &str,
    actor: Actor,
    action: &str,
    input: Value,
    confirmed: bool,
) -> Option<Result<Value, AppError>> {
    if !actions().iter().any(|v| v["action"] == action) {
        return None;
    }
    Some(
        async {
            access.require_full_agent_control(generation)?;
            if matches!(
                action,
                "configure_lab_process"
                    | "confirm_process_stopped"
                    | "apply_lab_cleanup"
                    | "apply_lab_restore"
                    | "apply_integration_check"
            ) && !confirmed
            {
                return Err(AppError::new(
                    "CONTROL_CONFIRMATION_REQUIRED",
                    "Set confirm to true for this destructive action",
                ));
            }
            let mut result = match action {
                "create_lab" => {
                    let a: Request<LabCreateRequest> = parse(input)?;
                    access.with_full_agent_control(generation, || value(app.create_lab(a.request)?))
                }
                "inspect_lab" => {
                    let a: Lab = parse(input)?;
                    value(app.inspect_lab_resources(&a.lab_id)?)
                }
                "confirm_process_stopped" => {
                    let a: ProcessReview = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        app.confirm_process_stopped(
                            &a.lab_id,
                            &a.resource_id,
                            &a.expected_session_id,
                            a.expected_manifest_revision,
                        )?;
                        Ok(json!({"cleared":true}))
                    })
                }
                "preview_lab_cleanup" => {
                    let a: Request<LabCleanupRequest> = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        safe_cleanup_review(value(app.preview_lab_cleanup(a.request)?)?)
                    })
                }
                "apply_lab_cleanup" => {
                    let a: Request<LabCleanupApply> = parse(input)?;
                    value(
                        app.apply_lab_cleanup_with(a.request, |admit| {
                            access.with_full_agent_control(generation, || admit())
                        })
                        .await?,
                    )
                }
                "snapshot_lab" => {
                    let a: Lab = parse(input)?;
                    value(app.snapshot_lab(&a.lab_id)?)
                }
                "preview_lab_restore" => {
                    let a: Request<LabRestoreRequest> = parse(input)?;
                    restore_preview_result(access, generation, async {
                        value(app.preview_lab_restore(a.request).await?)
                    })
                    .await
                }
                "apply_lab_restore" => {
                    let a: Request<LabRestoreApply> = parse(input)?;
                    value(
                        app.apply_lab_restore_with_admission(
                            a.request,
                            |admit| access.with_full_agent_control(generation, || admit()),
                            |commit| access.with_full_agent_control(generation, || commit()),
                        )
                        .await?,
                    )
                }
                "get_lab_process_settings" => {
                    let a: Service = parse(input)?;
                    let (binding, revision) = app.lab_process_settings(&a.lab_id, &a.service_id)?;
                    Ok(json!({"binding":binding,"manifestRevision":revision}))
                }
                "configure_lab_process" => {
                    let a: Request<LabProcessBindingRequest> = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        app.configure_lab_process(a.request)?;
                        Ok(Value::Null)
                    })
                }
                "preview_portable_import" => {
                    let a: Request<PortableImportRequest> = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        value(app.preview_portable_import(a.request, actor)?)
                    })
                }
                "apply_portable_import" => {
                    let a: Request<DefinitionApplyRequest> = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        value(app.apply_portable_import(a.request, actor)?)
                    })
                }
                "preview_portable_export" => {
                    let a: Target = parse(input)?;
                    value(app.export_portable_recipe(PortableExportRequest { target: a.target })?)
                }
                "preview_integration_check" => {
                    let a: Scenario = parse(input)?;
                    access.with_full_agent_control(generation, || {
                        value(app.preview_integration(a.scenario)?)
                    })
                }
                "apply_integration_check" => {
                    let a: Request<IntegrationApply> = parse(input)?;
                    value(
                        app.apply_integration_with(a.request, actor.clone(), |admit| {
                            access.with_full_agent_control(generation, || admit())
                        })
                        .await?,
                    )
                }
                "get_integration_receipt" => {
                    let a: Receipt = parse(input)?;
                    value(app.integration_receipt(&a.request_id)?)
                }
                _ => unreachable!(),
            }?;
            app.runtime.environment.project_agent(&mut result);
            Ok(result)
        }
        .await,
    )
}
