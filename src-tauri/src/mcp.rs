use crate::model::TargetRef;
#[path = "automation.rs"]
mod automation;

use crate::application::{
    Actor, AppError, HandyApplication, LabRestoreApply, LabRestoreRequest, LogRequest,
    OperationRequest,
};
use crate::bindings::BindingOperationRequest;
use crate::definitions::{DefinitionApplyRequest, DefinitionChange, DefinitionKind};
use crate::execution_bindings::build_requests::ImageBuildPreviewRequest;
use crate::execution_bindings::image_catalog_app::{
    ImageCatalogRequest, ImagePreviewRequest, ImageSwitchRequest,
};
use crate::execution_bindings::registry_discovery::ImageDiscoverRequest;
use crate::instance::DEFAULT_LAB_ID;
use crate::lab_isolation::lab_records::LabCreateRequest;
use crate::portable::{PortableExportRequest, PortableImportRequest};
use crate::resource_policy::{ResourceApplyRequest, ResourcePreviewRequest};
use rmcp::{
    model::*,
    service::{RequestContext, RoleServer},
    ErrorData, ServerHandler,
};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::sync::Arc;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LabArgs {
    lab_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LabInspectionArgs {
    lab_id: Option<String>,
    #[serde(default)]
    resources: bool,
}

const FRAME_BUDGET: usize = 16 * 1024 * 1024 - 4096;

#[derive(Default)]
struct WireSize(usize);

impl Write for WireSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct HandyMcp {
    pub app: Arc<HandyApplication>,
    pub actor: Actor,
    pub access: crate::ipc::Access,
    pub generation: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DefinitionInspect {
    kind: DefinitionKind,
    id: String,
}

fn typed_input<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, AppError> {
    serde_json::from_value(arguments)
        .map_err(|_| AppError::new("INVALID_ARGUMENTS", "Provide a valid tool argument object"))
}

fn image_input<T: serde::de::DeserializeOwned>(
    arguments: Value,
    fields: &[&str],
) -> Result<T, AppError> {
    if arguments
        .as_object()
        .is_some_and(|object| object.keys().any(|field| !fields.contains(&field.as_str())))
    {
        return Err(AppError::new(
            "INVALID_ARGUMENTS",
            "Unsupported image argument",
        ));
    }
    typed_input(arguments)
}

fn typed_result<T: serde::Serialize>(result: T) -> Result<Value, AppError> {
    serde_json::to_value(result)
        .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode the tool result"))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingListArgs {
    lab_id: Option<String>,
    service_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingInspectArgs {
    lab_id: Option<String>,
    binding_id: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingPreviewArgs {
    instance_id: String,
    binding_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EndpointArgs {
    endpoint_id: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchPlanArgs {
    target: TargetRef,
    lab_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActivationReadinessArgs {
    activation_id: String,
    lab_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ResourceReadArgs {
    lab_id: Option<String>,
    fields: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ResourcePlanArgs {
    target: TargetRef,
    lab_id: Option<String>,
    fields: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ResourceStorageArgs {
    lab_id: Option<String>,
    engine_service_id: Option<String>,
    fields: Option<Vec<String>>,
}

impl HandyMcp {
    pub async fn invoke(&self, name: &str, arguments: Value) -> Result<Value, AppError> {
        if !self.access.authorized(&self.generation) {
            return Err(AppError::new(
                "ACCESS_REVOKED",
                "MCP access was disabled or rotated in Handy",
            ));
        }
        if name == "handy_control" {
            // Discovery is generated exclusively from the static action catalog;
            // its example schemas contain objects named `id`, not runtime routes.
            let static_catalog = arguments.get("action").and_then(Value::as_str) == Some("list");
            let result = crate::agent_control::invoke(
                &self.app,
                &self.access,
                &self.generation,
                self.actor.clone(),
                arguments,
            )
            .await?;
            if !static_catalog && !crate::security::safe_agent_routes(&result) {
                return Err(AppError::new(
                    "UNSAFE_IDENTIFIER",
                    "A saved identifier cannot be exposed to automation",
                ));
            }
            return Ok(result);
        }
        let compact = arguments.get("compact").map_or(Ok(false), |value| {
            value
                .as_bool()
                .ok_or_else(|| AppError::new("INVALID_ARGUMENTS", "compact must be a boolean"))
        })?;
        let all_labs = arguments.get("allLabs").map_or(Ok(false), |value| {
            value
                .as_bool()
                .ok_or_else(|| AppError::new("INVALID_ARGUMENTS", "allLabs must be a boolean"))
        })?;
        let result = if all_labs {
            if !matches!(
                name,
                "handy_health"
                    | "handy_list_projects"
                    | "handy_list_recipes"
                    | "handy_list_services"
                    | "handy_list_activations"
                    | "handy_list_operations"
            ) || arguments.get("labId").is_some()
                || arguments.get("cursor").is_some()
            {
                return Err(AppError::new(
                    "INVALID_ARGUMENTS",
                    "All-lab listing cannot be combined with a lab, cursor, or this operation",
                ));
            }
            let mut entries = Vec::new();
            for lab in self.app.list_labs()? {
                let mut scoped = arguments.clone();
                if let Some(fields) = scoped.as_object_mut() {
                    fields.remove("allLabs");
                    fields.insert("labId".into(), json!(lab.lab_id));
                    if !matches!(name, "handy_list_activations" | "handy_list_operations") {
                        fields.insert("compact".into(), Value::Bool(true));
                    }
                }
                let mut page = automation::read(&self.app, name, scoped)?;
                self.app.runtime.environment.project_agent(&mut page);
                entries.push(json!({"labId":lab.lab_id,"data":page}));
            }
            json!({"sessionId":self.app.changes.session_id,"labs":entries})
        } else if matches!(name, "handy_list_activations" | "handy_list_operations")
            || compact
                && matches!(
                    name,
                    "handy_snapshot"
                        | "handy_health"
                        | "handy_list_projects"
                        | "handy_list_recipes"
                        | "handy_list_services"
                        | "handy_logs"
                )
        {
            let mut value = automation::read(&self.app, name, arguments)?;
            if name != "handy_logs" {
                self.app.runtime.environment.project_agent(&mut value);
            }
            value
        } else {
            if matches!(
                name,
                "handy_health"
                    | "handy_list_projects"
                    | "handy_list_recipes"
                    | "handy_list_services"
            ) && arguments
                .as_object()
                .is_some_and(|args| args.keys().any(|key| key != "compact"))
            {
                return Err(AppError::new(
                    "INVALID_ARGUMENTS",
                    "Filters and pagination require compact: true",
                ));
            }
            match name {
                "handy_snapshot" | "handy_effective_config" => {
                    self.app.bounded_agent_snapshot(true, FRAME_BUDGET)?
                }
                "handy_list_projects" | "handy_list_recipes" => {
                    let snapshot = self.app.compact_snapshot()?;
                    let mut result = if name == "handy_list_projects" {
                        json!({"sessionId":snapshot.session_id,"projects":snapshot.config.projects})
                    } else {
                        json!({"sessionId":snapshot.session_id,"recipes":snapshot.config.groups})
                    };
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_list_services" | "handy_health" => {
                    let snapshot = self.app.bounded_agent_snapshot(false, FRAME_BUDGET)?;
                    json!({"sessionId": snapshot["sessionId"], "revision": snapshot["revision"], "services": snapshot["config"]["commands"], "runtime": snapshot["runtime"], "activations": snapshot["activations"]})
                }
                "handy_start" | "handy_stop" => {
                    let mut arguments = arguments;
                    let object = arguments
                        .as_object_mut()
                        .ok_or_else(|| AppError::new("INVALID_ARGUMENTS", "Expected an object"))?;
                    object.insert(
                        "action".into(),
                        json!(if name == "handy_start" {
                            "start"
                        } else {
                            "stop"
                        }),
                    );
                    let lab = object
                        .remove("labId")
                        .map(|value| {
                            value.as_str().map(str::to_owned).ok_or_else(|| {
                                AppError::new("INVALID_ARGUMENTS", "labId must be a string")
                            })
                        })
                        .transpose()?;
                    let request: OperationRequest = serde_json::from_value(arguments).map_err(|_| AppError::new("INVALID_ARGUMENTS", "Provide requestId, expectedSessionId and target for start or activationId for stop"))?;
                    let operation = self.access.with_authorized(&self.generation, || {
                        self.app
                            .submit_with_lab(request, self.actor.clone(), lab.as_deref())
                    })?;
                    serde_json::to_value(operation).unwrap()
                }
                "handy_lab_list" => {
                    if !arguments
                        .as_object()
                        .is_some_and(|fields| fields.is_empty())
                    {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "Lab list takes no arguments",
                        ));
                    }
                    let mut result = json!({"sessionId":self.app.changes.session_id,"labs":self.app.list_labs()?});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_lab_create" => {
                    let request: LabCreateRequest = typed_input(arguments)?;
                    let mut result = typed_result(
                        self.access
                            .with_authorized(&self.generation, || self.app.create_lab(request))?,
                    )?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_lab_inspect" => {
                    let options: LabInspectionArgs = typed_input(arguments)?;
                    let id = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut result = if options.resources {
                        typed_result(self.app.inspect_lab_resources(id)?)?
                    } else {
                        typed_result(self.app.inspect_lab(id)?)?
                    };
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_lab_snapshot" => {
                    let options: LabArgs = typed_input(arguments)?;
                    let id = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut result = typed_result(self.app.snapshot_lab(id)?)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_lab_restore_preview" => {
                    let request: LabRestoreRequest = typed_input(arguments)?;
                    let review = self.app.preview_lab_restore(request).await?;
                    typed_result(review)?
                }
                "handy_lab_restore_apply" => {
                    let request: LabRestoreApply = typed_input(arguments)?;
                    let result = self
                        .app
                        .apply_lab_restore_with(request, |commit| {
                            self.access.with_definition_edits(&self.generation, commit)
                        })
                        .await?;
                    typed_result(result)?
                }
                "handy_integration_preview" => {
                    let scenario: crate::integration_review::IntegrationRequest =
                        typed_input(arguments)?;
                    let mut result =
                        self.app
                            .inspect_integration_scenario(scenario)
                            .map_err(|mut error| {
                                if error.code == "DEPENDENCY_GRAPH_INVALID" {
                                    error.message =
                                        "The nominated integration graph did not pass preflight"
                                            .into();
                                } else {
                                    error.message =
                                        self.app.runtime.environment.redact(&error.message);
                                }
                                error
                            })?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_resources_status" | "handy_resources_usage" | "handy_resources_policy" => {
                    let query: ResourceReadArgs = typed_input(arguments)?;
                    automation::validate_resource_fields(query.fields.as_deref())?;
                    let lab = query.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let payload = match name {
                        "handy_resources_status" => {
                            typed_result(self.app.resource_status(lab).await?)?
                        }
                        "handy_resources_usage" => {
                            typed_result(self.app.resource_usage(lab).await?)?
                        }
                        "handy_resources_policy" => typed_result(self.app.resource_policy(lab)?)?,
                        _ => unreachable!(),
                    };
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    automation::resource_reply(&self.app, payload, query.fields.as_deref())?
                }
                "handy_resources_storage" => {
                    let query: ResourceStorageArgs = typed_input(arguments)?;
                    automation::validate_resource_fields(query.fields.as_deref())?;
                    let lab = query.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut payload = typed_result(
                        self.app
                            .resource_storage(lab, query.engine_service_id.as_deref())
                            .await?,
                    )?;
                    payload["labId"] = json!(lab);
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    automation::resource_reply(&self.app, payload, query.fields.as_deref())?
                }
                "handy_resources_plan" => {
                    let query: ResourcePlanArgs = typed_input(arguments)?;
                    automation::validate_resource_fields(query.fields.as_deref())?;
                    let lab = query.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let payload = typed_result(self.app.resource_plan(lab, &query.target).await?)?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    automation::resource_reply(&self.app, payload, query.fields.as_deref())?
                }
                "handy_resources_preview" => {
                    let preview = self.access.with_definition_edits(&self.generation, || {
                        let request: ResourcePreviewRequest = typed_input(arguments)?;
                        self.app
                            .preview_resource_policy(request, self.actor.clone())
                    })?;
                    automation::resource_reply(&self.app, typed_result(preview)?, None)?
                }
                "handy_resources_apply" => {
                    let applied = self.access.with_definition_edits(&self.generation, || {
                        let request: ResourceApplyRequest = typed_input(arguments)?;
                        self.app.apply_resource_policy(request, self.actor.clone())
                    })?;
                    automation::resource_reply(&self.app, typed_result(applied)?, None)?
                }
                "handy_launch_plan" => {
                    let options: LaunchPlanArgs = typed_input(arguments)?;
                    let lab = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let graph = self
                        .app
                        .preview_launch_plan_details(&options.target, lab)
                        .map_err(|mut error| {
                            if error.code == "DEPENDENCY_GRAPH_INVALID" {
                                error.message =
                                    "The proposed start was blocked during dependency preflight"
                                        .into();
                            } else {
                                error.message = self.app.runtime.environment.redact(&error.message);
                            }
                            error
                        })?;
                    let mut result = json!({"sessionId":self.app.changes.session_id,"data":{"labId":lab,"target":options.target,"graph":graph}});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_activation_readiness" => {
                    let options: ActivationReadinessArgs = typed_input(arguments)?;
                    let lab = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut result = self.app.activation_readiness(&options.activation_id, lab)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_recipe_export" => {
                    let request: PortableExportRequest = typed_input(arguments)?;
                    typed_result(self.app.export_portable_recipe(request)?)?
                }
                "handy_recipe_import_preview" => {
                    let preview = self.access.with_definition_edits(&self.generation, || {
                        let request: PortableImportRequest = typed_input(arguments)?;
                        self.app
                            .preview_portable_import(request, self.actor.clone())
                    })?;
                    typed_result(preview)?
                }
                "handy_recipe_import_apply" => {
                    let applied = self.access.with_definition_edits(&self.generation, || {
                        let request: DefinitionApplyRequest = typed_input(arguments)?;
                        self.app.apply_portable_import(request, self.actor.clone())
                    })?;
                    typed_result(applied)?
                }
                "handy_definition_inspect" => {
                    let DefinitionInspect { kind, id } = typed_input(arguments)?;
                    typed_result(self.app.inspect_definition(kind, &id)?)?
                }
                "handy_definition_validate" => {
                    let change: DefinitionChange = typed_input(arguments)?;
                    typed_result(self.app.validate_definition(change, self.actor.clone())?)?
                }
                "handy_definition_preview" => {
                    let preview = self.access.with_definition_edits(&self.generation, || {
                        let change: DefinitionChange = typed_input(arguments)?;
                        self.app.preview_definition(change, self.actor.clone())
                    })?;
                    typed_result(preview)?
                }
                "handy_definition_apply" => {
                    let result = self.access.with_definition_edits(&self.generation, || {
                        let apply: DefinitionApplyRequest = typed_input(arguments)?;
                        self.app.apply_definition(apply, self.actor.clone())
                    })?;
                    typed_result(result)?
                }
                "handy_list_bindings" => {
                    let options: BindingListArgs = typed_input(arguments)?;
                    let lab = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut bindings =
                        self.app.list_bindings(lab, options.service_id.as_deref())?;
                    for binding in &mut bindings {
                        binding.root = None;
                    }
                    let mut result = json!({"sessionId":self.app.changes.session_id,"labId":lab,"bindings":bindings});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_binding_inspect" => {
                    let options: BindingInspectArgs = typed_input(arguments)?;
                    let lab = options.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID);
                    let mut binding = self.app.inspect_binding(lab, &options.binding_id)?;
                    binding.root = None;
                    let mut result = typed_result(binding)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    json!({"sessionId":self.app.changes.session_id,"data":result})
                }
                "handy_binding_preview" => {
                    let options: BindingPreviewArgs = typed_input(arguments)?;
                    let mut preview = self
                        .app
                        .preview_binding_switch(&options.instance_id, options.binding_id.as_deref())
                        .await?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    for binding in preview
                        .current
                        .iter_mut()
                        .chain(preview.replacement.iter_mut())
                    {
                        binding.root = None;
                    }
                    for blocker in &mut preview.blockers {
                        *blocker = self.app.runtime.environment.redact(blocker);
                    }
                    let mut result = typed_result(preview)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_restart" | "handy_switch" => {
                    let request: BindingOperationRequest = typed_input(arguments)?;
                    if (name == "handy_switch") != request.binding_id.is_some() {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "A binding ID is required for switch and is not accepted for restart",
                        ));
                    }
                    if name == "handy_switch" && request.preview_id.is_none() {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "Preview the binding switch before submitting it",
                        ));
                    }
                    let receipt = self.access.with_authorized(&self.generation, || {
                        self.app
                            .admit_binding_operation(request, self.actor.clone())
                    })?;
                    let mut result = typed_result(receipt)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_endpoint_list" => {
                    if !arguments
                        .as_object()
                        .is_some_and(|object| object.is_empty())
                    {
                        return Err(AppError::new(
                            "INVALID_ARGUMENTS",
                            "The endpoint list has no arguments",
                        ));
                    }
                    let mut result = json!({"sessionId":self.app.changes.session_id,"endpoints":self.app.endpoint_views(false)});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_endpoint_inspect" => {
                    let request: EndpointArgs = typed_input(arguments)?;
                    let mut result =
                        typed_result(self.app.inspect_approved_endpoint(&request.endpoint_id)?)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    json!({"sessionId":self.app.changes.session_id,"data":result})
                }
                "handy_endpoint_observe" => {
                    let request: EndpointArgs = typed_input(arguments)?;
                    let observation = self
                        .app
                        .observe_approved_endpoint(&request.endpoint_id)
                        .await?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    json!({"sessionId":self.app.changes.session_id,"data":observation})
                }
                "handy_image_discover" => {
                    let request: ImageDiscoverRequest = image_input(
                        arguments,
                        &[
                            "labId",
                            "serviceId",
                            "sourceId",
                            "commit",
                            "pullRequest",
                            "tag",
                            "afterTag",
                        ],
                    )?;
                    let page = self.app.discover_images(request).await?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    let mut result = json!({"sessionId":self.app.changes.session_id,"data":page});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_image_build_preview" => {
                    let request: ImageBuildPreviewRequest = image_input(
                        arguments,
                        &[
                            "labId",
                            "serviceId",
                            "bindingId",
                            "expectedSessionId",
                            "recipe",
                        ],
                    )?;
                    let review = self.app.preview_image_build(request).await?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    let recipe = review.recipe;
                    // The desktop reviews full, approved local inputs. Agent output
                    // carries identities, limits, and argument names without values.
                    json!({
                        "sessionId": self.app.changes.session_id,
                        "data": {
                            "previewId": review.preview_id,
                            "recipeDigest": review.recipe_digest,
                            "archiveDigest": review.archive_digest,
                            "archiveBytes": review.archive_bytes,
                            "localBaseImages": review.local_base_images,
                            "commit": recipe.commit,
                            "context": recipe.context,
                            "dockerfile": recipe.dockerfile,
                            "platform": recipe.platform,
                            "network": recipe.network,
                            "memoryBytes": recipe.memory_bytes,
                            "cpuCount": recipe.cpu_count,
                            "useCache": recipe.use_cache,
                            "argumentKeys": recipe.arguments.keys().collect::<Vec<_>>(),
                        },
                    })
                }
                "handy_image_list" | "handy_image_refresh" => {
                    let request: ImageCatalogRequest = image_input(
                        arguments,
                        &[
                            "labId",
                            "serviceId",
                            "sourceId",
                            "pullRequest",
                            "commit",
                            "cursor",
                            "limit",
                        ],
                    )?;
                    let scope = request.scope.clone();
                    let page = if name == "handy_image_refresh" {
                        let page = self.app.refresh_images(request).await?;
                        self.access.with_authorized(&self.generation, || Ok(()))?;
                        page
                    } else {
                        self.app.list_images(request)?
                    };
                    let connectivity = self
                        .app
                        .container_connectivity(&scope.lab_id, &scope.service_id)?;
                    let mut data = typed_result(page)?;
                    data["connectivity"] = typed_result(connectivity)?;
                    data["serviceSettings"] = typed_result(
                        self.app
                            .container_settings_summary(&scope.lab_id, &scope.service_id)?,
                    )?;
                    let mut result = json!({"sessionId":self.app.changes.session_id,"data":data});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_image_preview" => {
                    let request: ImagePreviewRequest = image_input(
                        arguments,
                        &[
                            "labId",
                            "serviceId",
                            "candidateId",
                            "restore",
                            "pullRequested",
                            "expectedSessionId",
                        ],
                    )?;
                    let preview = self
                        .app
                        .preview_image_switch(request, self.actor.clone())
                        .await?;
                    self.access.with_authorized(&self.generation, || Ok(()))?;
                    let mut result =
                        json!({"sessionId":self.app.changes.session_id,"data":preview});
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_image_switch" | "handy_image_restore" => {
                    let request: ImageSwitchRequest =
                        image_input(arguments, &["previewId", "expectedSessionId", "requestId"])?;
                    let receipt = self.access.with_authorized(&self.generation, || {
                        self.app.admit_image_operation(
                            request,
                            self.actor.clone(),
                            name == "handy_image_restore",
                        )
                    })?;
                    let mut result = typed_result(receipt)?;
                    self.app.runtime.environment.project_agent(&mut result);
                    result
                }
                "handy_operation" => {
                    let id = arguments.get("id").and_then(Value::as_str).ok_or_else(|| {
                        AppError::new(
                            "INVALID_ARGUMENTS",
                            "id must be an operation ID or request key",
                        )
                    })?;
                    serde_json::to_value(self.app.operation(id)?).unwrap()
                }
                "handy_logs" => {
                    let request: LogRequest = serde_json::from_value(arguments).map_err(|_| {
                        AppError::new("INVALID_ARGUMENTS", "Invalid log cursor or limits")
                    })?;
                    serde_json::to_value(self.app.logs(request)?).unwrap()
                }
                _ => return Err(AppError::new("TOOL_NOT_FOUND", "Unknown Handy tool")),
            }
        };
        if !crate::security::safe_agent_routes(&result) {
            return Err(AppError::new("UNSAFE_IDENTIFIER", "A saved identifier cannot be exposed to automation. Repair it in Handy before using MCP."));
        }
        let mut result = result;
        if matches!(name, "handy_start" | "handy_stop" | "handy_operation") {
            self.app.runtime.environment.project_agent(&mut result);
        }
        Ok(result)
    }
}

pub fn tools() -> Vec<Tool> {
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});
    let target = json!({"type":"object","properties":{"kind":{"enum":["project","command","group"]},"id":{"type":"string"}},"required":["kind","id"],"additionalProperties":false});
    let mutation = |is_start| {
        json!({"type":"object","properties":{
        "requestId":{"type":"string","format":"uuid","description":"Stable UUID for this action; reuse on timeout or reconnect"},
        "expectedSessionId":{"type":"string","description":"sessionId from the current authoritative snapshot"},
            "labId":{"type":"string","default":"default"},
        if is_start {"target"} else {"activationId"}: if is_start {target.clone()} else {json!({"type":"string"})}
    },"required":["requestId","expectedSessionId",if is_start {"target"} else {"activationId"}],"additionalProperties":false})
    };
    let mut list = json!({"type":"object","properties":{
        "compact":{"type":"boolean"},"labId":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":200},"cursor":{"type":"string"}
    },"additionalProperties":false});
    list["properties"]["allLabs"] = json!({"type":"boolean"});
    let mut services = list.clone();
    services["properties"].as_object_mut().unwrap().extend(json!({
        "projectId":{"type":"string"}, "recipeId":{"type":"string"}, "serviceId":{"type":"string"},
        "status":{"type":"string"}, "health":{"type":"string"}, "managed":{"type":"boolean"},
        "name":{"type":"string","minLength":1,"maxLength":256,"description":"Search redacted display names. Case-insensitive, up to 256 UTF-8 bytes."},
        "fields":{"type":"array","items":{"type":"string"}}
    }).as_object().unwrap().clone());
    let mut history = json!({"type":"object","properties":{
        "labId":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":200},"cursor":{"type":"string"},
        "state":{"type":"string"},"target":{"type":"string"},"initiator":{"type":"string"}
    },"additionalProperties":false});
    history["properties"]["allLabs"] = json!({"type":"boolean"});
    let process = json!({"type":"object","properties":{
        "executable":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}
    },"required":["executable"],"additionalProperties":false});
    let change = json!({"type":"object","oneOf":[
        {"type":"object","properties":{
            "kind":{"const":"service"},"id":{"type":"string"},"projectId":{"type":"string"},
            "name":{"type":"string"},"cwd":{"type":"string"},"rootSlot":{"type":"string"},
            "requiredBindings":{"type":"array","items":{"type":"string"}},
            "execution":{"type":"object","properties":{
                "start":process, "status":process, "cleanup":process
            },"required":["start"],"additionalProperties":false}
        },"required":["kind"],"additionalProperties":false},
        {"type":"object","properties":{
            "kind":{"const":"recipe"},"id":{"type":"string"},"name":{"type":"string"},
            "targets":{"type":"array","items":{"type":"object","properties":{
                "kind":{"type":"string","enum":["project","command","group"]},"id":{"type":"string"}
            },"required":["kind","id"],"additionalProperties":false}}
        },"required":["kind"],"additionalProperties":false}
    ]});
    let inspect = json!({"type":"object","properties":{
        "kind":{"type":"string","enum":["service","recipe"]},"id":{"type":"string"}
    },"required":["kind","id"],"additionalProperties":false});
    let apply = json!({"type":"object","properties":{
        "previewId":{"type":"string","format":"uuid"},"expectedSessionId":{"type":"string","format":"uuid"},
        "expectedConfigRevision":{"type":"integer","minimum":0},"requestId":{"type":"string","format":"uuid"}
    },"required":["previewId","expectedSessionId","expectedConfigRevision","requestId"],"additionalProperties":false});
    let binding_list = json!({"type":"object","properties":{
        "labId":{"type":"string"},"serviceId":{"type":"string"}
    },"additionalProperties":false});
    let binding_inspect = json!({"type":"object","properties":{
        "labId":{"type":"string"},"bindingId":{"type":"string"}
    },"required":["bindingId"],"additionalProperties":false});
    let binding_preview = json!({"type":"object","properties":{
        "instanceId":{"type":"string"},"bindingId":{"type":"string"}
    },"required":["instanceId"],"additionalProperties":false});
    let binding_mutation = |switch| {
        let mut schema = json!({"type":"object","properties":{
            "instanceId":{"type":"string"},"requestId":{"type":"string","format":"uuid"},
            "expectedSessionId":{"type":"string","format":"uuid"},"previewId":{"type":"string","format":"uuid"}
        },"required":["instanceId","requestId","expectedSessionId"],"additionalProperties":false});
        if switch {
            schema["properties"]["bindingId"] = json!({"type":"string"});
            schema["required"] = json!([
                "instanceId",
                "requestId",
                "expectedSessionId",
                "bindingId",
                "previewId"
            ]);
        }
        schema
    };
    let image_list = json!({"type":"object","properties":{
        "labId":{"type":"string"},"serviceId":{"type":"string"},"sourceId":{"type":"string"},
        "pullRequest":{"type":"integer","minimum":1},"commit":{"type":"string"},
        "cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":200}
    },"required":["labId","serviceId"],"additionalProperties":false});
    let image_preview = json!({"type":"object","properties":{
        "labId":{"type":"string"},"serviceId":{"type":"string"},"candidateId":{"type":"string"},
        "restore":{"type":"boolean"},"pullRequested":{"type":"boolean"},"expectedSessionId":{"type":"string","format":"uuid"}
    },"required":["labId","serviceId","expectedSessionId"],"additionalProperties":false});
    let image_mutation = json!({"type":"object","properties":{
        "previewId":{"type":"string","format":"uuid"},"expectedSessionId":{"type":"string","format":"uuid"},
        "requestId":{"type":"string","format":"uuid"}
    },"required":["previewId","expectedSessionId","requestId"],"additionalProperties":false});
    let lab = json!({"type":"object","properties":{"labId":{"type":"string"}},"additionalProperties":false});
    let lab_inspection = json!({"type":"object","properties":{"labId":{"type":"string"},"resources":{"type":"boolean","default":false}},"additionalProperties":false});
    let lab_create = json!({"type":"object","properties":{
        "name":{"type":"string"},"requestId":{"type":"string","format":"uuid"},
        "expectedSessionId":{"type":"string","format":"uuid"}
    },"required":["name","requestId","expectedSessionId"],"additionalProperties":false});
    let lab_restore_preview = json!({"type":"object","properties":{
        "labId":{"type":"string"},"expectedSessionId":{"type":"string","format":"uuid"},
        "snapshot":{"type":"object"},"selectedServiceIds":{"type":"array","items":{"type":"string"},"minItems":1}
    },"required":["labId","expectedSessionId","snapshot","selectedServiceIds"],"additionalProperties":false});
    let lab_restore_apply = json!({"type":"object","properties":{
        "labId":{"type":"string"},"previewId":{"type":"string","format":"uuid"},
        "expectedSessionId":{"type":"string","format":"uuid"}
    },"required":["labId","previewId","expectedSessionId"],"additionalProperties":false});
    let endpoint = json!({"type":"object","properties":{"endpointId":{"type":"string"}},
        "required":["endpointId"],"additionalProperties":false});
    let discover = json!({"type":"object","properties":{
        "labId":{"type":"string"},"serviceId":{"type":"string"},"sourceId":{"type":"string"},
        "commit":{"type":"string"},"pullRequest":{"type":"integer","minimum":1},
        "tag":{"type":"string"},"afterTag":{"type":"string"}
    },"required":["labId","serviceId","sourceId"],"additionalProperties":false});
    let build_preview = json!({"type":"object","properties":{
        "labId":{"type":"string"},"serviceId":{"type":"string"},"bindingId":{"type":"string"},
        "expectedSessionId":{"type":"string","format":"uuid"},
        "recipe":{"type":"object","properties":{
            "commit":{"type":"string","pattern":"^([0-9a-f]{40}|[0-9a-f]{64})$"},"context":{"type":"string"},"dockerfile":{"type":"string"},
            "platform":{"type":"string","pattern":"^linux/"},"network":{"const":"none"},
            "memoryBytes":{"type":"integer","minimum":16777216,"maximum":4294967296_u64},"cpuCount":{"type":"integer","minimum":1,"maximum":16},
            "useCache":{"type":"boolean"},"arguments":{"type":"object","maxProperties":32,"additionalProperties":{"type":"string","maxLength":1024}},
            "credentialRefs":{"type":"array","maxItems":0}
        },"required":["commit","context","dockerfile","platform","network","memoryBytes","cpuCount","useCache"],"additionalProperties":false}
    },"required":["labId","serviceId","bindingId","expectedSessionId","recipe"],"additionalProperties":false});
    let resource_fields = json!({"type":"array","items":{"type":"string","minLength":1,"maxLength":64},"minItems":1,"maxItems":24,"uniqueItems":true});
    let resource_read = json!({"type":"object","properties":{"labId":{"type":"string"},"fields": resource_fields.clone()},"additionalProperties":false});
    let resource_storage = json!({"type":"object","properties":{"labId":{"type":"string"},"engineServiceId":{"type":"string"},"fields":resource_fields.clone()},"additionalProperties":false});
    let resource_plan = json!({"type":"object","properties":{"labId":{"type":"string"},"target":target.clone(),"fields":resource_fields},"required":["target"],"additionalProperties":false});
    let resource_request = json!({
        "type":["object","null"],"properties":{
            "cpuMillis":{"type":"integer","minimum":0},
            "memoryBytes":{"type":"integer","minimum":0},
            "diskBytes":{"type":["integer","null"],"minimum":0},
            "gpu":{"type":["object","null"],"properties":{
                "deviceId":{"type":"string"},"vramBytes":{"type":"integer","minimum":1}
            },"required":["deviceId","vramBytes"],"additionalProperties":false}
        },"required":["cpuMillis","memoryBytes"],"additionalProperties":false
    });
    let resource_limits = json!({
        "type":["object","null"],"properties":{
            "cpuMillis":{"type":["integer","null"],"minimum":1},
            "memoryBytes":{"type":["integer","null"],"minimum":6291456}
        },"additionalProperties":false
    });
    let resource_preview = json!({"type":"object","properties":{
        "labId":{"type":"string"},
        "expectedConfigRevision":{"type":"integer","minimum":0},
        "expectedPolicyRevision":{"type":"integer","minimum":0},
        "changes":{"type":"array","maxItems":256,"items":{"type":"object","properties":{
            "serviceId":{"type":"string"},
            "scope":{"enum":["service","lab"]},
            "request":resource_request,
            "limits":resource_limits
        },"required":["serviceId","scope"],"additionalProperties":false}},
        "reserve":{"type":["object","null"],"properties":{
            "cpuPercent":{"type":"integer","minimum":0,"maximum":100},
            "memoryPercent":{"type":"integer","minimum":0,"maximum":100},
            "diskBytes":{"type":"integer","minimum":0}
        },"required":["cpuPercent","memoryPercent","diskBytes"],"additionalProperties":false}
    },"required":["labId","expectedConfigRevision","expectedPolicyRevision","changes"],"additionalProperties":false});
    let resource_apply = json!({"type":"object","properties":{
        "previewId":{"type":"string","format":"uuid"},
        "expectedSessionId":{"type":"string","format":"uuid"},
        "expectedConfigRevision":{"type":"integer","minimum":0},
        "expectedPolicyRevision":{"type":"integer","minimum":0},
        "requestId":{"type":"string","format":"uuid"}
    },"required":["previewId","expectedSessionId","expectedConfigRevision","expectedPolicyRevision","requestId"],"additionalProperties":false});
    let portable_export = json!({"type":"object","properties":{
        "target":{"type":"object","properties":{
            "kind":{"type":"string","enum":["recipe","project"]},"id":{"type":"string"}
        },"required":["kind","id"],"additionalProperties":false}
    },"required":["target"],"additionalProperties":false});
    let portable_import = json!({"type":"object","properties":{
        "bundleJson":{"type":"string","maxLength":262144},
        "reuse":{"type":"array","items":{"type":"object","properties":{
            "bundleId":{"type":"string"},"localId":{"type":"string"}
        },"required":["bundleId","localId"],"additionalProperties":false}}
    },"required":["bundleJson"],"additionalProperties":false});
    [
        ("handy_lab_list", "List locally configured labs and their stable IDs.", empty.clone(), true),
        ("handy_lab_create", "Create isolated lab metadata without executing anything.", lab_create, false),
        ("handy_lab_inspect", "Inspect one lab’s stable identity and optionally summarize local records and current Handy claims without live engine inspection.", lab_inspection, true),
        ("handy_lab_snapshot", "Export a lab's desired references and observed version evidence without raw paths or authority.", lab, true),
        ("handy_lab_restore_preview", "Preview exact metadata changes against available local inputs. Never launches services.", lab_restore_preview, true),
        ("handy_lab_restore_apply", "Apply exact lab selections without starting anything. Requires Allow definition edits.", lab_restore_apply, false),
        ("handy_control", "Discover or invoke explicitly allowed desktop actions. Requires owner-enabled Full agent control; destructive actions require confirm=true.", json!({"type":"object","properties":{"action":{"type":"string"},"input":{"type":"object"},"confirm":{"type":"boolean"}},"required":["action","input"],"additionalProperties":false}), false),
        ("handy_endpoint_list", "List connections approved as read-only endpoints in the desktop.", empty.clone(), true),
        ("handy_endpoint_inspect", "Read the sanitized scope of one desktop-approved endpoint.", endpoint.clone(), true),
        ("handy_endpoint_observe", "Send one bounded HEAD request to an approved endpoint and report status and timing. Redirects are disallowed.", endpoint, true),
        ("handy_image_build_preview", "Review a credential-free offline build from a clean approved worktree at its exact commit. Returns archive and recipe identities, limits and argument names. Open the build review in the desktop to approve and run it.", build_preview, true),
        ("handy_image_discover", "Explicitly discover published OCI candidates from one desktop-approved source. Does not pull or build.", discover, true),
        ("handy_image_list", "List cached image candidates, approved connectivity and a scoped local-settings summary for one lab service.", image_list.clone(), true),
        ("handy_image_refresh", "Refresh the local image catalog and report approved connectivity for one lab service.", image_list, true),
        ("handy_image_preview", "Preview one candidate or the previous selection, including the scoped connectivity review. A pull requires explicit pullRequested consent.", image_preview, true),
        ("handy_image_switch", "Apply the exact previewed image selection to one service instance.", image_mutation.clone(), false),
        ("handy_image_restore", "Apply an explicit preview of one service instance's previous image selection.", image_mutation, false),
        ("handy_list_bindings", "List approved binding metadata without private paths or credentials.", binding_list, true),
        ("handy_binding_inspect", "Inspect sanitized binding metadata in the selected lab.", binding_inspect, true),
        ("handy_binding_preview", "Preview a worktree switch or restart and report ownership or preflight blockers. Does not stop or launch any service.", binding_preview, true),
        ("handy_restart", "Restart exactly one managed instance with its selected binding and return a durable receipt.", binding_mutation(false), false),
        ("handy_switch", "Apply a previewed worktree binding switch to one managed instance and return a durable receipt.", binding_mutation(true), false),
        ("handy_resources_status", "Read timestamped host headroom and the local reserve for one lab.", resource_read.clone(), true),
        ("handy_resources_usage", "Read bounded measurements for verified managed generations in one lab.", resource_read.clone(), true),
        ("handy_resources_plan", "Forecast additional demand for one target in one lab without starting it.", resource_plan, true),
        ("handy_resources_policy", "Read resource policy and revisions for one lab.", resource_read.clone(), true),
        ("handy_resources_preview", "Review an exact batch of resource policy changes. Requires Allow definition edits.", resource_preview, true),
        ("handy_resources_apply", "Apply a reviewed resource policy batch with the original revisions and request UUID. Requires Allow definition edits.", resource_apply, false),
        ("handy_resources_storage", "Inspect profile storage and retention. Request an approved local engine for one service explicitly with engineServiceId.", resource_storage, true),
        ("handy_recipe_export", "Export the allowed fields of a recipe or project into a portable bundle. Returns omissions and binding requirements.", portable_export, true),
        ("handy_recipe_import_preview", "Validate a portable bundle and preview new identities or explicit compatible reuse. Requires Allow definition edits.", portable_import, true),
        ("handy_recipe_import_apply", "Apply a reviewed import with the original session, revision and request key. Imported execution requires local approval.", apply.clone(), false),
        ("handy_definition_inspect", "Read the sanitized definition for an exact service or recipe ID.", inspect, true),
        ("handy_definition_validate", "Check a typed definition change. Does not save or execute it.", change.clone(), true),
        ("handy_definition_preview", "Create a short-lived preview without saving or executing. Requires Allow definition edits.", change, true),
        ("handy_definition_apply", "Apply an authorized preview by original session, revision and request UUID. Applying never starts or approves execution.", apply, false),
        ("handy_list_activations", "List active or unresolved acquisition claims.", list.clone(), true),
        ("handy_list_operations", "Read a filtered page of durable operation receipts.", history, true),
        ("handy_snapshot", "Fresh authoritative state, activations and operations. Read after reconnect or an event gap. Shell text and secrets are withheld. Use compact for recent activity.", json!({"type":"object","properties":{"compact":{"type":"boolean"},"labId":{"type":"string"}},"additionalProperties":false}), true),
        ("handy_effective_config", "Inspect the current configuration and runtime. Inherited environment values and legacy shell text are withheld.", empty.clone(), true),
        ("handy_list_projects", "List saved projects from Handy's shared configuration. Use compact for paginated IDs and names.", list.clone(), true),
        ("handy_list_services", "Find saved service IDs by display name and inspect their status in the selected lab. Compact results include a lifecycle discovery hint. Review a launch plan to assess compatibility before reuse.", services, true),
        ("handy_list_recipes", "List saved groups as recipes. This does not execute them. Use compact for paginated IDs and names.", list, true),
        ("handy_health", "Inspect lifecycle, ownership and health. Legacy status checks establish liveness; health is unknown without a readiness probe. Use compact to return counts.", json!({"type":"object","properties":{"compact":{"type":"boolean"},"labId":{"type":"string"}},"additionalProperties":false}), true),
        ("handy_integration_preview", "Review existing scoped versions, fixture resources, compatibility declarations and capacity for an explicit integration scenario.", json!({"type":"object","properties":{"purpose":{"enum":["baseline","migrated","rollback"]},"labId":{"type":"string"},"target":target.clone(),"components":{"type":"array"},"auxiliary":{"type":"array"},"observedHeadroom":{"type":"object"},"datasets":{"type":"array"},"networks":{"type":"array"},"sample":{"type":"object"}},"required":["purpose","labId","target","components","observedHeadroom","datasets","sample"],"additionalProperties":false}), true),
        ("handy_launch_plan", "Preview the transitive launch and release order without launching or creating a receipt.", json!({"type":"object","properties":{"target":target,"labId":{"type":"string"}},"required":["target"],"additionalProperties":false}), true),
        ("handy_activation_readiness", "Read readiness for one exact activation without modifying its claims.", json!({"type":"object","properties":{"activationId":{"type":"string","format":"uuid"},"labId":{"type":"string"}},"required":["activationId"],"additionalProperties":false}), true),
        ("handy_start", "Acquire a new activation and queue startup. Configured commands can have destructive side effects. Returns an operation immediately. Identical requestId retries cannot create another activation.", mutation(true), false),
        ("handy_stop", "Release exactly one activation. Keep services needed by other activations. Returns an operation immediately. Configured cleanup commands can have destructive side effects.", mutation(false), false),
        ("handy_operation", "Query progress by operation ID or original requestId, including after a timeout. Accepted operations outlive connections.", json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}), true),
        ("handy_logs", "Read redacted bounded logs with a session cursor. gap/reset signals clearing, eviction or restart. Oversized entries are truncated to fit the byte budget.", json!({"type":"object","properties":{
            "cursor":{"anyOf":[{"type":"string"},{"type":"object","properties":{"sessionId":{"type":"string"},"sequence":{"type":"integer","minimum":0}},"required":["sessionId","sequence"],"additionalProperties":false}]},
            "compact":{"type":"boolean"},"labId":{"type":"string"},"stream":{"type":"string","enum":["stdout","stderr","system"]},
            "since":{"type":"string"},"contains":{"type":"string"},
            "commandId":{"type":"string"},"maxEntries":{"type":"integer","minimum":1,"maximum":1000},"maxBytes":{"type":"integer","minimum":1024,"maximum":1048576}
        },"additionalProperties":false}), true),
    ].into_iter().map(|(name, description, schema, read_only)| {
        Tool::new(name, description, Arc::new(schema.as_object().unwrap().clone()))
            .with_annotations(ToolAnnotations::new().read_only(read_only).idempotent(!matches!(name, "handy_definition_preview" | "handy_binding_preview" | "handy_image_preview" | "handy_image_build_preview" | "handy_recipe_import_preview" | "handy_resources_preview")).destructive(!read_only).open_world(!read_only))
    }).collect()
}

