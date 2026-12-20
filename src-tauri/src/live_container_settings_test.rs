//! Opt-in integration test against a local Docker daemon with only synthetic lab data.
use super::*;
use crate::application::{
    ContainerBinding, ContainerConnectivity, ContainerDataSettings, ContainerSettings,
    ContainerSettingsRequest, GatewaySettings, LabCleanupApply, LabCleanupRequest,
};
use crate::definitions::DefinitionApplyRequest;
use crate::dependency_graph::{DependencyCondition, DependencyEdge, ReadinessPolicy};
use crate::execution_bindings::docker_network::PeerSetting;
use crate::execution_bindings::image_catalog_app::{
    ImageArtifactRef, ImageCandidateRecord, ImageCatalogScope, ImageEvidence, ImagePreviewRequest,
    ImageSwitchRequest,
};
use crate::instance::InstanceKey;
use crate::lab_isolation::lab_records::LabCreateRequest;
use crate::local_service_inputs::{
    LocalConfigFile, LocalSecretBinding, LocalServiceInputs, LocalTestEndpoint,
};
use crate::portable::{
    PortableExportRequest, TargetKind as PortableKind, TargetRef as PortableTarget,
};
use std::process::Stdio;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DOCKER: &str = "/usr/bin/docker";
const BASE_IMAGE: &str = "busybox:1.37";
const ACCESS: &str = "handy-test-fixture-access";
const SECRET: &str = "handy-test-fixture-private";

const ENTRY: &str = r#"#!/bin/sh
set -eu
case "$1" in
db)
    [ -f /data/marker ] || printf initial > /data/marker
    exec httpd -f -p 8081 -h /data
    ;;
secrets)
    exec httpd -f -p 8082 -h /fixture/secrets
    ;;
worker)
    exec sleep 600
    ;;
baseline|candidate)
    revision="$1"
    [ "$(cat /fixture-config/mode)" = synthetic-fixture ]
    [ "$AWS_REGION" = fixture-local ]
    [ "$AWS_EC2_METADATA_DISABLED" = true ]
    mkdir -p /www
    until marker=$(wget -qO- "http://$DB_HOST:8081/marker"); do sleep 0.1; done
    address=${AWS_ENDPOINT_URL#http://}
    host=${address%:*}
    port=${address##*:}
    request="$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY"
    until reply=$(printf 'POST /cgi-bin/value HTTP/1.0\r\nHost: %s\r\nContent-Type: text/plain\r\nContent-Length: %s\r\n\r\n%s' "$host" "${#request}" "$request" | nc -w 2 "$host" "$port") && case "$reply" in *fixture-response) true;; *) false;; esac; do
        sleep 0.1
    done
    printf '%s:%s:secret-ok' "$revision" "$marker" > /www/index.html
    exec httpd -f -p 8080 -h /www
    ;;
*) exit 1;;
esac
"#;

const SECRET_ENDPOINT: &str = r#"#!/bin/sh
case "$(cat)" in
handy-test-fixture-access:handy-test-fixture-private)
    printf 'Content-Type: text/plain

fixture-response'
    ;;
*) printf 'Status: 403 Forbidden
Content-Type: text/plain

forbidden';;
esac
"#;

struct Engine {
    dir: PathBuf,
    prefix: String,
    labs: Mutex<Vec<String>>,
}

impl Engine {
    async fn run(&self, args: &[&str]) -> Option<String> {
        let mut child = tokio::process::Command::new(DOCKER);
        child
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(["--config", self.dir.to_str().unwrap()])
            .args(["--host", "unix:///var/run/docker.sock"])
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(30), child.output())
            .await
            .ok()?
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    async fn invoke(&self, args: &[&str]) -> String {
        self.run(args)
            .await
            .unwrap_or_else(|| panic!("local Docker fixture command failed: {}", args[0]))
    }

