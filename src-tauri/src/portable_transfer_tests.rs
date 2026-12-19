#[cfg(unix)]
#[path = "portable_image_transfer_tests.rs"]
mod portable_image_transfer_tests;

use super::{
    close_profile, command_target, connect, definition_apply_request, finished, fixture_program,
    group_target, long_running, release, start_request, wait_started, Actor, CallToolRequestParams,
    Duration, Environment, Group, HandyApplication, HandyCommand, LocalEndpoint, Operation,
    PathBuf, ProcessStatus, Project, ServiceExt, Uuid,
};
use crate::approved_endpoints::{EndpointApproval, EndpointScheme, SaveApprovedEndpointRequest};
use crate::bindings::{BindingChangeRequest, BindingEnvironment};
use crate::definitions::{DefinitionChange, LocalExecution, ProcessExecution};
use crate::dependency_graph::{
    DependencyCondition, DependencyEdge, ReadinessPolicy, ReadinessProbe,
};
use crate::portable::{PortableBindingRequest, PortableBundle, PortableImportApplied, SlotKind};
use crate::readiness_scheduler::NodePhase;
use rmcp::service::{RoleClient, RunningService};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const PROJECT_NAME: &str = "Transfer fixture stack";
const AUTHOR_ROOT: &str = "author-private-checkout";
const AUTHOR_TOKEN: &str = "fixture-author-value-only-on-original-machine";
const AUTHOR_REF: &str = "PORTABLE_AUTHOR_TOKEN";
const AUTHOR_ARG: &str = "fixture-author-launch-argument-only";
const AUTHOR_HEALTH: &str = "/author-private-health";
const RECIPIENT_REF: &str = "PORTABLE_RECIPIENT_TOKEN";
const RECIPIENT_TOKEN: &str = "fixture-recipient-value-only-on-new-machine";

type Client = RunningService<RoleClient, ()>;

async fn automation(app: Arc<HandyApplication>, directory: &Path) -> (LocalEndpoint, Client) {
    let endpoint = LocalEndpoint::start(app, directory).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    let client = ()
        .serve(
            connect(&PathBuf::from(status.connection_file))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    (endpoint, client)
}

async fn tool(client: &Client, name: &'static str, arguments: Value) -> (bool, Value) {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(arguments.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    (
        result.is_error == Some(true),
        result.structured_content.unwrap(),
    )
}

