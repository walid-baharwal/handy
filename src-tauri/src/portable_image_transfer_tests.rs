use super::{command, profile, project, AUTHOR_REF, AUTHOR_TOKEN, RECIPIENT_REF, RECIPIENT_TOKEN};
use crate::application::{Actor, ContainerBinding, HandyApplication};
use crate::core_tests::{
    close_profile, command_target, finished, group_target, release, start_request,
};
use crate::definitions::DefinitionApplyRequest;
use crate::execution_bindings::image_catalog_app::ImageArtifactRef;
use crate::model::Group;
use crate::portable::{
    LaunchSpec, PortableExportRequest, PortableImportRequest, TargetKind, TargetRef,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const REPOSITORY: &str = "ghcr.io/handy-fixtures/database";
const PLATFORM: &str = "linux/amd64";

fn image_id(byte: &str) -> String {
    format!("sha256:{}", byte.repeat(64))
}

struct DockerFixture {
    root: PathBuf,
    executable: PathBuf,
}

impl DockerFixture {
    fn new(profile: &Path, name: &str, mode: &str) -> Self {
        let root = profile.join(name);
        std::fs::create_dir(&root).unwrap();
        let executable = root.join("docker-fixture");
        std::fs::write(
            &executable,
            include_str!("execution_bindings/docker_lifecycle_fixture.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = Self { root, executable };
        fixture.mode(mode);
        fixture
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.root.join("mode"), mode).unwrap();
    }

    fn calls(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.root.join("calls"))
            .map(|text| {
                text.lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn bind(&self, app: &HandyApplication, service: &str, artifact: ImageArtifactRef) {
        app.save_container_binding(
            service,
            Some(ContainerBinding {
                connectivity: None,
                compose: None,
                docker_executable: self.executable.clone(),
                docker_config: self.root.clone(),
                docker_context: "fixture".into(),
                artifact,
                candidates: Vec::new(),
                list_local_images: false,
            }),
            app.snapshot().config_revision,
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn default_container_retains_exact_failed_mount_claim_for_review() {
    use crate::lab_isolation::lab_resources::ResourceState;

    let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let docker = DockerFixture::new(&directory, "retained-mount-engine", "portable_cached");
    let service = "fixture-unapproved-mount";
    let artifact = image_id("1");
    app.save_project(
        project("retained-mount-fixture", &directory),
        vec![command(
            "retained-mount-fixture",
            service,
            "Fixture container",
        )],
        app.snapshot().config_revision,
    )
    .unwrap();
    docker
        .bind(
            &app,
            service,
            ImageArtifactRef::Local {
                image_id: artifact.clone(),
                platform: PLATFORM.into(),
                exact_build: None,
            },
        )
        .await;
    std::fs::write(docker.root.join("unexpected-container-mount"), artifact).unwrap();

    let start = app
        .submit(
            start_request(&app, command_target(service)),
            Actor::desktop(),
        )
        .unwrap();
    let rejected = finished(&app, &start).await;
    assert_eq!(rejected.state, "failed");
    assert!(rejected.results.iter().any(|result| {
        result
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with("IMAGE_MOUNTS_RETAINED"))
    }));
    let entry = app.runtime.entry(service);
    assert!(entry.managed && entry.cleanup_pending);
    let retained = entry.container.unwrap();
    assert!(!retained.verified);
    let id = retained.runtime_id.unwrap();
    let manifest = crate::lab_isolation::lab_records::LabRecords::open(&directory)
        .unwrap()
        .manifest("default")
        .unwrap();
    assert!(manifest.resources.values().any(|record| {
        matches!(&record.state, ResourceState::Retained { identity: Some(identity), .. }
            if identity.backend_id == id
                && identity.docker.as_ref().is_some_and(|claim| claim.instance_id == "7:defaultfixture-unapproved-mount"))
    }), "the exact Default-lab pending claim must survive reopening");
    assert!(!docker
        .calls()
        .iter()
        .any(|args| args.starts_with(&["container".into(), "rm".into()])));
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn default_container_stop_retains_exact_claim_after_mount_observation_changes() {
    use crate::lab_isolation::lab_resources::ResourceState;

    let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let docker = DockerFixture::new(&directory, "observed-mount-engine", "portable_cached");
    let service = "fixture-drifted-mount";
    app.save_project(
        project("observed-mount-fixture", &directory),
        vec![command(
            "observed-mount-fixture",
            service,
            "Fixture container",
        )],
        app.snapshot().config_revision,
    )
    .unwrap();
    docker
        .bind(
            &app,
            service,
            ImageArtifactRef::Local {
                image_id: image_id("1"),
                platform: PLATFORM.into(),
                exact_build: None,
            },
        )
        .await;

    let started = app
        .submit(
            start_request(&app, command_target(service)),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&app, &started).await.state, "succeeded");
    let id = app
        .runtime
        .entry(service)
        .container
        .unwrap()
        .runtime_id
        .unwrap();
    assert!(app
        .lab_resource_manifest("default")
        .unwrap()
        .resources
        .values()
        .any(
            |row| matches!(&row.state, ResourceState::Owned {identity} if identity.backend_id == id)
        ));

    let state_file = docker.root.join("state");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
    state[&id]["Mounts"] = serde_json::json!([{
        "Type":"volume", "Name":"fixture-anonymous", "Source":"/fixture/volume",
        "Destination":"/image-cache", "RW":true
    }]);
    std::fs::write(&state_file, serde_json::to_vec(&state).unwrap()).unwrap();
    let stopped = release(
        &app,
        started.activation_id.as_deref().unwrap(),
        Actor::desktop(),
    )
    .await;
    assert_eq!(stopped.state, "failed");
    assert!(stopped.results.iter().any(|result| {
        result
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with("IMAGE_MOUNTS_RETAINED"))
    }));
    let manifest = crate::lab_isolation::lab_records::LabRecords::open(&directory)
        .unwrap()
        .manifest("default")
        .unwrap();
    assert!(
        manifest.resources.values().any(|record| {
            matches!(&record.state, ResourceState::Retained { identity: Some(identity), .. }
            if identity.backend_id == id)
        }),
        "retain the exact container after mount drift on disk"
    );
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(state[&id]["State"]["Running"], false);
    assert_eq!(state[&id]["Mounts"][0]["Name"], "fixture-anonymous");
    assert!(!docker
        .calls()
        .iter()
        .any(|args| args.starts_with(&["container".into(), "rm".into()])));
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn portable_baseline_uses_saved_pin_across_switch_and_restore() {
    use crate::execution_bindings::image_catalog_app::{
        ImageCandidateRecord, ImageCatalogScope, ImageEvidence, ImagePreviewRequest,
        ImageSwitchRequest,
    };

    let (directory, app) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let docker = DockerFixture::new(&directory, "baseline-private-engine", "portable_cached");
    let service = "baseline-fixture-api";
    app.save_project(
        project("baseline-fixture", &directory),
        vec![command("baseline-fixture", service, "Fixture API")],
        app.snapshot().config_revision,
    )
    .unwrap();
    let pinned = ImageArtifactRef::Published {
        repository: REPOSITORY.into(),
        digest: image_id("3"),
        platform: PLATFORM.into(),
    };
    let temporary = ImageArtifactRef::Local {
        image_id: image_id("1"),
        platform: PLATFORM.into(),
        exact_build: None,
    };
    docker.bind(&app, service, pinned).await;
    let (mut binding, revision) = app.desktop_container_binding(service).unwrap();
    let binding = binding.as_mut().unwrap();
    binding.candidates.push(ImageCandidateRecord {
        candidate_id: "fixture-alternate".into(),
        source_id: "fixture".into(),
        pull_request: None,
        commit: None,
        tag: None,
        recorded_at: 1,
        evidence: ImageEvidence::InspectedLocalImage,
        artifact: Some(temporary.clone()),
    });
    app.save_container_binding(service, Some(binding.clone()), revision)
        .await
        .unwrap();
    let target = TargetRef {
        kind: TargetKind::Project,
        id: "baseline-fixture".into(),
    };
    let export = || {
        app.export_portable_recipe(PortableExportRequest {
            target: target.clone(),
        })
        .unwrap()
        .projection
        .bundle
    };
    let saved = export();
    assert!(
        matches!(&saved.services[0].launch, LaunchSpec::PublishedContainer { image, .. } if image.digest == image_id("3"))
    );
    let (endpoint, client) = super::automation(app.clone(), &directory).await;
    let (failed, images) = super::tool(
        &client,
        "handy_image_list",
        serde_json::json!({
            "labId":"default","serviceId":service,
        }),
    )
    .await;
    assert!(!failed, "{images}");
    let connectivity = &images["data"]["connectivity"];
    assert_eq!(connectivity["labId"], "default");
    assert_eq!(connectivity["serviceId"], service);
    assert_eq!(connectivity["mode"], "detached");
    assert_eq!(connectivity["attached"], false);
    assert!(connectivity.get("networkId").is_none());
    assert!(connectivity.get("daemonId").is_none());
    assert!(!images.to_string().contains("baseline-private-engine"));
    client.cancel().await.unwrap();
    drop(endpoint);
    let start = app
        .submit(
            start_request(&app, command_target(service)),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&app, &start).await.state, "succeeded");
    let scope = ImageCatalogScope {
        lab_id: "default".into(),
        service_id: service.into(),
    };
    for (restoring, expected) in [(false, image_id("1")), (true, image_id("2"))] {
        let preview = app
            .preview_image_switch(
                ImagePreviewRequest {
                    scope: scope.clone(),
                    candidate_id: (!restoring).then(|| "fixture-alternate".into()),
                    restore: restoring,
                    pull_requested: false,
                    expected_session_id: app.changes.session_id.clone(),
                },
                Actor::agent(),
            )
            .await
            .unwrap();
        let operation = app
            .admit_image_operation(
                ImageSwitchRequest {
                    preview_id: preview.preview_id,
                    expected_session_id: app.changes.session_id.clone(),
                    request_id: Uuid::new_v4().to_string(),
                },
                Actor::agent(),
                restoring,
            )
            .unwrap();
        assert_eq!(finished(&app, &operation).await.state, "succeeded");
        assert_eq!(
            app.runtime.entry(service).container.unwrap().image_id,
            expected
        );
        assert_eq!(export(), saved);
    }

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
    docker.bind(&app, service, temporary).await;
    let edited = export();
    assert!(matches!(
        &edited.services[0].launch,
        LaunchSpec::BoundContainer { .. }
    ));
    let exported = serde_json::to_string(&edited).unwrap();
    assert!(!exported.contains("baseline-private-engine"));
    assert!(!exported.contains(&image_id("1")));

    app.fail_definition_directory_sync(true);
    let pending = app
        .save_group(
            Group {
                id: "pending-baseline".into(),
                name: "Pending baseline".into(),
                targets: vec![command_target(service)],
            },
            app.snapshot().config_revision,
        )
        .unwrap_err();
    assert_eq!(pending.code, "CONFIG_DURABILITY_UNCERTAIN");
    let export_error = app
        .export_portable_recipe(PortableExportRequest { target })
        .unwrap_err();
    assert_eq!(export_error.code, "CONFIG_DURABILITY_UNCERTAIN");
    app.fail_definition_directory_sync(false);
    close_profile(app, &directory).await;
}

#[tokio::test]
async fn portable_published_pin_requires_recipient_cache_and_releases_only_its_container() {
    let exact = ImageArtifactRef::Published {
        repository: REPOSITORY.into(),
        digest: image_id("3"),
        platform: PLATFORM.into(),
    };
    let neighbor_image = ImageArtifactRef::Local {
        image_id: image_id("1"),
        platform: PLATFORM.into(),
        exact_build: None,
    };
    let (source, author) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let author_docker =
        DockerFixture::new(&source, "author-docker-private-settings", "portable_cached");
    author
        .save_project(
            project("author-container-project", &source),
            vec![command(
                "author-container-project",
                "author-database",
                "Pinned database",
            )],
            author.snapshot().config_revision,
        )
        .unwrap();
    author_docker
        .bind(&author, "author-database", exact.clone())
        .await;
    author
        .save_group(
            Group {
                id: "author-pinned-recipe".into(),
                name: "Pinned database recipe".into(),
                targets: vec![command_target("author-database")],
            },
            author.snapshot().config_revision,
        )
        .unwrap();
    let baseline = author_docker.calls();
    let projection = author
        .export_portable_recipe(PortableExportRequest {
            target: TargetRef {
                kind: TargetKind::Recipe,
                id: "author-pinned-recipe".into(),
            },
        })
        .unwrap()
        .projection;
    assert_eq!(author_docker.calls(), baseline);
    assert_eq!(projection.bundle.services.len(), 1);
    assert!(matches!(
        &projection.bundle.services[0].launch,
        LaunchSpec::PublishedContainer { image, .. }
            if image.repository == REPOSITORY && image.digest == image_id("3") && image.platform == PLATFORM
    ));
    let bundle_json = serde_json::to_string(&projection.bundle).unwrap();
    assert!(!bundle_json.contains("author-docker-private-settings"));
    assert!(!bundle_json.contains("docker-fixture"));
    assert!(!bundle_json.contains(&image_id("2")));

    let (recipient, app) = profile(RECIPIENT_REF, RECIPIENT_TOKEN);
    let docker = DockerFixture::new(&recipient, "recipient-docker-fixture", "portable_missing");
    let preview = app
        .preview_portable_import(
            PortableImportRequest {
                bundle_json,
                reuse: Vec::new(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let receipt = app
        .apply_portable_import(
            DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.session_id,
                expected_config_revision: preview.config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let stack = group_target(&receipt.mapping[&projection.bundle.entry.id]);
    let service = &receipt.mapping[&projection.bundle.services[0].id];
    let project_id = &receipt.mapping[&projection.bundle.projects[0].id];
    assert!(app
        .submit(start_request(&app, stack.clone()), Actor::desktop())
        .is_err());
    app.reconcile().await;
    assert!(docker.calls().is_empty());

    let config = app.snapshot();
    app.save_project(
        project(project_id, &recipient),
        vec![config.config.commands[service].clone()],
        config.config_revision,
    )
    .unwrap();
    docker.bind(&app, service, neighbor_image.clone()).await;
    let wrong_binding_calls = docker.calls();
    assert!(app
        .submit(start_request(&app, stack.clone()), Actor::desktop())
        .is_err());
    assert_eq!(docker.calls(), wrong_binding_calls);
    docker.bind(&app, service, exact).await;
    let missing = app
        .submit(start_request(&app, stack.clone()), Actor::desktop())
        .unwrap();
    assert_ne!(finished(&app, &missing).await.state, "succeeded");
    let cold_calls = docker.calls();
    assert!(cold_calls
        .iter()
        .any(|args| args.starts_with(&["image".into(), "inspect".into()])));
    assert!(!cold_calls
        .iter()
        .flatten()
        .any(|arg| matches!(arg.as_str(), "pull" | "run" | "build")));

    docker.mode("portable_cached");
    let database = app
        .submit(start_request(&app, stack), Actor::desktop())
        .unwrap();
    let started = finished(&app, &database).await;
    assert_eq!(started.state, "succeeded", "{:?}", started.error);
    let evidence = app.runtime.entry(service).container.unwrap();
    assert_eq!(evidence.image_id, image_id("2"));
    assert!(evidence.verified);
    let database_id = evidence.runtime_id.unwrap();

    app.save_project(
        project("neighbor-container-project", &recipient),
        vec![command(
            "neighbor-container-project",
            "neighbor-container",
            "Neighbor container",
        )],
        app.snapshot().config_revision,
    )
    .unwrap();
    docker
        .bind(&app, "neighbor-container", neighbor_image)
        .await;
    let neighbor = app
        .submit(
            start_request(&app, command_target("neighbor-container")),
            Actor::desktop(),
        )
        .unwrap();
    assert_eq!(finished(&app, &neighbor).await.state, "succeeded");
    let neighbor_before = app.runtime.entry("neighbor-container").container.unwrap();
    assert_ne!(
        neighbor_before.runtime_id.as_deref(),
        Some(database_id.as_str())
    );
    assert_eq!(
        release(
            &app,
            database.activation_id.as_deref().unwrap(),
            Actor::desktop()
        )
        .await
        .state,
        "succeeded"
    );
    assert_eq!(
        app.runtime
            .entry("neighbor-container")
            .container
            .unwrap()
            .runtime_id,
        neighbor_before.runtime_id
    );
    let snapshot = docker.calls();
    let removed: Vec<_> = snapshot
        .iter()
        .filter(|args| args.starts_with(&["container".into(), "rm".into()]))
        .filter_map(|args| args.last().map(String::as_str))
        .collect();
    assert_eq!(removed, [database_id.as_str()]);
    assert!(!snapshot
        .iter()
        .flatten()
        .any(|arg| matches!(arg.as_str(), "pull" | "build" | "--volumes")));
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
    close_profile(app, &recipient).await;
    close_profile(author, &source).await;
}

#[tokio::test]
async fn portable_compose_requires_recipient_source_and_equal_public_pin() {
    use crate::application::ComposeSourceBinding;
    use crate::bindings::BindingChangeRequest;

    async fn bind_compose(
        docker: &DockerFixture,
        profile: &Path,
        app: &HandyApplication,
        root_slot: &str,
        service_id: &str,
        compose_id: &str,
        filename: &str,
        artifact: ImageArtifactRef,
    ) {
        let source_binding_id = format!("{compose_id}-worktree");
        if !app
            .list_desktop_bindings("default", Some(service_id))
            .unwrap()
            .iter()
            .any(|binding| binding.id == source_binding_id)
        {
            let preview = app
                .preview_binding_change(
                    BindingChangeRequest {
                        id: Some(source_binding_id.clone()),
                        name: "Local Compose worktree".into(),
                        slot: root_slot.into(),
                        root: profile.to_owned(),
                        git: docker.executable.clone(),
                        expected_head: None,
                        environment: Vec::new(),
                        service_id: None,
                        recipe_id: None,
                    },
                    app.snapshot().config_revision,
                )
                .unwrap();
            app.apply_definition(
                DefinitionApplyRequest {
                    preview_id: preview.preview_id,
                    expected_session_id: preview.validation.session_id,
                    expected_config_revision: preview.validation.config_revision,
                    request_id: Uuid::new_v4().to_string(),
                },
                Actor::desktop(),
            )
            .unwrap();
        }
        std::fs::write(
            profile.join(filename),
            serde_json::to_vec(&serde_json::json!({
                "services": {
                    (compose_id): { "image": artifact.project().identity, "network_mode": "none" }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        app.save_container_binding(
            service_id,
            Some(ContainerBinding {
                connectivity: None,
                compose: Some(ComposeSourceBinding {
                    worktree_binding_id: source_binding_id,
                    compose_path: filename.into(),
                    service_id: compose_id.into(),
                }),
                docker_executable: docker.executable.clone(),
                docker_config: docker.root.clone(),
                docker_context: "fixture".into(),
                artifact,
                candidates: Vec::new(),
                list_local_images: false,
            }),
            app.snapshot().config_revision,
        )
        .await
        .unwrap();
    }

    let exact = ImageArtifactRef::Published {
        repository: REPOSITORY.into(),
        digest: image_id("3"),
        platform: PLATFORM.into(),
    };
    let (source, author) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let author_docker =
        DockerFixture::new(&source, "author-compose-engine-private", "portable_cached");
    let author_project = "author-compose-project";
    let author_service = "author-compose-handled-service";
    author
        .save_project(
            project(author_project, &source),
            vec![command(author_project, author_service, "Pinned service")],
            author.snapshot().config_revision,
        )
        .unwrap();
    bind_compose(
        &author_docker,
        &source,
        &author,
        author_project,
        author_service,
        "author-compose-service-private",
        "author-compose-file-private.json",
        exact.clone(),
    )
    .await;
    let baseline = author_docker.calls();
    let projection = author
        .export_portable_recipe(PortableExportRequest {
            target: TargetRef {
                kind: TargetKind::Project,
                id: author_project.into(),
            },
        })
        .unwrap()
        .projection;
    assert_eq!(author_docker.calls(), baseline);
    assert!(matches!(
        &projection.bundle.services[0].launch,
        LaunchSpec::ComposeService { source_slot, engine_slot, image: Some(image) }
            if source_slot != engine_slot && image.repository == REPOSITORY && image.digest == image_id("3")
    ));
    let bundle_json = serde_json::to_string(&projection.bundle).unwrap();
    for private in [
        "author-compose-engine-private",
        "author-compose-service-private",
        "author-compose-file-private.json",
    ] {
        assert!(!bundle_json.contains(private));
    }

    let (recipient, app) = profile(RECIPIENT_REF, RECIPIENT_TOKEN);
    let docker = DockerFixture::new(&recipient, "recipient-compose-engine", "portable_cached");
    let preview = app
        .preview_portable_import(
            PortableImportRequest {
                bundle_json,
                reuse: Vec::new(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let imported = app
        .apply_portable_import(
            DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.session_id,
                expected_config_revision: preview.config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let service_id = &imported.mapping[&projection.bundle.services[0].id];
    let project_id = &imported.mapping[&projection.bundle.projects[0].id];
    let config = app.snapshot();
    app.save_project(
        project(project_id, &recipient),
        vec![config.config.commands[service_id].clone()],
        config.config_revision,
    )
    .unwrap();
    docker.bind(&app, service_id, exact.clone()).await;
    let before = docker.calls();
    assert!(app
        .submit(
            start_request(&app, command_target(service_id)),
            Actor::desktop()
        )
        .is_err());
    assert_eq!(docker.calls(), before);

    let different = ImageArtifactRef::Local {
        image_id: image_id("1"),
        platform: PLATFORM.into(),
        exact_build: None,
    };
    bind_compose(
        &docker,
        &recipient,
        &app,
        project_id,
        service_id,
        "recipient-local-db",
        "recipient-verified.json",
        different,
    )
    .await;
    assert!(app
        .submit(
            start_request(&app, command_target(service_id)),
            Actor::desktop()
        )
        .is_err());

    bind_compose(
        &docker,
        &recipient,
        &app,
        project_id,
        service_id,
        "recipient-local-db",
        "recipient-verified.json",
        exact,
    )
    .await;
    let started = app
        .submit(
            start_request(&app, command_target(service_id)),
            Actor::desktop(),
        )
        .unwrap();
    let result = finished(&app, &started).await;
    assert_eq!(result.state, "succeeded", "{:?}", result.error);
    assert_eq!(
        app.runtime.entry(service_id).container.unwrap().image_id,
        image_id("2")
    );
    assert!(docker.calls().iter().any(|args| args
        .starts_with(&["container".into(), "run".into()])
        && args
            .iter()
            .any(|arg| arg == "io.handy.compose-service=recipient-local-db")));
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
    close_profile(app, &recipient).await;
    close_profile(author, &source).await;
}

#[tokio::test]
async fn portable_container_inputs_transfer_as_unresolved_scoped_roles() {
    use crate::application::ContainerSettingsRequest;
    use crate::lab_isolation::lab_records::LabCreateRequest;
    use crate::portable::SlotKind;
    use serde_json::json;

    async fn approve_settings(
        app: &HandyApplication,
        service: &str,
        lab: &str,
        directory: &Path,
        reference: &str,
        config_count: usize,
    ) {
        let files: Vec<_> = (0..config_count)
            .map(|index| {
                let source = directory.join(format!("fixture-private-config-{index}.json"));
                std::fs::write(&source, "{}").unwrap();
                let source = source.canonicalize().unwrap();
                json!({"source":source,"target":format!("/service-config/private-{index}.json")})
            })
            .collect();
        let request: ContainerSettingsRequest = serde_json::from_value(json!({
            "labId":lab,
            "serviceId":service,
            "expectedConfigRevision":app.snapshot().config_revision,
            "settings":{
                "data":{"target":"/fixture-private-data","format":"fixture-private-format"},
                "files":files,
                "environment":[{"name":"FIXTURE_PRIVATE_MODE","value":"fixture-private-value"}],
                "secrets":[{"name":"FIXTURE_PRIVATE_SECRET","reference":reference,"target":"/service-secrets/private"}]
            },
        }))
        .unwrap();
        let preview = app.preview_container_settings(request).await.unwrap();
        app.apply_definition(
            DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.session_id,
                expected_config_revision: preview.config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap();
    }

    let artifact = ImageArtifactRef::Published {
        repository: REPOSITORY.into(),
        digest: image_id("3"),
        platform: PLATFORM.into(),
    };
    let id = "fixture-scoped-container";
    let (source, author) = profile(AUTHOR_REF, AUTHOR_TOKEN);
    let source_engine =
        DockerFixture::new(&source, "fixture-private-source-engine", "portable_cached");
    author
        .save_project(
            project("fixture-scoped-project", &source),
            vec![command("fixture-scoped-project", id, "Fixture container")],
            author.snapshot().config_revision,
        )
        .unwrap();
    source_engine.bind(&author, id, artifact.clone()).await;
    approve_settings(&author, id, "default", &source, AUTHOR_REF, 2).await;
    let export = author
        .export_portable_recipe(PortableExportRequest {
            target: TargetRef {
                kind: TargetKind::Project,
                id: "fixture-scoped-project".into(),
            },
        })
        .unwrap();
    let bundle = export.projection.bundle;
    assert_eq!(
        bundle
            .slots
            .iter()
            .filter(|slot| slot.kind == SlotKind::ConfigFile)
            .count(),
        2
    );
    for kind in [
        SlotKind::PersistentData,
        SlotKind::SecretInput,
        SlotKind::ContainerEnvironment,
    ] {
        assert!(bundle.slots.iter().any(|slot| slot.kind == kind));
    }
    let raw = serde_json::to_string(&bundle).unwrap();
    for private in [
        "fixture-private",
        "FIXTURE_PRIVATE",
        "/service-",
        AUTHOR_REF,
        AUTHOR_TOKEN,
    ] {
        assert!(!raw.contains(private));
    }
    let (endpoint, client) = super::automation(author.clone(), &source).await;
    let (failed, listed) = super::tool(
        &client,
        "handy_image_list",
        json!({"labId":"default","serviceId":id}),
    )
    .await;
    assert!(!failed, "{listed}");
    let summary = &listed["data"]["serviceSettings"];
    assert_eq!(summary["configFiles"], 2);
    assert_eq!(summary["secretInputs"], 1);
    for private in [
        "fixture-private",
        "FIXTURE_PRIVATE",
        "/service-",
        AUTHOR_REF,
        AUTHOR_TOKEN,
    ] {
        assert!(!listed.to_string().contains(private));
    }
    client.cancel().await.unwrap();
    drop(endpoint);

    let (recipient, app) = profile(RECIPIENT_REF, RECIPIENT_TOKEN);
    let engine = DockerFixture::new(&recipient, "recipient-local-engine", "portable_cached");
    let preview = app
        .preview_portable_import(
            PortableImportRequest {
                bundle_json: raw,
                reuse: Vec::new(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let applied = app
        .apply_portable_import(
            DefinitionApplyRequest {
                preview_id: preview.preview_id,
                expected_session_id: preview.session_id,
                expected_config_revision: preview.config_revision,
                request_id: Uuid::new_v4().to_string(),
            },
            Actor::desktop(),
        )
        .unwrap();
    let service = &applied.mapping[&bundle.services[0].id];
    let project_id = &applied.mapping[&bundle.projects[0].id];
    let snapshot = app.snapshot();
    app.save_project(
        project(project_id, &recipient),
        vec![snapshot.config.commands[service].clone()],
        snapshot.config_revision,
    )
    .unwrap();
    engine.bind(&app, service, artifact).await;
    let target = command_target(service);
    assert_eq!(
        app.submit(start_request(&app, target.clone()), Actor::desktop())
            .unwrap_err()
            .code,
        "BINDING_UNRESOLVED"
    );
    approve_settings(&app, service, "default", &recipient, RECIPIENT_REF, 1).await;
    assert_eq!(
        app.submit(start_request(&app, target.clone()), Actor::desktop())
            .unwrap_err()
            .code,
        "BINDING_UNRESOLVED"
    );
    approve_settings(&app, service, "default", &recipient, RECIPIENT_REF, 2).await;
    assert!(app
        .list_portable_binding_requirements_for_lab(service, "default")
        .unwrap()
        .requirements
        .iter()
        .filter(|row| row.slot.kind.is_container_input())
        .all(|row| row.resolved));
    let other = app
        .create_lab(LabCreateRequest {
            name: "Another fixture lab".into(),
            expected_session_id: app.changes.session_id.clone(),
            request_id: Uuid::new_v4().to_string(),
        })
        .unwrap();
    assert!(app
        .list_portable_binding_requirements_for_lab(service, &other.lab_id)
        .unwrap()
        .requirements
        .iter()
        .filter(|row| row.slot.kind.is_container_input())
        .all(|row| !row.resolved));
    assert_eq!(
        app.preview_launch_plan(&target, &other.lab_id)
            .unwrap_err()
            .code,
        "BINDING_UNRESOLVED"
    );
    assert!(engine.calls().iter().all(|call| call[0] != "container"));
    close_profile(app, &recipient).await;
    close_profile(author, &source).await;
}

#[path = "crash_recovery_tests.rs"]
mod crash_recovery_tests;