    async fn prepare(&self) -> BTreeMap<&'static str, ImageArtifactRef> {
        use std::os::unix::fs::PermissionsExt;

        let base = format!("{}-seed", self.prefix);
        self.invoke(&[
            "create",
            "--pull",
            "never",
            "--name",
            &base,
            BASE_IMAGE,
            "/bin/true",
        ])
        .await;
        let tar = self.dir.join("rootfs.tar");
        let tar_path = tar.to_str().unwrap();
        self.invoke(&["export", "--output", tar_path, &base]).await;
        self.invoke(&["rm", &base]).await;
        let root = self.dir.join("layer");
        std::fs::create_dir_all(root.join("fixture/secrets/cgi-bin")).unwrap();
        for (file, text) in [
            ("fixture/entry", ENTRY),
            ("fixture/secrets/cgi-bin/value", SECRET_ENDPOINT),
        ] {
            let path = root.join(file);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(std::process::Command::new("/usr/bin/tar")
            .env_clear()
            .args([
                "--append",
                "--file",
                tar_path,
                "--directory",
                root.to_str().unwrap(),
                "fixture"
            ])
            .status()
            .unwrap()
            .success());
        let mut images = BTreeMap::new();
        for role in ["baseline", "candidate", "db", "secrets", "worker"] {
            let tag = format!("{}:{role}", self.prefix);
            let command = format!(r#"CMD ["/fixture/entry","{role}"]"#);
            let id = self
                .invoke(&["import", "--change", &command, tar_path, &tag])
                .await;
            let platform = self
                .invoke(&[
                    "image",
                    "inspect",
                    "--format",
                    "{{.Os}}/{{.Architecture}}",
                    &id,
                ])
                .await;
            images.insert(
                role,
                ImageArtifactRef::Local {
                    image_id: id,
                    platform,
                    exact_build: None,
                },
            );
        }
        images
    }

    async fn cleanup(&self) {
        let labs = self.labs.lock().unwrap().clone();
        for lab in labs {
            for id in ["api", "db", "worker", "secrets"] {
                let filter = format!(
                    "label=io.handy.instance={}",
                    InstanceKey::new(&lab, id).encoded()
                );
                if let Some(ids) = self.run(&["ps", "-aq", "--filter", &filter]).await {
                    for id in ids.lines().filter(|id| !id.is_empty()) {
                        let _ = self.run(&["rm", "--force", id]).await;
                    }
                }
            }
            for (kind, label) in [
                ("network", "io.handy.network.lab"),
                ("volume", "io.handy.volume.lab"),
            ] {
                let filter = format!("label={label}={lab}");
                if let Some(ids) = self
                    .run(&[kind, "ls", "--quiet", "--filter", &filter])
                    .await
                {
                    for id in ids.lines().filter(|id| !id.is_empty()) {
                        assert!(
                            self.run(&[kind, "rm", id]).await.is_some(),
                            "disposable {kind} cleanup failed"
                        );
                    }
                }
            }
        }
        let _ = self
            .run(&["rm", "--force", &format!("{}-seed", self.prefix)])
            .await;
        for role in ["baseline", "candidate", "db", "secrets", "worker"] {
            let tag = format!("{}:{role}", self.prefix);
            let _ = self.run(&["image", "rm", &tag]).await;
        }
    }
}

async fn apply_inputs(
    app: &HandyApplication,
    lab: &str,
    service: &str,
    settings: ContainerSettings,
    candidate: Option<&str>,
) {
    let preview = app
        .preview_container_settings(ContainerSettingsRequest {
            lab_id: lab.into(),
            service_id: service.into(),
            expected_config_revision: app.snapshot().config_revision,
            settings: Some(settings),
            approved_candidate_id: candidate.map(str::to_owned),
            approve_restore: false,
        })
        .await
        .unwrap();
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

fn durable_data() -> ContainerSettings {
    ContainerSettings {
        data: Some(ContainerDataSettings {
            target: "/data".into(),
            format: "fixture-v1".into(),
            fresh: false,
            volume_id: None,
        }),
        ..ContainerSettings::default()
    }
}

async fn start(app: &Arc<HandyApplication>, lab: &str, service: &str) -> Operation {
    let operation = app
        .submit_in_lab(
            start_request(app, command_target(service)),
            Actor::desktop(),
            lab,
        )
        .unwrap();
    let operation = finished(app, &operation).await;
    assert_eq!(
        operation.state, "succeeded",
        "start {service}: {:?} {:?}",
        operation.error, operation.results
    );
    operation
}

fn runtime_id(app: &HandyApplication, lab: &str, service: &str) -> String {
    app.runtime
        .entry_instance(&InstanceKey::new(lab, service))
        .container
        .filter(|container| container.verified)
        .and_then(|container| container.runtime_id)
        .unwrap()
}

async fn assert_gateway(port: u16, body: &str) {
    timeout(Duration::from_secs(5), async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = std::str::from_utf8(&response).unwrap();
        assert_eq!(
            response.split_once("\r\n\r\n").map(|(_, body)| body),
            Some(body)
        );
    })
    .await
    .unwrap();
}

#[derive(Clone, Copy)]
enum GatewayCheck {
    Required,
    Unsupported,
    Unpublished,
}

async fn exercise(
    app: Arc<HandyApplication>,
    engine: Arc<Engine>,
    profile: PathBuf,
    gateway_check: GatewayCheck,
) {
    let images = engine.prepare().await;
    let session = app.changes.session_id.clone();
    let create_lab = || {
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Disposable local validation".into(),
                expected_session_id: session.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap()
            .lab_id;
        engine.labs.lock().unwrap().push(lab.clone());
        lab
    };
    let lab = create_lab();
    let other = create_lab();
    let project = Project {
        id: "p".into(),
        name: "Synthetic local Docker".into(),
        base_dir: profile.display().to_string(),
        command_ids: vec![],
    };
    let services = ["api", "db", "secrets", "worker"];
    let definitions = services
        .into_iter()
        .map(|service| HandyCommand {
            id: service.into(),
            project_id: "p".into(),
            name: service.into(),
            command: "false".into(),
            cwd: ".".into(),
            stop_command: None,
            status_command: None,
        })
        .collect();
    app.save_project(project, definitions, app.snapshot().config_revision)
        .unwrap();
    for service in ["db", "secrets", "worker", "api"] {
        let candidates = if service == "api" {
            vec![ImageCandidateRecord {
                candidate_id: "candidate".into(),
                source_id: "synthetic".into(),
                pull_request: None,
                commit: None,
                tag: None,
                recorded_at: 1,
                evidence: ImageEvidence::InspectedLocalImage,
                artifact: Some(images["candidate"].clone()),
            }]
        } else {
            Vec::new()
        };
        app.save_container_binding(
            service,
            Some(ContainerBinding {
                docker_executable: PathBuf::from(DOCKER),
                docker_config: engine.dir.clone(),
                docker_context: "default".into(),
                artifact: images[if service == "api" {
                    "baseline"
                } else {
                    service
                }]
                .clone(),
                candidates,
                list_local_images: false,
                compose: None,
                connectivity: Some(ContainerConnectivity {
                    lab_id: lab.clone(),
                    alias: service.into(),
                    peers: if service == "api" {
                        vec![PeerSetting {
                            variable: "DB_HOST".into(),
                            alias: "db".into(),
                        }]
                    } else {
                        vec![]
                    },
                }),
            }),
            app.snapshot().config_revision,
        )
        .await
        .unwrap();
    }
    let readiness = app
        .preview_readiness_settings(
            "api",
            ReadinessPolicy {
                dependencies: ["db", "secrets"]
                    .into_iter()
                    .map(|service| DependencyEdge {
                        service_id: service.into(),
                        condition: DependencyCondition::Started,
                    })
                    .collect(),
                ..ReadinessPolicy::default()
            },
            app.snapshot().config_revision,
        )
        .unwrap();
    app.apply_definition(definition_apply_request(&readiness), Actor::desktop())
        .unwrap();

    let config = profile.join("fixture-config.txt");
    std::fs::write(&config, "synthetic-fixture").unwrap();
    let settings = ContainerSettings {
        gateway: (!matches!(gateway_check, GatewayCheck::Unpublished)).then_some(GatewaySettings {
            host_port: 0,
            container_port: 8080,
        }),
        inputs: LocalServiceInputs {
            files: vec![LocalConfigFile {
                source: config,
                target: "/fixture-config/mode".into(),
            }],
            secrets: [
                ("AWS_ACCESS_KEY_ID", "HANDY_TEST_ACCESS"),
                ("AWS_SECRET_ACCESS_KEY", "HANDY_TEST_PRIVATE"),
            ]
            .into_iter()
            .map(|(name, reference)| LocalSecretBinding {
                name: name.into(),
                reference: reference.into(),
                target: None,
                allow_environment: true,
            })
            .collect(),
            local_endpoint: Some(LocalTestEndpoint {
                url: "http://secrets:8082".into(),
                region: "fixture-local".into(),
            }),
            ..LocalServiceInputs::default()
        },
        ..ContainerSettings::default()
    };
    apply_inputs(&app, &lab, "api", settings, None).await;
    apply_inputs(&app, &lab, "db", durable_data(), None).await;
    apply_inputs(&app, &other, "db", durable_data(), None).await;

    let primary_db = start(&app, &lab, "db").await;
    let other_db = start(&app, &other, "db").await;
    let db = runtime_id(&app, &lab, "db");
    let other_db_id = runtime_id(&app, &other, "db");
    engine
        .invoke(&[
            "exec",
            &db,
            "sh",
            "-c",
            "printf persisted-marker > /data/marker",
        ])
        .await;
    assert_eq!(
        engine
            .invoke(&["exec", &other_db_id, "cat", "/data/marker"])
            .await,
        "initial"
    );

    if matches!(gateway_check, GatewayCheck::Unsupported) {
        let scoped = app.container_settings_summary(&lab, "api").unwrap();
        let port = scoped.loopback_port.unwrap();
        let operation = app
            .submit_in_lab(
                start_request(&app, command_target("api")),
                Actor::desktop(),
                &lab,
            )
            .unwrap();
        let operation = finished(&app, &operation).await;
        assert_eq!(
            operation.state, "partial",
            "the peer launches should succeed but the unsafe gateway must fail"
        );
        assert!(
            operation.results.iter().any(|result| {
                result.command_id == "api"
                    && result.message.as_deref() == Some("LOCAL_GATEWAY_UNSUPPORTED")
            }),
            "the operation must identify the unsupported host listener: {:?}, {:?}",
            operation.error,
            operation.results
        );
        for peer in ["db", "secrets"] {
            assert!(
                operation
                    .results
                    .iter()
                    .any(|result| { result.command_id == peer && result.outcome == "started" }),
                "expected peer {peer} to start without the unsafe gateway"
            );
        }
        let runtime = app.runtime.entry_instance(&InstanceKey::new(&lab, "api"));
        assert!(
            !runtime.managed && !runtime.cleanup_pending,
            "the rejected listener retained a launch"
        );
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err());
        let partial = operation
            .activation_id
            .as_deref()
            .expect("the peer acquisitions belong to this partial activation");
        assert_eq!(
            release(&app, partial, Actor::desktop()).await.state,
            "succeeded"
        );
        assert_eq!(
            runtime_id(&app, &lab, "db"),
            db,
            "the independent owner keeps the database running"
        );
        let mut recorded = app
            .container_settings(&lab, "api")
            .unwrap()
            .settings
            .unwrap();
        recorded.gateway = None;
        apply_inputs(&app, &lab, "api", recorded, None).await;
    }
    let api = start(&app, &lab, "api").await;
    let worker_activation = start(&app, &lab, "worker").await;
    let worker = runtime_id(&app, &lab, "worker");
    let secrets = runtime_id(&app, &lab, "secrets");
    let before = runtime_id(&app, &lab, "api");
    let port = app
        .runtime
        .entry_instance(&InstanceKey::new(&lab, "api"))
        .container
        .unwrap()
        .gateway_port;
    match gateway_check {
        GatewayCheck::Required => {
            assert_gateway(
                port.expect("verified loopback listener"),
                "baseline:persisted-marker:secret-ok",
            )
            .await
        }
        GatewayCheck::Unsupported | GatewayCheck::Unpublished => assert_eq!(
            port, None,
            "internal-only validation cannot publish a listener"
        ),
    }
    assert_eq!(
        engine
            .invoke(&["exec", &worker, "wget", "-qO-", "http://api:8080/"])
            .await,
        "baseline:persisted-marker:secret-ok"
    );

