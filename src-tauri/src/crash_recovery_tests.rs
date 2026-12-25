use super::*;
use crate::application::{LabCleanupApply, LabCleanupRequest};
use crate::core_tests::shutdown_owner;
use crate::execution_bindings::image_catalog_app::{
    ImageCandidateRecord, ImageCatalogScope, ImageEvidence, ImagePreviewRequest, ImageSwitchRequest,
};

const SERVICE: &str = "recovery-api";

async fn setup(directory: &Path, app: &HandyApplication) -> DockerFixture {
    let docker = DockerFixture::new(directory, "engine", "portable_cached");
    app.save_project(
        project("recovery", directory),
        vec![command("recovery", SERVICE, "Container")],
        app.snapshot().config_revision,
    )
    .unwrap();
    docker
        .bind(
            app,
            SERVICE,
            ImageArtifactRef::Local {
                image_id: image_id("1"),
                platform: PLATFORM.into(),
                exact_build: None,
            },
        )
        .await;
    docker
}

// The engine writes its state independently of Handy. Pause at a deterministic
// Docker boundary so the parent can kill the disposable owner without shutdown.
#[tokio::test]
async fn interrupted_owner_child() {
    let Some(directory) = std::env::var_os("HANDY_TEST_INTERRUPTED_PROFILE").map(PathBuf::from)
    else {
        return;
    };
    let app = HandyApplication::open(directory.clone()).unwrap();
    let phase = std::env::var("HANDY_TEST_INTERRUPTED_PHASE").unwrap();
    if phase == "process" {
        std::fs::create_dir(directory.join("engine")).unwrap();
        let mut service = command("recovery", SERVICE, "Local process");
        service.command = "touch engine/interrupt; sleep 1".into();
        let mut unrelated = command("recovery", "healthy", "Independent process");
        unrelated.command = "exit 0".into();
        app.save_project(
            project("recovery", &directory),
            vec![service, unrelated],
            app.snapshot().config_revision,
        )
        .unwrap();
        app.submit(
            start_request(&app, command_target(SERVICE)),
            Actor::desktop(),
        )
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        panic!("missed process interruption");
    }
    let docker = setup(&directory, &app).await;
    let script = include_str!("execution_bindings/docker_lifecycle_fixture.py");
    let hook = match phase.as_str() {
        "launch" => "    print(container_id)",
        "cleanup" => "    del containers[args[3]]",
        _ => "    container = containers.get(args[5])",
    };
    let condition = if phase == "switch" {
        "containers.get(args[5], {}).get('Image') == old"
    } else {
        "True"
    };
    let script = script.replace(&format!("\n{hook}"), &format!("\n    if {condition}:\n        (root / 'interrupt').touch()\n        for _ in range(500):\n            if not (root / 'interrupt').exists(): break\n            time.sleep(0.01)\n        sys.exit(1)\n{hook}"));
    std::fs::write(&docker.executable, script).unwrap();
    if phase == "switch" {
        docker
            .bind(
                &app,
                SERVICE,
                ImageArtifactRef::Published {
                    repository: REPOSITORY.into(),
                    digest: image_id("3"),
                    platform: PLATFORM.into(),
                },
            )
            .await;
        let (binding, revision) = app.desktop_container_binding(SERVICE).unwrap();
        let mut binding = binding.unwrap();
        binding.candidates.push(ImageCandidateRecord {
            candidate_id: "alternate".into(),
            source_id: "fixture".into(),
            pull_request: None,
            commit: None,
            tag: None,
            recorded_at: 1,
            evidence: ImageEvidence::InspectedLocalImage,
            artifact: Some(ImageArtifactRef::Local {
                image_id: image_id("1"),
                platform: PLATFORM.into(),
                exact_build: None,
            }),
        });
        app.save_container_binding(SERVICE, Some(binding), revision)
            .await
            .unwrap();
    }
    let started = app
        .submit(
            start_request(&app, command_target(SERVICE)),
            Actor::desktop(),
        )
        .unwrap();
    if phase == "switch" {
        assert_eq!(finished(&app, &started).await.state, "succeeded");
        let preview = app
            .preview_image_switch(
                ImagePreviewRequest {
                    scope: ImageCatalogScope {
                        lab_id: "default".into(),
                        service_id: SERVICE.into(),
                    },
                    candidate_id: Some("alternate".into()),
                    restore: false,
                    pull_requested: false,
                    expected_session_id: app.changes.session_id.clone(),
                },
                Actor::agent(),
            )
            .await
            .unwrap();
        std::fs::write(docker.root.join("switch-ready"), []).unwrap();
        let switched = app
            .admit_image_operation(
                ImageSwitchRequest {
                    preview_id: preview.preview_id,
                    expected_session_id: app.changes.session_id.clone(),
                    request_id: Uuid::new_v4().to_string(),
                },
                Actor::agent(),
                false,
            )
            .unwrap();
        let receipt = finished(&app, &switched).await;
        panic!(
            "switch completed before interruption: {:?}",
            receipt.results
        );
    } else if phase == "cleanup" {
        assert_eq!(finished(&app, &started).await.state, "succeeded");
        let _ = release(
            &app,
            started.activation_id.as_deref().unwrap(),
            Actor::desktop(),
        )
        .await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    panic!("missed interruption");
}

async fn crash(phase: &str) -> (PathBuf, DockerFixture) {
    let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
    let root = directory.join("engine");
    let executable = root.join("docker-fixture");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "crash_recovery_tests::interrupted_owner_child",
            "--nocapture",
        ])
        .env("HANDY_TEST_INTERRUPTED_PROFILE", &directory)
        .env("HANDY_TEST_INTERRUPTED_PHASE", phase)
        .spawn()
        .unwrap();
    // The switch fixture first starts a container and prepares a preview.
    // Begin the crash-hook deadline after this separate setup.
    let ready = phase != "switch" || wait_for_marker(&mut child, &root.join("switch-ready")).await;
    let interrupted = ready && wait_for_marker(&mut child, &root.join("interrupt")).await;
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(
        ready,
        "{phase} setup did not reach an admissible preview ({status})"
    );
    assert!(interrupted, "missed {phase} hook ({status})");
    std::fs::remove_file(root.join("interrupt")).unwrap();
    std::fs::write(
        &executable,
        include_str!("execution_bindings/docker_lifecycle_fixture.py"),
    )
    .unwrap();
    (directory, DockerFixture { root, executable })
}

