//! Desktop-shaped MCP actions for container settings, image sources, and endpoint approvals.

use crate::application::{
    Actor, AppError, ContainerBinding, ContainerSettingsRequest, HandyApplication,
};
use crate::approved_endpoints::{RemoveApprovedEndpointRequest, SaveApprovedEndpointRequest};
use crate::execution_bindings::build_requests::{
    ImageBuildApplyRequest, ImageBuildApprovalRequest, ImageBuildPreviewRequest,
};
use crate::execution_bindings::image_catalog_app::{
    ImageCatalogRequest, ImageCatalogScope, ImagePreviewRequest, ImageSwitchRequest,
};
use crate::execution_bindings::registry_discovery::{ImageDiscoverRequest, RegistrySourceSave};
use crate::ipc::Access;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<T> {
    request: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryScope {
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    lab_id: String,
    service_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Service {
    service_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingSave {
    service_id: String,
    binding: Value,
    expected_config_revision: u64,
}

const CATALOG_FIELDS: &[&str] = &[
    "labId",
    "serviceId",
    "sourceId",
    "pullRequest",
    "commit",
    "cursor",
    "limit",
];
const PREVIEW_FIELDS: &[&str] = &[
    "labId",
    "serviceId",
    "candidateId",
    "restore",
    "pullRequested",
    "expectedSessionId",
];
const SWITCH_FIELDS: &[&str] = &["previewId", "expectedSessionId", "requestId"];
const DISCOVER_FIELDS: &[&str] = &[
    "labId",
    "serviceId",
    "sourceId",
    "commit",
    "pullRequest",
    "tag",
    "afterTag",
];
const BUILD_PREVIEW_FIELDS: &[&str] = &[
    "labId",
    "serviceId",
    "bindingId",
    "expectedSessionId",
    "recipe",
];
const APPROVAL_FIELDS: &[&str] = &["previewId", "recipeDigest", "expectedSessionId"];
const BUILD_APPLY_FIELDS: &[&str] = &[
    "previewId",
    "recipeDigest",
    "expectedSessionId",
    "requestId",
];

fn invalid() -> AppError {
    AppError::new(
        "INVALID_ARGUMENTS",
        "Use the exact arguments in the action's input example",
    )
}

fn parse<T: DeserializeOwned>(input: Value) -> Result<T, AppError> {
    serde_json::from_value(input).map_err(|_| invalid())
}

fn restrict(input: &Value, keys: &[&str]) -> Result<(), AppError> {
    if input
        .as_object()
        .is_some_and(|object| object.keys().all(|field| keys.contains(&field.as_str())))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn validate_artifact(artifact: &Value) -> Result<(), AppError> {
    let keys: &[&str] = match artifact.get("kind").and_then(Value::as_str) {
        Some("published") => &["kind", "repository", "digest", "platform"],
        Some("local") => &["kind", "imageId", "platform", "exactBuild"],
        _ => return Err(invalid()),
    };
    restrict(artifact, keys)?;
    if let Some(build) = artifact.get("exactBuild").filter(|value| !value.is_null()) {
        restrict(build, &["revision", "recipeDigest"])?;
    }
    Ok(())
}

fn parse_binding(input: Value) -> Result<Option<ContainerBinding>, AppError> {
    if input.is_null() {
        return Ok(None);
    }
    validate_artifact(input.get("artifact").ok_or_else(invalid)?)?;
    if let Some(candidates) = input.get("candidates") {
        for candidate in candidates.as_array().ok_or_else(invalid)? {
            restrict(
                candidate,
                &[
                    "candidateId",
                    "sourceId",
                    "pullRequest",
                    "commit",
                    "tag",
                    "recordedAt",
                    "evidence",
                    "artifact",
                ],
            )?;
            if let Some(artifact) = candidate.get("artifact").filter(|value| !value.is_null()) {
                validate_artifact(artifact)?;
            }
        }
    }
    parse(input).map(Some)
}

fn request<T: DeserializeOwned>(input: Value) -> Result<T, AppError> {
    Ok(parse::<Request<T>>(input)?.request)
}

fn checked_request<T: DeserializeOwned>(input: Value, keys: &[&str]) -> Result<T, AppError> {
    let value: Value = request(input)?;
    restrict(&value, keys)?;
    parse(value)
}

fn encode(result: impl Serialize) -> Result<Value, AppError> {
    serde_json::to_value(result)
        .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode the control result"))
}

fn confirmation(confirmed: bool) -> Result<(), AppError> {
    if confirmed {
        return Ok(());
    }
    Err(AppError::new(
        "CONTROL_CONFIRMATION_REQUIRED",
        "Review the exact target and set confirm: true on this control request",
    ))
}

fn redact_strings(app: &HandyApplication, data: &mut Value) {
    match data {
        Value::String(value) => *value = app.runtime.environment.redact(value),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| redact_strings(app, value)),
        Value::Object(values) => values
            .values_mut()
            .for_each(|value| redact_strings(app, value)),
        _ => {}
    }
}

fn project_settings(data: &mut Value) {
    let Some(settings) = data.get_mut("settings").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(environment) = settings
        .get_mut("environment")
        .and_then(Value::as_array_mut)
    {
        for item in environment.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("value");
        }
    }
    if let Some(secrets) = settings.get_mut("secrets").and_then(Value::as_array_mut) {
        for item in secrets.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("reference");
        }
    }
    if let Some(endpoint) = settings
        .get_mut("localEndpoint")
        .and_then(Value::as_object_mut)
    {
        endpoint.remove("url");
    }
    if let Some(files) = settings.get_mut("files").and_then(Value::as_array_mut) {
        for item in files.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("source");
        }
    }
}