    let scope = ImageCatalogScope {
        lab_id: lab.clone(),
        service_id: "api".into(),
    };
    let request = |restore: bool| ImagePreviewRequest {
        scope: scope.clone(),
        candidate_id: (!restore).then(|| "candidate".into()),
        restore,
        pull_requested: false,
        expected_session_id: session.clone(),
    };
    assert_eq!(
        app.preview_image_switch(request(false), Actor::desktop())
            .await
            .unwrap_err()
            .code,
        "LOCAL_INPUT_APPROVAL_REQUIRED"
    );
    let recorded = app
        .container_settings(&lab, "api")
        .unwrap()
        .settings
        .unwrap();
    apply_inputs(&app, &lab, "api", recorded, Some("candidate")).await;

    let export = || {
        app.export_portable_recipe(PortableExportRequest {
            target: PortableTarget {
                kind: PortableKind::Project,
                id: "p".into(),
            },
        })
        .unwrap()
        .projection
        .bundle
    };
    let baseline = export();
    let share = serde_json::to_string(&baseline).unwrap();
    for private in [
        ACCESS,
        SECRET,
        "HANDY_TEST_ACCESS",
        "HANDY_TEST_PRIVATE",
        "fixture-config.txt",
    ] {
        assert!(
            !share.contains(private),
            "portable output includes a private input"
        );
    }