fn profile(token_name: &str, token: &str) -> (PathBuf, Arc<HandyApplication>) {
    let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
    let mut values: std::collections::BTreeMap<_, _> = [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TMP",
        "TEMP",
        "USERPROFILE",
        "HOME",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect();
    values.insert(token_name.into(), token.into());
    #[cfg(unix)]
    values.insert("SHELL".into(), "/bin/sh".into());
    let app = HandyApplication::with_environment(
        directory.clone(),
        Arc::new(Environment::from_values(values)),
    )
    .unwrap();
    (directory, app)
}

fn git_executable() -> PathBuf {
    let path = std::env::var_os("PATH").expect("CI provides Git on PATH");
    let executable = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::split_paths(&path)
        .map(|folder| folder.join(executable))
        .find(|path| path.is_file())
        .expect("CI provides Git on PATH")
        .canonicalize()
        .unwrap()
}

fn checkout(git: &Path, root: &Path, fixture: &str) -> String {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("README"), fixture).unwrap();
    let run = |arguments: &[&str]| {
        let mut process = Command::new(git);
        process
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args(["-c", "core.hooksPath=.git/disabled-hooks"])
            .args(arguments)
            .current_dir(root);
        #[cfg(windows)]
        for key in ["SystemRoot", "PATH", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                process.env(key, value);
            }
        }
        let output = process.output().unwrap();
        assert!(
            output.status.success(),
            "Git fixture {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["init", "--quiet"]);
    run(&["add", "README"]);
    run(&[
        "-c",
        "user.name=Handy fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--quiet",
        "-m",
        fixture,
    ]);
    run(&["rev-parse", "HEAD"]).trim().into()
}

fn command(project: &str, id: &str, name: &str) -> HandyCommand {
    HandyCommand {
        id: id.into(),
        project_id: project.into(),
        name: name.into(),
        command: long_running(id),
        cwd: ".".into(),
        stop_command: None,
        status_command: None,
    }
}

fn project(id: &str, root: &Path) -> Project {
    Project {
        id: id.into(),
        name: PROJECT_NAME.into(),
        base_dir: root.to_string_lossy().into_owned(),
        command_ids: Vec::new(),
    }
}

fn set_process(app: &HandyApplication, id: &str, marker: &str, additional_arg: Option<&str>) {
    let mut start = fixture_program(
        &format!("printf 'started\\n' >> {marker}.starts; sleep 300"),
        &format!("Add-Content -Path '{marker}.starts' -Value 'started'; Start-Sleep -Seconds 300"),
    );
    #[cfg(windows)]
    {
        let system_root = std::env::var_os("SystemRoot").expect("Windows provides SystemRoot");
        start.executable = PathBuf::from(system_root)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe")
            .to_string_lossy()
            .into_owned();
    }
    if let Some(value) = additional_arg {
        start.args.push(value.into());
    }
    let preview = app
        .preview_definition(
            DefinitionChange::Service {
                id: Some(id.into()),
                project_id: None,
                name: None,
                cwd: None,
                root_slot: None,
                required_bindings: None,
                execution: Some(ProcessExecution {
                    start,
                    status: None,
                    cleanup: None,
                }),
            },
            Actor::desktop(),
        )
        .unwrap();
    app.apply_definition(definition_apply_request(&preview), Actor::desktop())
        .unwrap();
}

fn set_worktree(
    app: &HandyApplication,
    service_id: &str,
    project_id: &str,
    worktree: &Path,
    git: &Path,
    head: &str,
    token_ref: &str,
) {
    let preview = app
        .preview_binding_change(
            BindingChangeRequest {
                id: None,
                name: "Fixture approved checkout".into(),
                slot: project_id.into(),
                root: worktree.into(),
                git: git.into(),
                expected_head: Some(head.into()),
                environment: vec![BindingEnvironment {
                    key: "SERVICE_TOKEN".into(),
                    value: None,
                    credential_ref: Some(token_ref.into()),
                }],
                service_id: Some(service_id.into()),
                recipe_id: None,
            },
            app.snapshot().config_revision,
        )
        .unwrap();
    app.apply_definition(definition_apply_request(&preview), Actor::desktop())
        .unwrap();
}

fn set_policy(app: &HandyApplication, id: &str, policy: ReadinessPolicy) {
    let preview = app
        .preview_readiness_settings(id, policy, app.snapshot().config_revision)
        .unwrap();
    app.apply_definition(definition_apply_request(&preview), Actor::desktop())
        .unwrap();
}

fn approve_endpoint(app: &HandyApplication, port: u16, path: &str) -> String {
    app.save_approved_endpoint(SaveApprovedEndpointRequest {
        endpoint: EndpointApproval {
            id: None,
            name: "Fixture observation".into(),
            scheme: EndpointScheme::Http,
            host: "127.0.0.1".into(),
            port,
            path: path.into(),
        },
        expected_config_revision: app.snapshot().config_revision,
    })
    .unwrap()
    .id
}

fn link_slot(app: &HandyApplication, service_id: &str, kind: SlotKind) {
    let view = app.list_portable_binding_requirements(service_id).unwrap();
    let requirement = view
        .requirements
        .into_iter()
        .find(|row| row.slot.kind == kind)
        .unwrap();
    assert!(!requirement.resolved);
    assert_eq!(requirement.choices.len(), 1);
    let preview = app
        .preview_portable_binding(PortableBindingRequest {
            service_id: service_id.into(),
            slot_id: requirement.slot.id,
            selection: requirement.choices.into_iter().next().unwrap().selection,
            expected_config_revision: view.config_revision,
        })
        .unwrap();
    app.apply_definition(definition_apply_request(&preview), Actor::desktop())
        .unwrap();
}

#[tokio::test]
async fn portable_transfer_rebinds_a_nested_stack_and_preserves_neighboring_owners() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    let http = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(stream);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            observed.fetch_add(1, Ordering::Relaxed);
            assert!(line.starts_with("HEAD /recipient-fixture-health HTTP/"));
            loop {
                line.clear();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
    });

    let git = git_executable();
    let (source, author) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let author_root = source.join(AUTHOR_ROOT);
    let author_head = checkout(&git, &author_root, "author fixture checkout");
    author
        .save_project(
            project("author-project-id", &author_root),
            vec![
                command("author-project-id", "author-api-id", "Fixture API"),
                command("author-project-id", "author-worker-id", "Fixture worker"),
                command(
                    "author-project-id",
                    "author-remote-id",
                    "Fixture remote observation",
                ),
            ],
            author.snapshot().config_revision,
        )
        .unwrap();
    set_process(&author, "author-api-id", "author-api", Some(AUTHOR_ARG));
    set_worktree(
        &author,
        "author-api-id",
        "author-project-id",
        &author_root,
        &git,
        &author_head,
        AUTHOR_REF,
    );
    let author_endpoint = approve_endpoint(&author, port, AUTHOR_HEALTH);
    set_policy(
        &author,
        "author-remote-id",
        ReadinessPolicy {
            probe: Some(ReadinessProbe::Remote {
                endpoint_id: author_endpoint.clone(),
            }),
            ..ReadinessPolicy::default()
        },
    );
    set_policy(
        &author,
        "author-api-id",
        ReadinessPolicy {
            dependencies: vec![
                DependencyEdge {
                    service_id: "author-worker-id".into(),
                    condition: DependencyCondition::Started,
                },
                DependencyEdge {
                    service_id: "author-remote-id".into(),
                    condition: DependencyCondition::Ready,
                },
            ],
            ..ReadinessPolicy::default()
        },
    );
    for (id, name, target) in [
        (
            "author-inner-id",
            AUTHOR_TOKEN,
            command_target("author-api-id"),
        ),
        (
            "author-stack-id",
            "Fixture stack",
            group_target("author-inner-id"),
        ),
    ] {
        author
            .save_group(
                Group {
                    id: id.into(),
                    name: name.into(),
                    targets: vec![target],
                },
                author.snapshot().config_revision,
            )
            .unwrap();
    }

    let (source_endpoint, source_client) = automation(author.clone(), &source).await;
    let (failed, exported) = tool(
        &source_client,
        "handy_recipe_export",
        json!({"target":{"kind":"recipe","id":"author-stack-id"}}),
    )
    .await;
    assert!(!failed, "{exported}");
    assert!(exported["omissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| { entry["message"] == "A local display label was omitted" }));
    let bundle_json = exported["bundle"].to_string();
    let bundle = PortableBundle::parse(bundle_json.as_bytes()).unwrap();
    assert_eq!(bundle.projects.len(), 1);
    assert_eq!(bundle.recipes.len(), 2);
    assert_eq!(bundle.services.len(), 3);
    for private in [
        AUTHOR_ROOT,
        AUTHOR_TOKEN,
        AUTHOR_REF,
        AUTHOR_ARG,
        AUTHOR_HEALTH,
        "author-project-id",
        "author-api-id",
        "author-worker-id",
        "author-remote-id",
        git.to_str().unwrap(),
        &author_head,
        &author_endpoint,
    ] {
        assert!(
            !exported.to_string().contains(private),
            "export retained fixture private data"
        );
    }
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert!(!author_root.join("author-api.starts").exists());
    source_client.cancel().await.unwrap();
    drop(source_endpoint);

    let (recipient, app) = profile(RECIPIENT_REF, RECIPIENT_TOKEN);
    assert!(app.snapshot().config.projects.is_empty());
    let recipient_root = recipient.join("recipient-project");
    std::fs::create_dir(&recipient_root).unwrap();
    let recipient_tree = recipient.join("recipient-checkout");
    let recipient_head = checkout(&git, &recipient_tree, "recipient fixture checkout");
    assert_ne!(author_head, recipient_head);
    // An unrelated project deliberately has the same name as the import.
    app.save_project(
        project("neighbor-project", &recipient),
        vec![command("neighbor-project", "neighbor", "Neighbor")],
        app.snapshot().config_revision,
    )
    .unwrap();
    let neighbor = app
        .submit(
            start_request(&app, command_target("neighbor")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&app, &neighbor).await.state, "succeeded");
    let neighbor_generation = app.runtime.entry("neighbor").generation_id.unwrap();

    let (endpoint, client) = automation(app.clone(), &recipient).await;
    let preview_args = json!({"bundleJson":bundle_json});
    let (failed, denied) = tool(&client, "handy_recipe_import_preview", preview_args.clone()).await;
    assert!(failed);
    assert_eq!(denied["error"]["code"], "DEFINITION_EDITS_DISABLED");
    endpoint.set_definition_edits(true).unwrap();
    let (failed, preview) = tool(&client, "handy_recipe_import_preview", preview_args).await;
    assert!(!failed, "{preview}");
    assert_eq!(
        preview["additions"].as_array().unwrap().len(),
        bundle.projects.len() + bundle.services.len() + bundle.recipes.len() + bundle.slots.len()
    );
    assert_eq!(
        preview["missingBindings"].as_array().unwrap().len(),
        bundle.slots.len()
    );
    assert_eq!(app.snapshot().config.projects.len(), 1);
    let apply_args = json!({
        "previewId":preview["previewId"],
        "expectedSessionId":preview["sessionId"],
        "expectedConfigRevision":preview["configRevision"],
        "requestId":Uuid::new_v4().to_string(),
    });
    let (failed, applied) = tool(&client, "handy_recipe_import_apply", apply_args.clone()).await;
    assert!(!failed, "{applied}");
    assert_eq!(
        tool(&client, "handy_recipe_import_apply", apply_args).await,
        (false, applied.clone())
    );
    let receipt: PortableImportApplied = serde_json::from_value(applied).unwrap();
    let stack = &receipt.mapping[&bundle.entry.id];
    let project_id = &receipt.mapping[&bundle.projects[0].id];
    let service = |name: &str| {
        &receipt.mapping[&bundle
            .services
            .iter()
            .find(|row| row.name == name)
            .unwrap()
            .id]
    };
    let api = service("Fixture API");
    let worker = service("Fixture worker");
    let remote = service("Fixture remote observation");
    assert_ne!(project_id, "neighbor-project");
    assert!(app.snapshot().config.projects[project_id]
        .base_dir
        .is_empty());
    assert!(app.list_approved_endpoints().is_empty());
    assert!(app.list_bindings("default", Some(api)).unwrap().is_empty());
    for id in [api, worker, remote] {
        let review = app.review_definition_trust(id).unwrap();
        assert!(matches!(review.execution, LocalExecution::Unresolved));
        assert!(!review.approved);
    }
    assert!(app
        .submit(start_request(&app, group_target(stack)), Actor::desktop())
        .is_err());
    app.reconcile().await;
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert!(!recipient_tree.join("recipient-api.starts").exists());
    assert_eq!(
        app.runtime.entry("neighbor").generation_id.as_deref(),
        Some(neighbor_generation.as_str())
    );

    let current = app.snapshot();
    let commands = current.config.projects[project_id]
        .command_ids
        .iter()
        .map(|id| current.config.commands[id].clone())
        .collect();
    app.save_project(
        project(project_id, &recipient_root),
        commands,
        current.config_revision,
    )
    .unwrap();
    set_process(&app, api, "recipient-api", None);
    set_process(&app, worker, "recipient-worker", None);
    set_worktree(
        &app,
        api,
        project_id,
        &recipient_tree,
        &git,
        &recipient_head,
        RECIPIENT_REF,
    );
    link_slot(&app, api, SlotKind::Worktree);
    link_slot(&app, api, SlotKind::Environment);
    let recipient_endpoint = approve_endpoint(&app, port, "/recipient-fixture-health");
    assert_ne!(author_endpoint, recipient_endpoint);
    set_policy(
        &app,
        remote,
        ReadinessPolicy {
            probe: Some(ReadinessProbe::Remote {
                endpoint_id: recipient_endpoint,
            }),
            ..ReadinessPolicy::default()
        },
    );
    link_slot(&app, remote, SlotKind::ApprovedEndpoint);
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert!(app
        .submit(start_request(&app, group_target(stack)), Actor::desktop())
        .is_err());
    for id in [api, worker] {
        let review = app.review_definition_trust(id).unwrap();
        assert!(!review.approved);
        app.approve_definition_trust(id, review.config_revision, review.execution_revision)
            .unwrap();
    }
    let graph = app
        .preview_launch_plan(&group_target(stack), "default")
        .unwrap();
    assert_eq!(graph.nodes.len(), bundle.services.len());
    assert_eq!(graph.edges.len(), 2);
    assert!(graph.edges.iter().any(|edge| edge.service_id == *api
        && edge.prerequisite == *remote
        && edge.condition == DependencyCondition::Ready));
    assert!(graph.edges.iter().any(|edge| edge.service_id == *api
        && edge.prerequisite == *worker
        && edge.condition == DependencyCondition::Started));

    let start = app
        .submit(start_request(&app, group_target(stack)), Actor::desktop())
        .unwrap();
    let launched = finished(&app, &start).await;
    assert_eq!(launched.state, "succeeded", "{:?}", launched.error);
    assert!(launched
        .readiness
        .iter()
        .any(|node| node.service_id == *remote && node.phase == NodePhase::Ready));
    wait_started(&recipient_tree, "recipient-api").await;
    wait_started(&recipient_root, "recipient-worker").await;
    assert_eq!(
        app.runtime.entry(api).worktree.unwrap().revision,
        recipient_head
    );
    assert!(!app.runtime.entry(remote).managed);
    let worker_generation = app.runtime.entry(worker).generation_id.unwrap();
    let (failed, extra) = tool(
        &client,
        "handy_start",
        json!({
            "requestId":Uuid::new_v4().to_string(),
            "expectedSessionId":app.changes.session_id,
            "target":{"kind":"command","id":worker},
        }),
    )
    .await;
    assert!(!failed, "{extra}");
    let extra: Operation = serde_json::from_value(extra).unwrap();
    assert_eq!(finished(&app, &extra).await.state, "succeeded");
    let calls = requests.load(Ordering::Relaxed);
    assert!(calls > 0);
    assert_eq!(
        release(
            &app,
            start.activation_id.as_deref().unwrap(),
            Actor::desktop()
        )
        .await
        .state,
        "succeeded"
    );
    assert_eq!(
        app.runtime.entry(worker).generation_id.as_deref(),
        Some(worker_generation.as_str())
    );
    assert_eq!(app.runtime.entry(worker).status, ProcessStatus::Running);
    assert_eq!(
        std::fs::read_to_string(recipient_root.join("recipient-worker.starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        app.runtime.entry("neighbor").generation_id.as_deref(),
        Some(neighbor_generation.as_str())
    );
    assert_eq!(requests.load(Ordering::Relaxed), calls);
    let (failed, stopped) = tool(
        &client,
        "handy_stop",
        json!({
            "requestId":Uuid::new_v4().to_string(),
            "expectedSessionId":app.changes.session_id,
            "activationId":extra.activation_id,
        }),
    )
    .await;
    assert!(!failed, "{stopped}");
    let stopped: Operation = serde_json::from_value(stopped).unwrap();
    assert_eq!(finished(&app, &stopped).await.state, "succeeded");
    assert_eq!(app.runtime.entry(worker).status, ProcessStatus::Stopped);
    assert_eq!(app.runtime.entry("neighbor").status, ProcessStatus::Running);
    assert_eq!(
        release(
            &app,
            neighbor.activation_id.as_deref().unwrap(),
            Actor::desktop()
        )
        .await
        .state,
        "succeeded"
    );
    client.cancel().await.unwrap();
    drop(endpoint);
    http.abort();
    close_profile(app, &recipient).await;
    close_profile(author, &source).await;
}

#[cfg(unix)]
#[tokio::test]
async fn default_restore_pins_both_start_paths_and_rejects_checkout_drift() {
    use crate::application::{LabRestoreApply, LabRestoreRequest};
    use crate::dependency_graph::ReadinessTiming;
    use crate::instance::DEFAULT_LAB_ID;
    use crate::lab_isolation::lab_snapshots::VersionReference;

    for readiness in [false, true] {
        let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
        let git = git_executable();
        let configured = directory.join("configured-checkout");
        let restored = directory.join("restored-checkout");
        checkout(&git, &configured, "configured checkout");
        let revision = checkout(&git, &restored, "restored checkout");
        app.save_project(
            project("fixture", &directory),
            vec![command("fixture", "api", "API")],
            app.snapshot().config_revision,
        )
        .unwrap();
        set_process(&app, "api", "../exact-default", None);
        for (id, root, service_id) in [
            ("configured", configured, Some("api".into())),
            ("restored", restored.clone(), None),
        ] {
            let preview = app
                .preview_binding_change(
                    BindingChangeRequest {
                        id: Some(id.into()),
                        name: id.into(),
                        slot: "fixture".into(),
                        root,
                        git: git.clone(),
                        expected_head: None,
                        environment: Vec::new(),
                        service_id,
                        recipe_id: None,
                    },
                    app.snapshot().config_revision,
                )
                .unwrap();
            app.apply_definition(definition_apply_request(&preview), Actor::desktop())
                .unwrap();
        }
        if readiness {
            set_policy(
                &app,
                "api",
                ReadinessPolicy {
                    timing: ReadinessTiming {
                        deadline_ms: 20_000,
                        ..ReadinessTiming::default()
                    },
                    ..ReadinessPolicy::default()
                },
            );
        }
        let mut snapshot = app.snapshot_lab(DEFAULT_LAB_ID).unwrap();
        snapshot.services.get_mut("api").unwrap().desired = VersionReference::Worktree {
            binding_id: "restored".into(),
            revision: revision.clone(),
            dirty: false,
        };
        let review = app
            .preview_lab_restore(LabRestoreRequest {
                lab_id: DEFAULT_LAB_ID.into(),
                expected_session_id: app.changes.session_id.clone(),
                snapshot,
                selected_service_ids: ["api".into()].into_iter().collect(),
            })
            .await
            .unwrap();
        assert!(review.blockers.is_empty(), "{:?}", review.blockers);
        app.apply_lab_restore(LabRestoreApply {
            lab_id: DEFAULT_LAB_ID.into(),
            expected_session_id: app.changes.session_id.clone(),
            preview_id: review.preview_id,
        })
        .await
        .unwrap();

        let started = app
            .submit(start_request(&app, command_target("api")), Actor::desktop())
            .unwrap();
        let outcome = finished(&app, &started).await;
        assert_eq!(outcome.state, "succeeded", "{:?}", outcome.error);
        assert_eq!(!outcome.readiness.is_empty(), readiness);
        let evidence = app.runtime.entry("api").worktree.unwrap();
        assert_eq!(evidence.binding_id, "restored");
        assert_eq!(evidence.revision, revision);
        assert!(!evidence.dirty);
        assert_eq!(
            release(
                &app,
                outcome.activation_id.as_deref().unwrap(),
                Actor::desktop(),
            )
            .await
            .state,
            "succeeded"
        );

        assert_ne!(checkout(&git, &restored, "new checkout HEAD"), revision);
        let rejected = app
            .submit(start_request(&app, command_target("api")), Actor::desktop())
            .unwrap();
        let outcome = finished(&app, &rejected).await;
        assert_eq!(outcome.state, "failed");
        assert_eq!(outcome.error.unwrap().code, "BINDING_CHANGED");
        assert!(!app.runtime.entry("api").managed);
        close_profile(app, &directory).await;
    }
}

#[tokio::test]
async fn binding_retarget_rechecks_cross_lab_claims_after_preview() {
    use crate::application::LabProcessBindingRequest;
    use crate::instance::DEFAULT_LAB_ID;
    use crate::lab_isolation::lab_records::LabCreateRequest;
    use crate::lab_isolation::process_settings::LabProcessBinding;

    let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let git = git_executable();
    app.save_project(
        project("fixture", &directory),
        vec![command("fixture", "api", "API")],
        app.snapshot().config_revision,
    )
    .unwrap();
    set_process(&app, "api", "unused", None);
    let binding = |id: &str, root: &str| BindingChangeRequest {
        id: Some(id.into()),
        name: id.into(),
        slot: "fixture".into(),
        root: directory.join(root),
        git: git.clone(),
        expected_head: None,
        environment: Vec::new(),
        service_id: None,
        recipe_id: None,
    };
    for id in ["left", "right", "future"] {
        std::fs::create_dir(directory.join(id)).unwrap();
        let preview = app
            .preview_binding_change(binding(id, id), app.snapshot().config_revision)
            .unwrap();
        app.apply_definition(definition_apply_request(&preview), Actor::desktop())
            .unwrap();
    }
    let create_lab = |name: &str| {
        app.create_lab(LabCreateRequest {
            name: name.into(),
            expected_session_id: app.changes.session_id.clone(),
            request_id: Uuid::new_v4().to_string(),
        })
        .unwrap()
    };
    let configure = |lab_id: &str, binding_id: &str| {
        app.configure_lab_process(LabProcessBindingRequest {
            lab_id: lab_id.into(),
            service_id: "api".into(),
            expected_session_id: app.changes.session_id.clone(),
            expected_manifest_revision: app.lab_resource_manifest(lab_id).unwrap().revision,
            binding: LabProcessBinding {
                worktree_binding_id: binding_id.into(),
                data_variable: "FIXTURE_DATA".into(),
                ports: Vec::new(),
                dependency_ports: Vec::new(),
            },
        })
        .unwrap();
    };
    let left = create_lab("Left");
    let right = create_lab("Right");
    configure(&left.lab_id, "left");
    configure(&right.lab_id, "right");

    let conflict = app
        .preview_binding_change(binding("left", "right"), app.snapshot().config_revision)
        .unwrap_err();
    assert_eq!(conflict.code, "LAB_RESOURCE_CONFLICT");

    let preview = app
        .preview_binding_change(binding("left", "future"), app.snapshot().config_revision)
        .unwrap();
    configure(&right.lab_id, "future");
    let conflict = app
        .apply_definition(definition_apply_request(&preview), Actor::desktop())
        .unwrap_err();
    assert_eq!(conflict.code, "LAB_RESOURCE_CONFLICT");
    assert_eq!(
        app.inspect_desktop_binding(DEFAULT_LAB_ID, "left")
            .unwrap()
            .root,
        Some(directory.join("left").canonicalize().unwrap()),
    );
    close_profile(app, &directory).await;
}