pub(crate) async fn dispatch(
    app: &Arc<HandyApplication>,
    access: &Access,
    generation: &str,
    actor: Actor,
    action: &str,
    input: Value,
    confirmed: bool,
) -> Option<Result<Value, AppError>> {
    // Keep recognition in sync with the advertised allowlist.
    if !ACTION_NAMES.contains(&action) {
        return None;
    }
    let result = match access.require_full_agent_control(generation) {
        Ok(()) => execute(app, access, generation, actor, action, input, confirmed).await,
        Err(error) => Err(error),
    };
    Some(
        result
            .and_then(|mut value| {
                if !requires_confirmation(action) {
                    access.require_full_agent_control(generation)?;
                }
                app.runtime.environment.project_agent(&mut value);
                redact_strings(app, &mut value);
                Ok(value)
            })
            .map_err(|error| {
                AppError::new(&error.code, app.runtime.environment.redact(&error.message))
            }),
    )
}

async fn execute(
    app: &Arc<HandyApplication>,
    access: &Access,
    generation: &str,
    actor: Actor,
    action: &str,
    input: Value,
    confirmed: bool,
) -> Result<Value, AppError> {
    match action {
        "list_image_candidates" => {
            let request: ImageCatalogRequest = checked_request(input, CATALOG_FIELDS)?;
            encode(app.list_images(request)?)
        }
        "refresh_image_candidates" => {
            let request: ImageCatalogRequest = checked_request(input, CATALOG_FIELDS)?;
            encode(app.refresh_images(request).await?)
        }
        "preview_image_version" => {
            let request: ImagePreviewRequest = checked_request(input, PREVIEW_FIELDS)?;
            encode(
                app.preview_image_switch(request, actor.for_full_definition_control())
                    .await?,
            )
        }
        "apply_image_version" => {
            let value = parse::<ImageApplyWire>(input)?;
            restrict(&value.request, SWITCH_FIELDS)?;
            let request: ImageSwitchRequest = parse(value.request)?;
            confirmation(confirmed)?;
            encode(access.with_full_agent_control(generation, || {
                app.admit_image_operation(
                    request,
                    actor.for_full_definition_control(),
                    value.restoring,
                )
            })?)
        }
        "get_desktop_container_binding" => {
            let Service { service_id } = parse(input)?;
            let (binding, config_revision) = app.desktop_container_binding(&service_id)?;
            Ok(json!({"binding": binding, "configRevision": config_revision}))
        }
        "get_container_connectivity" => {
            let Scope { lab_id, service_id } = parse(input)?;
            encode(app.container_connectivity(&lab_id, &service_id)?)
        }
        "get_container_settings" => {
            let Scope { lab_id, service_id } = parse(input)?;
            let mut data = encode(app.container_settings(&lab_id, &service_id)?)?;
            project_settings(&mut data);
            Ok(data)
        }
        "get_container_settings_summary" => {
            let Scope { lab_id, service_id } = parse(input)?;
            encode(app.container_settings_summary(&lab_id, &service_id)?)
        }
        "preview_container_settings" => {
            let request: ContainerSettingsRequest = request(input)?;
            encode(
                app.preview_container_settings_for_actor(
                    request,
                    actor.for_full_definition_control(),
                )
                .await?,
            )
        }
        "save_desktop_container_binding" => {
            let BindingSave {
                service_id,
                binding,
                expected_config_revision,
            } = parse(input)?;
            confirmation(confirmed)?;
            let binding = parse_binding(binding)?;
            let (_, current_revision) = app.desktop_container_binding(&service_id)?;
            if current_revision != expected_config_revision {
                return Err(AppError::new(
                    "CONFIG_CONFLICT",
                    "Read the current container binding revision and review the change again",
                ));
            }
            let prepared = app
                .prepare_container_binding(&service_id, binding, expected_config_revision)
                .await?;
            access
                .with_full_agent_control(generation, || app.commit_container_binding(prepared))?;
            Ok(Value::Null)
        }
        "list_approved_endpoints" => {
            let _: Empty = parse(input)?;
            encode(app.endpoint_views(false))
        }
        "save_approved_endpoint" => {
            let request: SaveApprovedEndpointRequest = request(input)?;
            confirmation(confirmed)?;
            let mut view = access
                .with_full_agent_control(generation, || app.save_approved_endpoint(request))?;
            view.path = None;
            encode(view)
        }
        "remove_approved_endpoint" => {
            let request: RemoveApprovedEndpointRequest = request(input)?;
            confirmation(confirmed)?;
            access.with_full_agent_control(generation, || app.remove_approved_endpoint(request))?;
            Ok(Value::Null)
        }
        "observe_approved_endpoint" => {
            let Endpoint { id } = parse(input)?;
            encode(app.observe_approved_endpoint(&id).await?)
        }
        "list_image_registry_sources" => {
            let RegistryScope {
                scope: Scope { lab_id, service_id },
            } = parse(input)?;
            encode(app.list_image_registry_sources(ImageCatalogScope { lab_id, service_id })?)
        }
        "save_image_registry_source" => {
            let value: Value = request(input)?;
            if let Some(scope) = value.get("scope") {
                restrict(scope, &["labId", "serviceId"])?;
            }
            let request: RegistrySourceSave = parse(value)?;
            confirmation(confirmed)?;
            access
                .with_full_agent_control(generation, || app.save_image_registry_source(request))?;
            Ok(Value::Null)
        }
        "discover_image_candidates" => {
            let request: ImageDiscoverRequest = checked_request(input, DISCOVER_FIELDS)?;
            encode(app.discover_images(request).await?)
        }
        "preview_local_image_build" => {
            let request: ImageBuildPreviewRequest = checked_request(input, BUILD_PREVIEW_FIELDS)?;
            let review = app.preview_image_build(request).await?;
            let names = review.recipe.arguments.keys().collect::<Vec<_>>();
            let mut value = encode(&review)?;
            if let Some(recipe) = value.get_mut("recipe").and_then(Value::as_object_mut) {
                recipe.remove("arguments");
                recipe.remove("credentialRefs");
                recipe.insert("argumentKeys".into(), encode(names)?);
            }
            Ok(value)
        }
        "approve_local_image_build" => {
            let request: ImageBuildApprovalRequest = checked_request(input, APPROVAL_FIELDS)?;
            confirmation(confirmed)?;
            access.with_full_agent_control(generation, || app.approve_image_build(request))?;
            Ok(Value::Null)
        }
        "apply_local_image_build" => {
            let request: ImageBuildApplyRequest = checked_request(input, BUILD_APPLY_FIELDS)?;
            confirmation(confirmed)?;
            encode(
                access.with_full_agent_control(generation, || {
                    app.admit_image_build(request, actor)
                })?,
            )
        }
        _ => Err(invalid()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageApplyWire {
    request: Value,
    restoring: bool,
}

const ACTION_NAMES: &[&str] = &[
    "list_image_candidates",
    "refresh_image_candidates",
    "preview_image_version",
    "apply_image_version",
    "get_desktop_container_binding",
    "get_container_connectivity",
    "get_container_settings",
    "get_container_settings_summary",
    "preview_container_settings",
    "save_desktop_container_binding",
    "list_approved_endpoints",
    "save_approved_endpoint",
    "remove_approved_endpoint",
    "observe_approved_endpoint",
    "list_image_registry_sources",
    "save_image_registry_source",
    "discover_image_candidates",
    "preview_local_image_build",
    "approve_local_image_build",
    "apply_local_image_build",
];

fn requires_confirmation(action: &str) -> bool {
    matches!(
        action,
        "apply_image_version"
            | "save_desktop_container_binding"
            | "save_approved_endpoint"
            | "remove_approved_endpoint"
            | "save_image_registry_source"
            | "approve_local_image_build"
            | "apply_local_image_build"
    )
}

pub(crate) fn actions() -> Vec<Value> {
    let scope = json!({"labId": "default", "serviceId": "<service-id>"});
    let service = json!({"serviceId":"<service-id>"});
    let preview = "<preview-id>";
    let session = "<session-id>";
    let request_id = "<request-uuid>";
    let revision = 7;
    let digest = format!("sha256:{}", "a".repeat(64));
    let catalog = [
        ("list_image_candidates", "List exact candidates for a service in one lab.", json!({"request":scope})),
        ("refresh_image_candidates", "Inspect the opted-in local image cache for the service.", json!({"request":scope})),
        ("preview_image_version", "Review switch or restore for a sole active owner; set restore to true for the previous image.", json!({"request":{"labId":"default","serviceId":"<service-id>","candidateId":"<candidate-id>","pullRequested":false,"expectedSessionId":session}})),
        ("apply_image_version", "Apply a reviewed exact switch or restore. Set the outer confirm flag; restoring must match the preview.", json!({"request":{"previewId":preview,"expectedSessionId":session,"requestId":request_id},"restoring":false})),
        ("get_desktop_container_binding", "Read the service's saved local Docker binding and configuration revision.", service),
        ("get_container_connectivity", "Read the service's lab bridge attachment and peers.", scope.clone()),
        ("get_container_settings", "Read scoped settings and volume choices. Private values, references and file sources are omitted.", scope.clone()),
        ("get_container_settings_summary", "Read settings revision, counts and loopback gateway ports.", scope.clone()),
        ("preview_container_settings", "Review scoped container inputs or exact image access; apply the returned preview through apply_definition.", json!({"request":{"labId":"default","serviceId":"<service-id>","expectedConfigRevision":revision,"settings":{"gateway":{"containerPort":8080,"hostPort":0},"files":[],"environment":[],"secrets":[]},"approveRestore":false}})),
        ("save_desktop_container_binding", "Save the complete exact local Docker binding. Set outer confirm; an explicit null clears it and its registry sources.", json!({"serviceId":"<service-id>","expectedConfigRevision":revision,"binding":{"dockerExecutable":"/usr/bin/docker","dockerConfig":"/home/example/.docker","dockerContext":"default","artifact":{"kind":"local","imageId":digest,"platform":"linux/amd64"},"connectivity":{"labId":"default","alias":"api","peers":[]},"listLocalImages":false}})),
        ("list_approved_endpoints", "List approved endpoint IDs and schemes without private URL paths.", json!({})),
        ("save_approved_endpoint", "Create an endpoint approval, or update the exact existing id. Set outer confirm. Endpoints are observed without user credentials.", json!({"request":{"endpoint":{"name":"Health","scheme":"http","host":"127.0.0.1","port":8080,"path":"/health"},"expectedConfigRevision":revision}})),
        ("remove_approved_endpoint", "Remove the exact existing endpoint approval at this revision. Set outer confirm.", json!({"request":{"id":"<endpoint-id>","expectedConfigRevision":revision}})),
        ("observe_approved_endpoint", "Probe an already approved endpoint without authentication or body access.", json!({"id":"<endpoint-id>"})),
        ("list_image_registry_sources", "List configured sources for one scoped service.", json!({"scope":scope})),
        ("save_image_registry_source", "Save the exact registry and transport executable. Set outer confirm.", json!({"request":{"scope":scope,"source":{"id":"published","repository":"registry.example.com/team/api","platform":"linux/amd64","curlExecutable":"/usr/bin/curl"},"expectedConfigRevision":revision}})),
        ("discover_image_candidates", "Query a configured registry source for the exact revision, tag, or PR filter.", json!({"request":{"labId":"default","serviceId":"<service-id>","sourceId":"published","commit":"<40-character-sha>"}})),
        ("preview_local_image_build", "Review a bounded no-network build from an approved Git binding. Return only the build argument names.", json!({"request":{"labId":"default","serviceId":"<service-id>","bindingId":"<binding-id>","expectedSessionId":session,"recipe":{"commit":"<40-character-sha>","context":".","dockerfile":"Dockerfile","platform":"linux/amd64","network":"none","memoryBytes":536870912,"cpuCount":1,"useCache":false}}})),
        ("approve_local_image_build", "Authorize the exact reviewed build recipe without starting it. Set outer confirm.", json!({"request":{"previewId":preview,"recipeDigest":"<review-digest>","expectedSessionId":session}})),
        ("apply_local_image_build", "Submit the previously approved exact recipe with an idempotency UUID. Set outer confirm.", json!({"request":{"previewId":preview,"recipeDigest":"<review-digest>","expectedSessionId":session,"requestId":request_id}})),
    ];
    catalog.into_iter().map(|(action, description, input)| {
        json!({"action":action,"description":description,"inputExample":input,"destructive":requires_confirmation(action)})
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::LocalEndpoint;

    struct Profile(std::path::PathBuf);

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn guarded_endpoint_edits_and_strict_container_actions() {
        let profile =
            Profile(std::env::temp_dir().join(format!("handy-agent-{}", uuid::Uuid::new_v4())));
        let app = HandyApplication::open(profile.0.clone()).unwrap();
        let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        let descriptor: Value =
            serde_json::from_slice(&std::fs::read(status.connection_file).unwrap()).unwrap();
        let token = descriptor["token"].as_str().unwrap();
        let run = |action, input, confirmed| {
            dispatch(
                &app,
                &endpoint.access,
                token,
                Actor::agent(),
                action,
                input,
                confirmed,
            )
        };
        let args = json!({"request":{"endpoint":{"name":"Synthetic endpoint","scheme":"http",
            "host":"127.0.0.1","port":45432,"path":"/private-path"},
            "expectedConfigRevision":1}});
        endpoint.set_definition_edits(true).unwrap();
        assert_eq!(
            run("save_approved_endpoint", args.clone(), true)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "FULL_AGENT_CONTROL_DISABLED"
        );
        endpoint.set_full_agent_control(true).unwrap();
        assert_eq!(
            run("save_approved_endpoint", args.clone(), false)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "CONTROL_CONFIRMATION_REQUIRED"
        );
        let saved = run("save_approved_endpoint", args, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved["name"], "Synthetic endpoint");
        assert!(saved.get("path").is_none());
        let saved_id = saved["id"].as_str().unwrap();
        assert_eq!(
            run("list_approved_endpoints", json!({}), false)
                .await
                .unwrap()
                .unwrap(),
            json!([saved])
        );
        assert_eq!(
            run(
                "discover_image_candidates",
                json!({"request":{"labId":"default","serviceId":"s",
                "sourceId":"registry","commit":"placeholder","unexpected":true}}),
                false
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "INVALID_ARGUMENTS"
        );
        assert_eq!(
            run(
                "save_desktop_container_binding",
                json!({"serviceId":"missing","expectedConfigRevision":2}),
                true
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "INVALID_ARGUMENTS",
            "an omitted binding must never be interpreted as an explicit clear"
        );
        let remove = json!({"request":{"id":saved_id,"expectedConfigRevision":2}});
        assert_eq!(
            run("remove_approved_endpoint", remove.clone(), false)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "CONTROL_CONFIRMATION_REQUIRED"
        );
        assert!(run("remove_approved_endpoint", remove, true)
            .await
            .unwrap()
            .unwrap()
            .is_null());
        assert_eq!(
            run("list_approved_endpoints", json!({}), false)
                .await
                .unwrap()
                .unwrap(),
            json!([])
        );
        endpoint.set_full_agent_control(false).unwrap();
        assert_eq!(
            run("list_approved_endpoints", json!({}), false)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "FULL_AGENT_CONTROL_DISABLED"
        );
        assert!(run("quit_handy", json!({}), false).await.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_engine_binding_and_agent_preview_share_the_desktop_models() {
        let fixture = crate::core_tests::Fixture::new();
        let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        let descriptor: Value =
            serde_json::from_slice(&std::fs::read(status.connection_file).unwrap()).unwrap();
        let token = descriptor["token"].as_str().unwrap();
        endpoint.set_full_agent_control(true).unwrap();
        let run = |action, input, confirmed| {
            dispatch(
                &fixture.app,
                &endpoint.access,
                token,
                Actor::agent(),
                action,
                input,
                confirmed,
            )
        };
        let docker_config = fixture.directory.join("fake-agent-docker-config");
        std::fs::create_dir(&docker_config).unwrap();
        std::fs::write(docker_config.join("mode"), "mixed_lab").unwrap();
        let executable = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/execution_bindings/docker_lifecycle_fixture.py");
        assert!(run(
            "save_desktop_container_binding",
            json!({
                "serviceId":"db", "expectedConfigRevision":fixture.app.snapshot().config_revision,
                "binding":{"dockerExecutable":executable, "dockerConfig":docker_config,
                    "dockerContext":"fixture", "artifact":{"kind":"local",
                    "imageId":format!("sha256:{}", "1".repeat(64)), "platform":"linux/amd64"}}
            }),
            true
        )
        .await
        .unwrap()
        .unwrap()
        .is_null());
        let saved = run(
            "get_desktop_container_binding",
            json!({"serviceId":"db"}),
            false,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(saved["binding"]["dockerContext"], "fixture");
        let preview = run("preview_container_settings", json!({"request":{
            "labId":"default","serviceId":"db","expectedConfigRevision":saved["configRevision"],
            "settings":{"environment":[{"name":"APP_LABEL","value":"fixture-private-inline-value"}]}
        }}), false).await.unwrap().unwrap();
        assert!(!preview.to_string().contains("fixture-private-inline-value"));
        let request = crate::definitions::DefinitionApplyRequest {
            preview_id: preview["previewId"].as_str().unwrap().to_owned(),
            expected_session_id: preview["sessionId"].as_str().unwrap().to_owned(),
            expected_config_revision: preview["configRevision"].as_u64().unwrap(),
            request_id: uuid::Uuid::new_v4().to_string(),
        };
        assert_eq!(
            fixture
                .app
                .apply_definition(request.clone(), Actor::agent())
                .unwrap_err()
                .code,
            "PREVIEW_EXPIRED",
            "normal agent mode cannot apply a full-control preview"
        );
        endpoint
            .access
            .with_full_agent_control(token, || {
                fixture
                    .app
                    .apply_definition(request, Actor::agent().for_full_definition_control())
            })
            .unwrap();
        let configured = run(
            "get_container_settings",
            json!({"labId":"default","serviceId":"db"}),
            false,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            configured["settings"]["environment"],
            json!([{"name":"APP_LABEL"}])
        );
        drop(endpoint);
        fixture.close().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_control_image_preview_requires_confirmed_full_control_apply() {
        let fixture = crate::core_tests::Fixture::new();
        let docker_config = fixture.directory.join("fake-agent-docker-config");
        std::fs::create_dir(&docker_config).unwrap();
        std::fs::write(docker_config.join("mode"), "mixed_lab").unwrap();
        let executable = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/execution_bindings/docker_lifecycle_fixture.py");
        let binding = parse_binding(json!({
            "dockerExecutable":executable, "dockerConfig":docker_config,
            "dockerContext":"fixture", "artifact":{"kind":"local",
            "imageId":format!("sha256:{}", "1".repeat(64)), "platform":"linux/amd64"},
            "candidates":[{"candidateId":"next","sourceId":"fixture","recordedAt":1,
            "evidence":"inspectedLocalImage","artifact":{"kind":"local",
            "imageId":format!("sha256:{}", "2".repeat(64)), "platform":"linux/amd64"}}]
        }))
        .unwrap();
        fixture
            .app
            .save_container_binding("db", binding, fixture.app.snapshot().config_revision)
            .await
            .unwrap();
        let endpoint = LocalEndpoint::start(fixture.app.clone(), &fixture.directory).unwrap();
        let status = endpoint.set_enabled(true).unwrap();
        let descriptor: Value =
            serde_json::from_slice(&std::fs::read(status.connection_file).unwrap()).unwrap();
        let token = descriptor["token"].as_str().unwrap();
        endpoint.set_full_agent_control(true).unwrap();
        let run = |action, input, confirmed| {
            dispatch(
                &fixture.app,
                &endpoint.access,
                token,
                Actor::agent(),
                action,
                input,
                confirmed,
            )
        };
        let session = &fixture.app.changes.session_id;
        let receipt = fixture
            .app
            .submit(
                crate::application::OperationRequest {
                    request_id: uuid::Uuid::new_v4().to_string(),
                    expected_session_id: session.clone(),
                    action: crate::application::Action::Start,
                    target: Some(crate::model::TargetRef {
                        kind: crate::model::TargetKind::Command,
                        id: "db".into(),
                    }),
                    activation_id: None,
                },
                Actor::desktop(),
            )
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let operation = fixture.app.operation(&receipt.id).unwrap();
                if !matches!(operation.state.as_str(), "queued" | "running") {
                    assert_eq!(operation.state, "succeeded", "{:?}", operation.results);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let preview = run(
            "preview_image_version",
            json!({"request":{
                "labId":"default","serviceId":"db","candidateId":"next","expectedSessionId":session
            }}),
            false,
        )
        .await
        .unwrap()
        .unwrap();
        let request = ImageSwitchRequest {
            preview_id: preview["previewId"].as_str().unwrap().to_owned(),
            expected_session_id: session.clone(),
            request_id: uuid::Uuid::new_v4().to_string(),
        };
        let apply = json!({"request":{"previewId":request.preview_id,"requestId":request.request_id,
            "expectedSessionId":session},"restoring":false});
        assert_eq!(
            run("apply_image_version", apply.clone(), false)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "CONTROL_CONFIRMATION_REQUIRED"
        );
        endpoint.set_full_agent_control(false).unwrap();
        let ordinary = endpoint.access.with_authorized(token, || {
            fixture
                .app
                .admit_image_operation(request, Actor::agent(), false)
        });
        assert_eq!(ordinary.unwrap_err().code, "IMAGE_PREVIEW_CHANGED");
        endpoint.set_full_agent_control(true).unwrap();
        let confirmed = run("apply_image_version", apply, true).await;
        drop(endpoint);
        fixture.close().await;
        let confirmed = confirmed.unwrap().unwrap();
        assert_eq!(confirmed["action"], "switch");
        assert_eq!(confirmed["labId"], "default");
    }

    #[test]
    fn settings_projection_withholds_private_input_contents() {
        let mut output = json!({"settings":{
            "gateway":{"hostPort":19081},
            "environment":[{"name":"EXAMPLE","value":"never expose inline value"}],
            "secrets":[{"name":"SECRET","reference":"never expose reference","target":"/run/approved"}],
            "files":[{"source":"/private/local-fixture","target":"/etc/fixture"}],
            "localEndpoint":{"url":"http://private.example.test","region":"local"}
        }});
        project_settings(&mut output);
        assert_eq!(
            output,
            json!({"settings":{
                "gateway":{"hostPort":19081},
                "environment":[{"name":"EXAMPLE"}],
                "secrets":[{"name":"SECRET","target":"/run/approved"}],
                "files":[{"target":"/etc/fixture"}],
                "localEndpoint":{"region":"local"}
            }})
        );
    }

    #[test]
    fn every_supported_action_has_one_discoverable_example() {
        let mut names: Vec<_> = actions()
            .into_iter()
            .map(|action| action["action"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        let mut supported = ACTION_NAMES.to_vec();
        supported.sort();
        assert_eq!(names, supported);
    }
}