    for (restore, expected) in [
        (false, "candidate:persisted-marker:secret-ok"),
        (true, "baseline:persisted-marker:secret-ok"),
    ] {
        let preview = app
            .preview_image_switch(request(restore), Actor::desktop())
            .await
            .unwrap();
        let operation = app
            .admit_image_operation(
                ImageSwitchRequest {
                    preview_id: preview.preview_id,
                    expected_session_id: session.clone(),
                    request_id: Uuid::new_v4().to_string(),
                },
                Actor::desktop(),
                restore,
            )
            .unwrap();
        let operation = finished(&app, &operation).await;
        assert_eq!(
            operation.state, "succeeded",
            "switch: {:?} {:?}",
            operation.error, operation.results
        );
        let receipt = serde_json::to_string(&operation).unwrap();
        assert!(
            !receipt.contains(ACCESS) && !receipt.contains(SECRET),
            "switch receipt includes the private input"
        );
        assert_eq!(
            export(),
            baseline,
            "local replacement changed the portable baseline"
        );
        let target = app
            .runtime
            .entry_instance(&InstanceKey::new(&lab, "api"))
            .container
            .unwrap();
        assert_eq!(target.gateway_port, port);
        assert_ne!(target.runtime_id.as_deref(), Some(before.as_str()));
        if let Some(port) = port {
            assert_gateway(port, expected).await;
        }
        assert_eq!(
            engine
                .invoke(&["exec", &worker, "wget", "-qO-", "http://api:8080/"])
                .await,
            expected
        );
        assert_eq!(runtime_id(&app, &lab, "db"), db);
        assert_eq!(runtime_id(&app, &lab, "worker"), worker);
        assert_eq!(runtime_id(&app, &lab, "secrets"), secrets);
    }
    for activation in [api, primary_db, worker_activation, other_db] {
        assert_eq!(
            release(
                &app,
                activation.activation_id.as_deref().unwrap(),
                Actor::desktop()
            )
            .await
            .state,
            "succeeded"
        );
    }