async fn wait_for_marker(child: &mut std::process::Child, marker: &Path) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !marker.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before {}",
            marker.file_name().unwrap().to_string_lossy()
        );
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    true
}

#[tokio::test]
async fn crash_recovery_reviews_twice_without_adoption_or_replay() {
    for (phase, expected) in [
        ("ack", "exactRunning"),
        ("switch", "exactRunning"),
        ("cleanup", "exactStopped"),
        ("launch", "unknownIdentity"),
        ("missing", "missing"),
        ("foreign", "changed"),
    ] {
        let (directory, docker) = crash(phase).await;
        let file = docker.root.join("state");
        if phase == "missing" {
            std::fs::write(&file, "{}").unwrap();
        }
        if phase == "foreign" {
            let mut state: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            state.as_object_mut().unwrap().values_mut().next().unwrap()["Config"]["Labels"]
                ["io.handy.generation"] = "foreign".into();
            std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        }
        let before = std::fs::read(&file).unwrap();
        let calls = docker.calls().len();
        for attempt in 0..2 {
            let app = HandyApplication::open(directory.clone()).unwrap();
            assert_eq!(
                app.submit(
                    start_request(&app, command_target(SERVICE)),
                    Actor::desktop()
                )
                .unwrap_err()
                .code,
                "RECOVERY_REQUIRED"
            );
            let review = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let snapshot =
                        serde_json::to_value(app.inspect_lab_resources("default").unwrap())
                            .unwrap();
                    let row = &snapshot["resources"]["recovery"][0];
                    if row["observation"] != "checking" {
                        break row.clone();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(review["observation"], expected, "{phase}");
            assert_eq!(review["serviceId"], SERVICE);
            assert_eq!(std::fs::read(&file).unwrap(), before);
            assert!(!docker.calls()[calls..]
                .iter()
                .any(|args| args[0] == "container"
                    && matches!(args[1].as_str(), "run" | "rm" | "stop")));
            if attempt == 0 {
                shutdown_owner(app, &directory).await;
                continue;
            }
            let session = app.changes.session_id.clone();
            let preview = app
                .preview_lab_cleanup(LabCleanupRequest {
                    lab_id: "default".into(),
                    expected_session_id: session.clone(),
                    include_durable_data: false,
                })
                .unwrap();
            app.apply_lab_cleanup(LabCleanupApply {
                lab_id: "default".into(),
                expected_session_id: session,
                preview_id: preview.preview_id,
                durable_data_confirmed: false,
            })
            .await
            .unwrap();
            if matches!(phase, "launch" | "foreign") {
                assert_eq!(std::fs::read(&file).unwrap(), before);
                assert!(app
                    .submit(
                        start_request(&app, command_target(SERVICE)),
                        Actor::desktop()
                    )
                    .is_err());
            } else {
                for _ in 0..2 {
                    let started = app
                        .submit(
                            start_request(&app, command_target(SERVICE)),
                            Actor::desktop(),
                        )
                        .unwrap();
                    assert_eq!(finished(&app, &started).await.state, "succeeded");
                    assert_eq!(
                        release(
                            &app,
                            started.activation_id.as_deref().unwrap(),
                            Actor::desktop()
                        )
                        .await
                        .state,
                        "succeeded"
                    );
                    assert!(
                        app.lab_resource_manifest("default")
                            .unwrap()
                            .resources
                            .len()
                            <= 1
                    );
                }
            }
            close_profile(app, &directory).await;
        }
    }
}

#[tokio::test]
async fn interrupted_host_process_requires_scoped_review_and_never_reuses_pid() {
    let (directory, _) = crash("process").await;
    for attempt in 0..2 {
        let app = HandyApplication::open(directory.clone()).unwrap();
        let snapshot = serde_json::to_value(app.inspect_lab_resources("default").unwrap()).unwrap();
        let review = &snapshot["resources"]["recovery"][0];
        assert_eq!(review["observation"], "processUnknown");
        assert_eq!(review["serviceId"], SERVICE);
        assert_eq!(
            app.submit(start_request(&app, command_target(SERVICE)), Actor::agent())
                .unwrap_err()
                .code,
            "RECOVERY_REQUIRED"
        );
        let healthy = app
            .submit(
                start_request(&app, command_target("healthy")),
                Actor::agent(),
            )
            .unwrap();
        finished(&app, &healthy).await;
        if attempt == 0 {
            shutdown_owner(app, &directory).await;
            continue;
        }
        let claim = review["resourceId"].as_str().unwrap();
        let revision = snapshot["resources"]["manifestRevision"].as_u64().unwrap();
        assert!(app
            .confirm_process_stopped("default", claim, "expired-session", revision)
            .is_err());
        app.confirm_process_stopped("default", claim, &app.changes.session_id, revision)
            .unwrap();
        assert!(app
            .confirm_process_stopped("default", claim, &app.changes.session_id, revision)
            .is_err());
        let snapshot = serde_json::to_value(app.inspect_lab_resources("default").unwrap()).unwrap();
        assert!(snapshot["resources"].get("recovery").is_none());
        close_profile(app, &directory).await;
    }
}

#[tokio::test]
async fn recovery_control_requires_full_access_and_reviewed_scope() {
    use serde_json::json;
    let (directory, _) = crash("process").await;
    let app = HandyApplication::open(directory.clone()).unwrap();
    let (endpoint, client) = super::super::automation(app.clone(), &directory).await;
    let invoke = |action: &str, input: serde_json::Value, confirm: bool| {
        super::super::tool(
            &client,
            "handy_control",
            json!({"action":action,"input":input,"confirm":confirm}),
        )
    };
    let inspect = serde_json::to_value(app.inspect_lab_resources("default").unwrap()).unwrap();
    let input = json!({"labId":"default","expectedSessionId":app.changes.session_id,
        "resourceId":inspect["resources"]["recovery"][0]["resourceId"],
        "expectedManifestRevision":inspect["resources"]["manifestRevision"]});
    let action = "confirm_process_stopped";
    let (_, denied) = invoke(action, input.clone(), true).await;
    assert_eq!(denied["error"]["code"], "FULL_AGENT_CONTROL_DISABLED");
    endpoint.set_full_agent_control(true).unwrap();
    let (_, unconfirmed) = invoke(action, input.clone(), false).await;
    assert_eq!(
        unconfirmed["error"]["code"],
        "CONTROL_CONFIRMATION_REQUIRED"
    );
    let mut stale = input.clone();
    stale["expectedManifestRevision"] = json!(0);
    assert!(invoke(action, stale, true).await.0);
    let mut wrong = input.clone();
    wrong["resourceId"] = json!("1234");
    assert!(invoke(action, wrong, true).await.0);
    let (failed, result) = invoke(action, input.clone(), true).await;
    assert!(!failed, "{result}");
    assert!(invoke(action, input, true).await.0);
    client.cancel().await.unwrap();
    drop(endpoint);
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn agent_recovery_cleanup_rechecks_docker_and_needs_confirmation() {
    use serde_json::json;
    let (directory, docker) = crash("ack").await;
    let app = HandyApplication::open(directory.clone()).unwrap();
    let (endpoint, client) = super::super::automation(app.clone(), &directory).await;
    let invoke = |action: &str, request: serde_json::Value, confirm: bool| {
        super::super::tool(
            &client,
            "handy_control",
            json!({"action":action,"input":{"request":request},"confirm":confirm}),
        )
    };
    let request = json!({"labId":"default","expectedSessionId":app.changes.session_id,"includeDurableData":false});
    let (_, denied) = invoke("preview_lab_cleanup", request.clone(), false).await;
    assert_eq!(denied["error"]["code"], "FULL_AGENT_CONTROL_DISABLED");
    endpoint.set_full_agent_control(true).unwrap();
    let (failed, result) = invoke("preview_lab_cleanup", request, false).await;
    assert!(!failed, "{result}");
    assert_eq!(result["data"]["targets"].as_array().unwrap().len(), 1);
    let apply = json!({"labId":"default","expectedSessionId":app.changes.session_id,"previewId":result["data"]["previewId"],"durableDataConfirmed":false});
    let (_, denied) = invoke("apply_lab_cleanup", apply.clone(), false).await;
    assert_eq!(denied["error"]["code"], "CONTROL_CONFIRMATION_REQUIRED");
    assert!(!docker
        .calls()
        .iter()
        .any(|args| args[0] == "container" && args[1] == "rm"));
    let (failed, result) = invoke("apply_lab_cleanup", apply, true).await;
    assert!(!failed, "{result}");
    assert_eq!(result["data"]["outcomes"][0][1]["state"], "removed");
    assert_eq!(
        docker
            .calls()
            .iter()
            .filter(|args| args[0] == "container" && args[1] == "rm")
            .count(),
        1
    );
    client.cancel().await.unwrap();
    drop(endpoint);
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn orphaned_pending_container_holds_its_slot_not_unrelated_services() {
    use crate::instance::InstanceKey;
    use crate::lab_isolation::lab_records::LabRecords;
    use crate::lab_isolation::lab_resources::{
        begin_creation, container_slot, ResourceKind, ResourceLifetime,
    };

    let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let mut healthy = command("other", "healthy", "Unrelated service");
    healthy.command = "exit 0".into();
    app.save_project(
        project("other", &directory),
        vec![healthy],
        app.snapshot().config_revision,
    )
    .unwrap();
    shutdown_owner(app, &directory).await;

    // The image service was deleted while an unresolved launch remained.
    let records = LabRecords::open(&directory).unwrap();
    let slot = container_slot(&InstanceKey::default_for(SERVICE));
    let row = begin_creation(
        &records,
        "default",
        records.manifest("default").unwrap().revision,
        ResourceKind::DockerContainer,
        ResourceLifetime::Disposable,
        &Uuid::new_v4().to_string(),
        Some(&slot),
    )
    .unwrap();
    drop(records);
    let app = HandyApplication::open(directory.clone()).unwrap();
    let result = app
        .submit(
            start_request(&app, command_target("healthy")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&app, &result).await.state, "succeeded");
    app.save_project(
        project("restored", &directory),
        vec![command("restored", SERVICE, "Restored service")],
        app.snapshot().config_revision,
    )
    .unwrap();
    assert_eq!(
        app.submit(
            start_request(&app, command_target(SERVICE)),
            Actor::desktop()
        )
        .unwrap_err()
        .code,
        "RECOVERY_REQUIRED"
    );
    assert!(app
        .lab_resource_manifest("default")
        .unwrap()
        .resources
        .contains_key(&row.id));
    close_profile(app, &directory).await;
}