impl ServerHandler for HandyMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("handy", env!("CARGO_PKG_VERSION")))
            .with_instructions("Handy must already be running. Read handy_snapshot first and after reconnect. Use stable requestId UUIDs for retries; track operation IDs. Disconnecting never releases services. Prefer exact activation IDs; owner-enabled Full agent control actions and confirmations are discoverable through handy_control list. Definition preview and apply require desktop edit access. Applying never grants execution trust.")
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: tools(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let result = self
            .invoke(
                &request.name,
                Value::Object(request.arguments.unwrap_or_default()),
            )
            .await;
        // The SDK includes both structured content and a text copy. Count that
        // wire result before transport so oversized history fails explicitly.
        let result = result.and_then(|value| {
            let result = CallToolResult::structured(value);
            let mut size = WireSize::default();
            serde_json::to_writer(&mut size, &result)
                .map_err(|_| AppError::new("INTERNAL_ERROR", "Could not encode the tool result"))?;
            if size.0 > FRAME_BUDGET {
                return Err(AppError::new(
                    "RESPONSE_TOO_LARGE",
                    "Use a compact view or paged history to retrieve this result",
                ));
            }
            Ok(result)
        });
        let result = match result {
            Ok(result) => result,
            Err(mut error) => {
                error.message = self.app.runtime.environment.redact(&error.message);
                let mut result = CallToolResult::structured(json!({"error":error}));
                result.is_error = Some(true);
                result
            }
        };
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{Action, OperationRequest};
    use crate::ipc::{connect, LocalEndpoint};
    use crate::model::{HandyCommand, Project, TargetKind, TargetRef};
    use rmcp::ServiceExt;
    use std::path::PathBuf;
    use uuid::Uuid;

    #[tokio::test]
    async fn real_mcp_preserves_long_identifiers_and_refuses_unsafe_ones() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&directory).unwrap();
        let app = HandyApplication::open(directory.clone()).unwrap();
        let id = "a".repeat(380);
        let project = Project {
            id: "p".into(),
            name: "Example".into(),
            base_dir: directory.to_string_lossy().into_owned(),
            command_ids: vec![],
        };
        let command = HandyCommand {
            id: id.clone(),
            project_id: "p".into(),
            name: "Service".into(),
            command: "echo secret".into(),
            cwd: ".".into(),
            stop_command: None,
            status_command: None,
        };
        app.save_project(project.clone(), vec![command.clone()], 1)
            .unwrap();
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
        let response = client
            .call_tool(CallToolRequestParams::new("handy_snapshot"))
            .await
            .unwrap();
        let data = response.structured_content.unwrap();
        assert_eq!(data["config"]["commands"][&id]["id"], id);
        assert_eq!(
            data["config"]["commands"][&id]["command"],
            "[legacy shell text withheld]"
        );
        let response = client
            .call_tool(
                CallToolRequestParams::new("handy_logs")
                    .with_arguments(json!({"maxBytes":1024}).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(
            serde_json::to_vec(response.structured_content.as_ref().unwrap())
                .unwrap()
                .len()
                <= 1024
        );
        let mut unsafe_command = command.clone();
        unsafe_command.id = "token=private".into();
        app.save_project(
            project.clone(),
            vec![unsafe_command],
            app.snapshot().config_revision,
        )
        .unwrap();
        let response = client
            .call_tool(CallToolRequestParams::new("handy_snapshot"))
            .await
            .unwrap();
        assert_eq!(response.is_error, Some(true));
        let error = response.structured_content.unwrap();
        assert_eq!(error["error"]["code"], "UNSAFE_IDENTIFIER");
        assert!(!error.to_string().contains("token=private"));
        // Retain an unsafe historical receipt, then repair the definition. Unrelated
        // safe starts and releases must remain usable even though a full snapshot is withheld.
        let start = app
            .submit(
                OperationRequest {
                    request_id: Uuid::new_v4().to_string(),
                    expected_session_id: app.changes.session_id.clone(),
                    action: Action::Start,
                    target: Some(TargetRef {
                        kind: TargetKind::Command,
                        id: "token=private".into(),
                    }),
                    activation_id: None,
                },
                Actor::desktop(),
            )
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while matches!(
                app.operation(&start.id).unwrap().state.as_str(),
                "queued" | "running"
            ) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let stop = app
            .submit(
                OperationRequest {
                    request_id: Uuid::new_v4().to_string(),
                    expected_session_id: app.changes.session_id.clone(),
                    action: Action::Stop,
                    target: None,
                    activation_id: start.activation_id.clone(),
                },
                Actor::desktop(),
            )
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while matches!(
                app.operation(&stop.id).unwrap().state.as_str(),
                "queued" | "running"
            ) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        app.save_project(project, vec![command], app.snapshot().config_revision)
            .unwrap();
        let args = json!({"requestId":Uuid::new_v4().to_string(), "expectedSessionId":app.changes.session_id, "target":{"kind":"command","id":id}});
        let started = client
            .call_tool(
                CallToolRequestParams::new("handy_start")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(started.is_error, Some(true));
        let activation = started.structured_content.unwrap()["activationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let args = json!({"requestId":Uuid::new_v4().to_string(), "expectedSessionId":app.changes.session_id, "activationId":activation});
        let stopped = client
            .call_tool(
                CallToolRequestParams::new("handy_stop")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(stopped.is_error, Some(true));
        client.cancel().await.unwrap();
        drop(endpoint);
        crate::core_tests::close_profile(app, &directory).await;
    }
}