    let rebuilt = start(&app, &lab, "db").await;
    let rebuilt_db = runtime_id(&app, &lab, "db");
    assert_ne!(rebuilt_db, db);
    assert_eq!(
        engine
            .invoke(&["exec", &rebuilt_db, "cat", "/data/marker"])
            .await,
        "persisted-marker"
    );
    assert_eq!(
        release(
            &app,
            rebuilt.activation_id.as_deref().unwrap(),
            Actor::desktop()
        )
        .await
        .state,
        "succeeded"
    );
    let cleanup = app
        .preview_lab_cleanup(LabCleanupRequest {
            lab_id: lab,
            expected_session_id: session.clone(),
            include_durable_data: false,
        })
        .unwrap();
    assert_eq!(
        cleanup.targets.len(),
        1,
        "only the empty bridge is eligible"
    );
    let cleaned = app
        .apply_lab_cleanup(LabCleanupApply {
            lab_id: cleanup.lab_id,
            expected_session_id: session,
            preview_id: cleanup.preview_id,
            durable_data_confirmed: false,
        })
        .await
        .unwrap();
    assert!(matches!(
        cleaned.outcomes[0].1,
        crate::lab_isolation::lab_resources::CleanupOutcome::Removed
    ));
}

#[tokio::test]
#[ignore = "requires a local Linux Docker 28+ daemon and cached busybox:1.37"]
async fn live_container_settings_preserve_gateway_peers_private_inputs_and_data() {
    run_live(GatewayCheck::Required).await;
}

