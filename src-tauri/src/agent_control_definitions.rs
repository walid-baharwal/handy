use crate::application::{Actor, AppError, HandyApplication};
use crate::bindings::{BindingChangeRequest, BindingOperationRequest};
use crate::definitions::{DefinitionApplyRequest, DesktopServiceChange, ProcessExecution};
use crate::dependency_graph::ReadinessPolicy;
use crate::instance::DEFAULT_LAB_ID;
use crate::model::{Group, Project, TargetRef};
use crate::portable::PortableBindingRequest;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectPreview {
    project: Project,
    commands: Option<Vec<Map<String, Value>>>,
    expected_config_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectSave {
    project: Project,
    commands: Option<Vec<Map<String, Value>>>,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecipePreview {
    recipe: Group,
    expected_config_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GroupSave {
    group: Group,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Delete {
    id: String,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request<T> {
    request: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Detect {
    base_dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Service {
    service_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Approval {
    service_id: String,
    expected_config_revision: u64,
    execution_revision: u64,
    expected_execution: ProcessExecution,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopedService {
    service_id: String,
    lab_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingPreview {
    change: BindingChangeRequest,
    expected_config_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingSwitch {
    instance_id: String,
    binding_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadinessPreview {
    service_id: String,
    policy: ReadinessPolicy,
    expected_config_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchPlan {
    lab_id: String,
    target: TargetRef,
}

fn input<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value)
        .map_err(|error| AppError::new("INVALID_ARGUMENTS", error.to_string()))
}

fn output<T: Serialize>(value: Result<T, AppError>) -> Result<Value, AppError> {
    serde_json::to_value(value?).map_err(|_| {
        AppError::new(
            "CONTROL_RESPONSE_ERROR",
            "Could not serialize control response",
        )
    })
}

fn projected_config(
    app: &HandyApplication,
    config: Result<crate::model::Config, AppError>,
) -> Result<Value, AppError> {
    let mut value = output(config)?;
    app.runtime.environment.project_agent(&mut value);
    Ok(value)
}

fn project_commands(
    app: &HandyApplication,
    project: &Project,
    commands: Option<Vec<Map<String, Value>>>,
    expected_revision: u64,
) -> Result<Vec<DesktopServiceChange>, AppError> {
    let existing = app.project_edit_baseline(&project.id, expected_revision)?;
    let Some(commands) = commands else {
        if !project
            .command_ids
            .iter()
            .eq(existing.iter().map(|command| &command.id))
        {
            return Err(AppError::new(
                "INVALID_ARGUMENTS",
                "Omit commands only when preserving the project's ordered commandIds",
            ));
        }
        return Ok(existing
            .into_iter()
            .map(|command| DesktopServiceChange {
                command,
                execution: None,
            })
            .collect());
    };
    commands
        .into_iter()
        .map(|mut command| {
            let previous = command
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| existing.iter().find(|entry| entry.id == id));
            if let Some(previous) = previous {
                let baseline = serde_json::to_value(previous).map_err(|_| {
                    AppError::new(
                        "CONTROL_RESPONSE_ERROR",
                        "Could not read the current service",
                    )
                })?;
                for field in ["command", "stopCommand", "statusCommand"] {
                    let omitted = command
                        .get(field)
                        .is_none_or(|value| value.as_str() == Some("[legacy shell text withheld]"));
                    if omitted {
                        command.insert(field.into(), baseline[field].clone());
                    }
                }
            } else if command.contains_key("execution") && !command.contains_key("command") {
                command.insert("command".into(), json!("[structured process]"));
            }
            input(Value::Object(command))
        })
        .collect()
}

fn private_trust_review(
    app: &HandyApplication,
    value: Result<crate::definitions::DefinitionTrustReview, AppError>,
) -> Result<Value, AppError> {
    let mut value = output(value)?;
    let execution = &mut value["execution"];
    if let Some(execution) = execution.as_object_mut() {
        for field in ["start", "status", "cleanup"] {
            let Some(input) = execution.get_mut(field) else {
                continue;
            };
            if input.is_string() {
                *input = json!("[legacy shell text withheld]");
            } else if let Some(program) = input.as_object_mut() {
                if let Some(executable) = program.get_mut("executable") {
                    if let Some(path) = executable.as_str() {
                        *executable = json!(app.runtime.environment.redact(path));
                    }
                }
                if let Some(arguments) = program.remove("args") {
                    program.insert(
                        "argumentCount".into(),
                        json!(arguments.as_array().map_or(0, Vec::len)),
                    );
                }
            }
        }
    }
    value["executionInputsWithheld"] = json!(true);
    if let Some(directory) = value["workingDirectory"].as_str() {
        value["workingDirectory"] = json!(app.runtime.environment.redact(directory));
    }
    app.runtime.environment.project_agent(&mut value);
    Ok(value)
}

pub(crate) fn handles(action: &str) -> bool {
    matches!(
        action,
        "get_project"
            | "preview_desktop_project"
            | "preview_desktop_recipe"
            | "apply_definition"
            | "save_project"
            | "delete_project"
            | "save_group"
            | "delete_group"
            | "detect_commands"
            | "review_definition_trust"
            | "approve_definition_trust"
            | "list_execution_bindings"
            | "preview_binding_change"
            | "submit_binding_operation"
            | "list_portable_binding_requirements"
            | "preview_portable_binding"
            | "get_readiness_settings"
            | "preview_readiness_settings"
            | "preview_launch_plan"
    )
}

pub(crate) fn dispatch(
    app: &Arc<HandyApplication>,
    action: &str,
    value: Value,
    actor: Actor,
) -> Option<Result<Value, AppError>> {
    if !handles(action) {
        return None;
    }
    let actor = actor.for_full_definition_control();
    Some((|| match action {
        "get_project" => {
            let args: Id = input(value)?;
            let (project, services, config_revision) = app.project_control_view(&args.id)?;
            let mut commands = Vec::new();
            let mut executions = Vec::new();
            for (command, review) in services {
                commands.push(output(Ok(command))?);
                executions.push(private_trust_review(app, Ok(review))?);
            }
            let mut result = json!({"project":project,"commands":commands,"executionReviews":executions,
                "configRevision":config_revision});
            app.runtime.environment.project_agent(&mut result);
            Ok(result)
        }
        "preview_desktop_project" => {
            let args: ProjectPreview = input(value)?;
            let commands = project_commands(
                app,
                &args.project,
                args.commands,
                args.expected_config_revision,
            )?;
            output(app.preview_project_as(
                args.project,
                commands,
                args.expected_config_revision,
                &actor,
            ))
        }
        "preview_desktop_recipe" => {
            let args: RecipePreview = input(value)?;
            output(app.preview_recipe_as(args.recipe, args.expected_config_revision, &actor))
        }
        "apply_definition" => {
            let args: Request<DefinitionApplyRequest> = input(value)?;
            output(app.apply_definition(args.request, actor))
        }
        "save_project" => {
            let args: ProjectSave = input(value)?;
            let commands =
                project_commands(app, &args.project, args.commands, args.expected_revision)?;
            if commands.iter().any(|command| command.execution.is_some()) {
                return Err(AppError::new(
                    "INVALID_ARGUMENTS",
                    "Use preview_desktop_project to change structured execution",
                ));
            }
            projected_config(
                app,
                app.save_project_as(
                    args.project,
                    commands
                        .into_iter()
                        .map(|command| command.command)
                        .collect(),
                    args.expected_revision,
                    &actor,
                ),
            )
        }
        "delete_project" => {
            let args: Delete = input(value)?;
            projected_config(
                app,
                app.delete_exact_project(&args.id, args.expected_revision),
            )
        }
        "save_group" => {
            let args: GroupSave = input(value)?;
            projected_config(app, app.save_group(args.group, args.expected_revision))
        }
        "delete_group" => {
            let args: Delete = input(value)?;
            projected_config(
                app,
                app.delete_exact_group(&args.id, args.expected_revision),
            )
        }
        "detect_commands" => {
            let args: Detect = input(value)?;
            let mut suggestions = output(
                app.detect(&args.base_dir)
                    .map_err(|error| AppError::new("DETECT_FAILED", error)),
            )?;
            app.runtime.environment.project_agent(&mut suggestions);
            Ok(suggestions)
        }
        "review_definition_trust" => {
            let args: Service = input(value)?;
            private_trust_review(app, app.review_definition_trust(&args.service_id))
        }
        "approve_definition_trust" => {
            let args: Approval = input(value)?;
            private_trust_review(
                app,
                app.approve_known_definition_trust(
                    &args.service_id,
                    args.expected_config_revision,
                    args.execution_revision,
                    &args.expected_execution,
                ),
            )
        }
        "list_execution_bindings" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Args {
                service_id: String,
                lab_id: String,
            }
            let args: Args = input(value)?;
            output(app.list_desktop_bindings(&args.lab_id, Some(&args.service_id)))
        }
        "preview_binding_change" => {
            let args: BindingPreview = input(value)?;
            output(app.preview_binding_change_as(
                args.change,
                args.expected_config_revision,
                &actor,
            ))
        }
        "submit_binding_operation" => {
            let args: Request<BindingOperationRequest> = input(value)?;
            output(app.admit_binding_operation(args.request, actor))
        }
        "list_portable_binding_requirements" => {
            let args: ScopedService = input(value)?;
            output(app.list_portable_binding_requirements_for_lab(
                &args.service_id,
                args.lab_id.as_deref().unwrap_or(DEFAULT_LAB_ID),
            ))
        }
        "preview_portable_binding" => {
            let args: Request<PortableBindingRequest> = input(value)?;
            output(app.preview_portable_binding_as(args.request, &actor))
        }
        "get_readiness_settings" => {
            let args: Service = input(value)?;
            let (policy, config_revision) = app.readiness_settings(&args.service_id)?;
            Ok(json!({"policy":policy,"configRevision":config_revision}))
        }
        "preview_readiness_settings" => {
            let args: ReadinessPreview = input(value)?;
            output(app.preview_readiness_settings_as(
                &args.service_id,
                args.policy,
                args.expected_config_revision,
                &actor,
            ))
        }
        "preview_launch_plan" => {
            let args: LaunchPlan = input(value)?;
            output(app.preview_launch_plan_details(&args.target, &args.lab_id))
        }
        _ => unreachable!(),
    })())
}

pub(crate) async fn preview_binding_switch(
    app: &HandyApplication,
    value: Value,
) -> Result<Value, AppError> {
    let args: BindingSwitch = input(value)?;
    output(
        app.preview_binding_switch(&args.instance_id, args.binding_id.as_deref())
            .await,
    )
}

pub(crate) fn actions() -> Vec<Value> {
    let project = json!({"id":"PROJECT_ID","name":"My stack","baseDir":"/existing/local/project","commandIds":[]});
    let recipe = json!({"id":"RECIPE_ID","name":"My recipe","targets":[{"kind":"command","id":"SERVICE_ID"}]});
    let describe = |action: &str,
                    description: &str,
                    example: Value,
                    required: &[&str],
                    destructive: bool| {
        let properties = example
            .as_object()
            .unwrap()
            .iter()
            .map(|(field, value)| {
                let kind = if value.is_object() {
                    "object"
                } else if value.is_array() {
                    "array"
                } else if value.is_number() {
                    "integer"
                } else {
                    "string"
                };
                (field.clone(), json!({"type":kind}))
            })
            .collect::<serde_json::Map<String, Value>>();
        json!({"action":action,"description":description,"inputExample":example,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "destructive":destructive})
    };
    vec![
        describe("get_project", "Read one exact stack, its approved root and editable service order with execution inputs withheld", json!({"id":"PROJECT_ID"}), &["id"], false),
        describe("preview_desktop_project", "Review a stack. Omit commands to preserve all existing services in commandIds order", json!({"project":project,"commands":[],"expectedConfigRevision":1}), &["project","expectedConfigRevision"], false),
        describe("preview_desktop_recipe", "Review a recipe and its exact targets", json!({"recipe":recipe,"expectedConfigRevision":1}), &["recipe","expectedConfigRevision"], false),
        describe("apply_definition", "Apply a reviewed definition with its session and revision", json!({"request":{"previewId":"PREVIEW_UUID","expectedSessionId":"SESSION_UUID","expectedConfigRevision":1,"requestId":"REQUEST_UUID"}}), &["request"], true),
        describe("save_project", "Save a stack directly while keeping its existing service IDs; use preview to remove services", json!({"project":project,"commands":[],"expectedRevision":1}), &["project","expectedRevision"], true),
        describe("delete_project", "Remove one exact stack and its definitions, with confirmation", json!({"id":"PROJECT_ID","expectedRevision":1}), &["id","expectedRevision"], true),
        describe("save_group", "Save a recipe at the current configuration revision", json!({"group":recipe,"expectedRevision":1}), &["group","expectedRevision"], true),
        describe("delete_group", "Remove one exact recipe with confirmation", json!({"id":"RECIPE_ID","expectedRevision":1}), &["id","expectedRevision"], true),
        describe("detect_commands", "Inspect a local project folder for command suggestions with shell text withheld", json!({"baseDir":"/existing/local/project"}), &["baseDir"], false),
        describe("review_definition_trust", "Read the exact execution and config revisions before approval", json!({"serviceId":"SERVICE_ID"}), &["serviceId"], false),
        describe("approve_definition_trust", "Approve the exact supplied structured execution; review legacy shell in the desktop", json!({"serviceId":"SERVICE_ID","expectedConfigRevision":1,"executionRevision":1,"expectedExecution":{"start":{"executable":"EXECUTABLE","args":[]}}}), &["serviceId","expectedConfigRevision","executionRevision","expectedExecution"], false),
        describe("list_execution_bindings", "List approved worktrees for one lab and service", json!({"labId":"default","serviceId":"SERVICE_ID"}), &["labId","serviceId"], false),
        describe("preview_binding_change", "Review a local worktree binding change", json!({"change":{"name":"Worktree","slot":"ROOT_SLOT","root":"/approved/local/worktree","git":"/usr/bin/git","environment":[]},"expectedConfigRevision":1}), &["change","expectedConfigRevision"], false),
        describe("preview_binding_switch", "Review one exact running instance and worktree selection", json!({"instanceId":"INSTANCE_ID","bindingId":"BINDING_ID"}), &["instanceId"], false),
        describe("submit_binding_operation", "Queue a reviewed worktree switch or restart", json!({"request":{"instanceId":"INSTANCE_ID","bindingId":"BINDING_ID","previewId":"PREVIEW_UUID","expectedSessionId":"SESSION_UUID","requestId":"REQUEST_UUID"}}), &["request"], true),
        describe("list_portable_binding_requirements", "List unresolved bindings and approved choices", json!({"serviceId":"SERVICE_ID","labId":"default"}), &["serviceId"], false),
        describe("preview_portable_binding", "Review linking an imported binding slot to an approved local selection", json!({"request":{"serviceId":"SERVICE_ID","slotId":"SLOT_ID","selection":{"kind":"root","rootSlot":"ROOT_SLOT"},"expectedConfigRevision":1}}), &["request"], false),
        describe("get_readiness_settings", "Read saved readiness settings for one service", json!({"serviceId":"SERVICE_ID"}), &["serviceId"], false),
        describe("preview_readiness_settings", "Review dependencies, probes and readiness policy", json!({"serviceId":"SERVICE_ID","policy":{},"expectedConfigRevision":1}), &["serviceId","policy","expectedConfigRevision"], false),
        describe("preview_launch_plan", "Review one lab's launch graph and acquisition plan", json!({"labId":"default","target":{"kind":"group","id":"RECIPE_ID"}}), &["labId","target"], false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn direct_definition_replacements_and_binding_operations_require_confirmation() {
        let descriptors = actions();
        for action in [
            "apply_definition",
            "save_project",
            "save_group",
            "submit_binding_operation",
        ] {
            let descriptor = descriptors
                .iter()
                .find(|descriptor| descriptor["action"] == action)
                .expect("action must be advertised");
            assert_eq!(descriptor["destructive"], true);
        }
    }

    #[tokio::test]
    async fn agent_project_preview_keeps_new_execution_pending() {
        let profile = std::env::temp_dir().join(format!("handy-agent-project-{}", Uuid::new_v4()));
        let workspace = profile.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let app = HandyApplication::open(profile.clone()).unwrap();
        let actor = Actor::agent();
        let project =
            json!({"id":"project","name":"Fixture","baseDir":workspace,"commandIds":["service"]});
        let service = json!({"id":"service","name":"Worker","projectId":"project","cwd":".",
            "command":"[structured process]","execution":{"start":{"executable":"fixture-command","args":[]}}});
        let call = |action, input| dispatch(&app, action, input, actor.clone()).unwrap();
        let staged = call(
            "preview_desktop_project",
            json!({"project":project,
            "commands":[service],"expectedConfigRevision":1}),
        )
        .unwrap();
        let lower_apply = serde_json::from_value(json!({"previewId":staged["previewId"],
            "expectedSessionId":staged["sessionId"], "expectedConfigRevision":staged["configRevision"],
            "requestId":Uuid::new_v4()})).unwrap();
        assert_eq!(
            app.apply_definition(lower_apply, Actor::agent())
                .unwrap_err()
                .code,
            "PREVIEW_EXPIRED"
        );
        call("apply_definition", json!({"request":{"previewId":staged["previewId"],
            "expectedSessionId":staged["sessionId"],"expectedConfigRevision":staged["configRevision"],
            "requestId":Uuid::new_v4()}})).unwrap();
        let review = call("review_definition_trust", json!({"serviceId":"service"})).unwrap();
        assert_eq!(review["approved"], false);
        assert_eq!(
            review["execution"]["start"]["executable"],
            "fixture-command"
        );
        let mut approval = json!({"serviceId":"service",
            "expectedConfigRevision":review["configRevision"],"executionRevision":review["executionRevision"]});
        assert_eq!(
            call("approve_definition_trust", approval.clone())
                .unwrap_err()
                .code,
            "INVALID_ARGUMENTS"
        );
        approval["expectedExecution"] =
            json!({"start":{"executable":"fixture-command","args":["unreviewed"]}});
        assert_eq!(
            call("approve_definition_trust", approval.clone())
                .unwrap_err()
                .code,
            "EXECUTION_REVIEW_MISMATCH"
        );
        assert_eq!(
            call("review_definition_trust", json!({"serviceId":"service"})).unwrap()["approved"],
            false
        );
        approval["expectedExecution"] = json!({"start":{"executable":"fixture-command","args":[]}});
        call("approve_definition_trust", approval).unwrap();
        let review = call("review_definition_trust", json!({"serviceId":"service"})).unwrap();
        assert_eq!(review["approved"], true);
        let renamed = call("preview_desktop_project", json!({
            "project":{"id":"project","name":"Renamed","baseDir":workspace,"commandIds":["service"]},
            "expectedConfigRevision":review["configRevision"],
        })).unwrap();
        call("apply_definition", json!({"request":{"previewId":renamed["previewId"],
            "expectedSessionId":renamed["sessionId"],"expectedConfigRevision":renamed["configRevision"],
            "requestId":Uuid::new_v4()}})).unwrap();
        let preserved = call("review_definition_trust", json!({"serviceId":"service"})).unwrap();
        assert_eq!(preserved["executionRevision"], review["executionRevision"]);
        assert_eq!(
            preserved["execution"]["start"]["executable"],
            "fixture-command"
        );
        assert_eq!(preserved["approved"], true);
        assert!(app.shutdown().await);
        drop(app);
        let _ = std::fs::remove_dir_all(profile);
    }

    async fn completed(app: &HandyApplication, id: &str) -> crate::application::Operation {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let receipt = app.operation(id).unwrap();
                if !matches!(receipt.state.as_str(), "queued" | "running") {
                    return receipt;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the fixture operation should reach a terminal state")
    }

    #[tokio::test]
    async fn full_definition_workflow_uses_exact_ids_and_preserves_omitted_execution() {
        use crate::application::{Action, OperationRequest};
        use crate::model::{TargetKind, TargetRef};

        let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let workspace = profile.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let app = HandyApplication::open(profile.clone()).unwrap();
        let actor = Actor::agent();
        let call = |action, input| {
            dispatch(&app, action, input, actor.clone()).expect("action is registered")
        };
        let apply = |staged: Value| {
            call(
                "apply_definition",
                json!({"request":{
                    "previewId":staged["previewId"],"expectedSessionId":staged["sessionId"],
                    "expectedConfigRevision":staged["configRevision"],"requestId":Uuid::new_v4()
                }}),
            )
            .unwrap()
        };
        let project = |name: &str, services: &[&str]| json!({"id":"project","name":name,"baseDir":workspace,"commandIds":services});
        let empty = call(
            "preview_desktop_project",
            json!({
                "project":project("Empty fixture",&[]),"commands":[],"expectedConfigRevision":1,
            }),
        )
        .unwrap();
        let saved = apply(empty);
        std::fs::write(
            workspace.join("package.json"),
            r#"{"scripts":{"fixture":"echo private command"}}"#,
        )
        .unwrap();
        let detected = call("detect_commands", json!({"baseDir":workspace})).unwrap();
        assert_eq!(detected[0]["name"], "fixture");
        assert_eq!(detected[0]["command"], "[legacy shell text withheld]");

        #[cfg(windows)]
        let program = json!({"executable":"powershell.exe","args":["-NoProfile","-Command","Start-Sleep -Seconds 30"]});
        #[cfg(not(windows))]
        let program = json!({"executable":"sh","args":["-c","exec sleep 30"]});

        let staged = call(
            "preview_desktop_project",
            json!({
                "project":project("Fixture",&["worker","legacy"]),
                "commands":[
                    {"id":"worker","projectId":"project","name":"Worker","cwd":".",
                     "execution":{"start":program}},
                    {"id":"legacy","projectId":"project","name":"Legacy","cwd":".",
                     "command":"synthetic private legacy shell text"}
                ],
                "expectedConfigRevision":saved["configRevision"],
            }),
        )
        .unwrap();
        let saved = apply(staged);
        let recipe = call("preview_desktop_recipe",json!({
            "recipe":{"id":"recipe","name":"Run fixture","targets":[{"kind":"command","id":"worker"}]},
            "expectedConfigRevision":saved["configRevision"],
        })).unwrap();
        apply(recipe);

        let pending = call("review_definition_trust", json!({"serviceId":"worker"})).unwrap();
        assert_eq!(pending["approved"], false);
        assert!(pending["execution"]["start"].get("args").is_none());
        assert!(
            pending["execution"]["start"]["argumentCount"]
                .as_u64()
                .unwrap()
                > 0
        );
        let legacy = call("review_definition_trust", json!({"serviceId":"legacy"})).unwrap();
        assert_eq!(legacy["execution"]["start"], "[legacy shell text withheld]");
        let baseline = call("get_project", json!({"id":"project"})).unwrap();
        assert_eq!(
            baseline["project"]["commandIds"],
            json!(["worker", "legacy"])
        );
        assert_eq!(baseline["project"]["baseDir"], json!(workspace));
        assert_eq!(
            baseline["commands"][1]["command"],
            "[legacy shell text withheld]"
        );
        assert!(!baseline
            .to_string()
            .contains("synthetic private legacy shell text"));
        assert_eq!(call("approve_definition_trust", json!({
            "serviceId":"legacy","expectedConfigRevision":legacy["configRevision"],
            "executionRevision":legacy["executionRevision"],"expectedExecution":{"start":program},
        })).unwrap_err().code, "DESKTOP_EXECUTION_REVIEW_REQUIRED");
        let approved = call(
            "approve_definition_trust",
            json!({
                "serviceId":"worker","expectedConfigRevision":pending["configRevision"],
                "executionRevision":pending["executionRevision"],
                "expectedExecution":{"start":program},
            }),
        )
        .unwrap();

        let start = app
            .submit_in_lab(
                OperationRequest {
                    request_id: Uuid::new_v4().to_string(),
                    expected_session_id: approved["sessionId"].as_str().unwrap().to_owned(),
                    target: Some(TargetRef {
                        kind: TargetKind::Group,
                        id: "recipe".into(),
                    }),
                    action: Action::Start,
                    activation_id: None,
                },
                actor.clone(),
                DEFAULT_LAB_ID,
            )
            .unwrap();
        let running = completed(&app, &start.id).await;
        assert_eq!(running.state, "succeeded");
        assert_eq!(running.actor.kind, "mcp");
        assert!(call(
            "delete_project",
            json!({"id":"project","expectedRevision":approved["configRevision"]})
        )
        .is_err());
        let stop = app
            .submit_in_lab(
                OperationRequest {
                    request_id: Uuid::new_v4().to_string(),
                    expected_session_id: running.runtime_session_id.clone(),
                    target: None,
                    action: Action::Stop,
                    activation_id: running.activation_id,
                },
                actor.clone(),
                DEFAULT_LAB_ID,
            )
            .unwrap();
        assert_eq!(completed(&app, &stop.id).await.state, "succeeded");

        let update = call(
            "preview_desktop_project",
            json!({
                "project":project("Renamed fixture",&["worker","legacy"]),
                "expectedConfigRevision":approved["configRevision"],
            }),
        )
        .unwrap();
        let saved = apply(update);
        let worker = call("review_definition_trust", json!({"serviceId":"worker"})).unwrap();
        let preserved_legacy =
            call("review_definition_trust", json!({"serviceId":"legacy"})).unwrap();
        assert_eq!(worker["approved"], true);
        assert_eq!(worker["executionRevision"], approved["executionRevision"]);
        assert_eq!(
            preserved_legacy["executionRevision"],
            legacy["executionRevision"]
        );
        assert!(app
            .project_edit_baseline("project", saved["configRevision"].as_u64().unwrap())
            .unwrap()
            .iter()
            .any(|entry| entry.id == "legacy"
                && entry.command == "synthetic private legacy shell text"));

        let baseline = call("get_project", json!({"id":"project"})).unwrap();
        let mut commands = baseline["commands"].clone();
        commands[1]["execution"] = json!({"start":program});
        let migration = call(
            "preview_desktop_project",
            json!({
                "project":baseline["project"],"commands":commands,
                "expectedConfigRevision":baseline["configRevision"],
            }),
        )
        .unwrap();
        apply(migration);
        let migrated = call("review_definition_trust", json!({"serviceId":"legacy"})).unwrap();
        assert_eq!(migrated["execution"]["kind"], "process");
        assert_eq!(migrated["approved"], false);
        let approved_migration = call("approve_definition_trust", json!({
            "serviceId":"legacy","expectedConfigRevision":migrated["configRevision"],
            "executionRevision":migrated["executionRevision"],"expectedExecution":{"start":program},
        })).unwrap();
        assert_eq!(approved_migration["approved"], true);
        let preserved_worker =
            call("review_definition_trust", json!({"serviceId":"worker"})).unwrap();
        assert_eq!(
            preserved_worker["executionRevision"],
            worker["executionRevision"]
        );
        assert_eq!(preserved_worker["approved"], true);

        let revision = approved_migration["configRevision"].as_u64().unwrap();
        call(
            "delete_group",
            json!({"id":"recipe","expectedRevision":revision}),
        )
        .unwrap();
        let empty = call(
            "delete_project",
            json!({"id":"project","expectedRevision":revision+1}),
        )
        .unwrap();
        assert_eq!(empty["projects"], json!({}));
        assert_eq!(empty["commands"], json!({}));
        assert_eq!(empty["groups"], json!({}));
        assert!(app.shutdown().await);
        crate::core_tests::close_profile(app, &profile).await;
    }
}