#[tokio::test]
#[ignore = "requires a local Docker engine that cannot expose an internal bridge gateway"]
async fn live_container_settings_fail_closed_then_preserve_internal_peers_and_data() {
    run_live(GatewayCheck::Unsupported).await;
}

#[tokio::test]
#[ignore = "requires a local Linux Docker daemon and cached busybox:1.37"]
async fn live_container_settings_preserve_unpublished_peers_private_inputs_and_data() {
    run_live(GatewayCheck::Unpublished).await;
}

async fn run_live(gateway_check: GatewayCheck) {
    assert_eq!(
        std::env::var("HANDY_LIVE_DOCKER").as_deref(),
        Ok("1"),
        "explicitly opt in to creating disposable local Docker fixtures"
    );
    let directory = std::env::temp_dir().join(format!("hl-{}", Uuid::new_v4().simple()));
    let docker_config = directory.join("docker");
    std::fs::create_dir_all(&docker_config).unwrap();
    let engine = Arc::new(Engine {
        dir: docker_config,
        prefix: format!("handy-validation-{}", Uuid::new_v4().simple()),
        labs: Mutex::new(Vec::new()),
    });
    let environment = Environment::from_values(BTreeMap::from([
        ("HANDY_TEST_ACCESS".into(), ACCESS.into()),
        ("HANDY_TEST_PRIVATE".into(), SECRET.into()),
    ]));
    let app = HandyApplication::with_environment(directory.clone(), Arc::new(environment)).unwrap();
    let result = tokio::spawn(exercise(
        app.clone(),
        engine.clone(),
        directory.clone(),
        gateway_check,
    ))
    .await;
    let stopped = app.shutdown().await;
    engine.cleanup().await;
    close_profile(app, &directory).await;
    result.unwrap();
    assert!(stopped);
}
