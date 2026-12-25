use super::*;

#[tokio::test]
async fn unknown_probe_is_not_a_stopped_service() {
    let fixture = Fixture::new();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    commands
        .iter_mut()
        .find(|c| c.id == "db")
        .unwrap()
        .status_command = Some("exit 2".into());
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::agent(),
        )
        .unwrap();
    let outcome = finished(&fixture.app, &receipt).await;
    assert_ne!(outcome.state, "succeeded");
    assert!(!fixture.directory.join("db.starts").exists());
    let snapshot = serde_json::to_value(
        fixture
            .app
            .compact_desktop_snapshot_for_lab("default")
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(snapshot["reuseFacts"]["db"]["action"], "checkStatus");
    assert_eq!(
        snapshot["runtime"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["commandId"] == "db")
            .unwrap()["statusUnknown"],
        true
    );
    fixture.close().await;
}

#[tokio::test]
async fn ordinary_target_stop_does_not_call_an_external_command() {
    let fixture = Fixture::new();
    let marker = fixture.directory.join("external.marker");
    std::fs::write(&marker, "running").unwrap();
    let snapshot = fixture.app.snapshot();
    let mut commands: Vec<_> = snapshot.config.commands.values().cloned().collect();
    let command = commands.iter_mut().find(|c| c.id == "db").unwrap();
    #[cfg(unix)]
    {
        command.status_command = Some("test -f external.marker".into());
        command.stop_command = Some("rm external.marker".into());
    }
    #[cfg(windows)]
    {
        command.status_command =
            Some("if (Test-Path external.marker) { exit 0 } else { exit 1 }".into());
        command.stop_command = Some("Remove-Item external.marker".into());
    }
    fixture
        .app
        .save_project(
            snapshot.config.projects["p"].clone(),
            commands,
            snapshot.config_revision,
        )
        .unwrap();
    fixture.app.reconcile().await;
    assert_eq!(
        fixture.app.runtime.entry("db").status,
        ProcessStatus::Running
    );
    let receipt = fixture
        .app
        .stop_desktop_target(
            &command_target("db"),
            &Uuid::new_v4().to_string(),
            &fixture.app.changes.session_id,
        )
        .unwrap();
    let result = finished(&fixture.app, &receipt[0]).await;
    assert!(marker.exists());
    assert_eq!(result.results[0].outcome, "external_or_stopped");
    let reviewed = fixture.app.snapshot().config_revision;
    let mut stop = start_request(&fixture.app, command_target("db"));
    stop.action = Action::Stop;
    let request = || stop.clone();
    let submit = |revision| {
        fixture
            .app
            .submit_external_stop(request(), Actor::agent(), "default", revision)
    };
    assert_eq!(
        submit(reviewed + 1).unwrap_err().code,
        "EXTERNAL_REVIEW_CHANGED"
    );
    assert_eq!(
        fixture
            .app
            .submit_external_stop(
                OperationRequest {
                    target: Some(group_target("first")),
                    ..request()
                },
                Actor::agent(),
                "default",
                reviewed
            )
            .unwrap_err()
            .code,
        "INVALID_ARGUMENTS"
    );
    assert!(marker.exists());
    let other = fixture
        .app
        .submit(
            start_request(&fixture.app, group_target("first")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &other).await.state, "succeeded");
    let held = fixture
        .app
        .submit_external_stop(
            OperationRequest {
                request_id: Uuid::new_v4().to_string(),
                ..request()
            },
            Actor::agent(),
            "default",
            reviewed,
        )
        .unwrap();
    assert_eq!(
        finished(&fixture.app, &held).await.results[0].outcome,
        "retained"
    );
    assert!(marker.exists());
    release(
        &fixture.app,
        other.activation_id.as_ref().unwrap(),
        Actor::agent(),
    )
    .await;
    let receipt = submit(reviewed).unwrap();
    assert_eq!(finished(&fixture.app, &receipt).await.state, "succeeded");
    assert!(!marker.exists());
    assert_eq!(submit(reviewed).unwrap().id, receipt.id);
    assert_eq!(
        fixture
            .app
            .submit_desktop_target_for_agent(request(), Actor::agent(), "default")
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    fixture.close().await;
}

#[tokio::test]
async fn previously_saved_compose_down_cannot_start() {
    let fixture = Fixture::new();
    edit_command(&fixture, "db", |command| {
        command.stop_command = Some("docker compose -f compose.yaml down".into());
    });
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::desktop(),
        )
        .unwrap();
    assert_ne!(finished(&fixture.app, &receipt).await.state, "succeeded");
    assert!(!fixture.directory.join("db.starts").exists());
    fixture.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "Requires local /var/run/docker.sock, Docker Compose and cached busybox:1.37"]
async fn exact_compose_pilot() {
    use std::process::Command;
    fn docker(args: &[&str]) -> String {
        let out = Command::new("docker")
            .args(["--host", "unix:///var/run/docker.sock"])
            .args(args)
            .env_remove("DOCKER_CONTEXT")
            .env_remove("DOCKER_HOST")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
    struct Pilot {
        name: String,
        ids: Vec<String>,
    }
    impl Drop for Pilot {
        fn drop(&mut self) {
            for id in &self.ids {
                if docker(&[
                    "inspect",
                    "--format",
                    r#"{{index .Config.Labels "handy.pilot"}}"#,
                    id,
                ]) == self.name
                {
                    docker(&["rm", "-f", id]);
                }
            }
            let volume = format!("{}_data", self.name);
            if docker(&[
                "volume",
                "inspect",
                "--format",
                r#"{{index .Labels "handy.pilot"}}"#,
                &volume,
            ]) == self.name
            {
                docker(&["volume", "rm", &volume]);
            }
        }
    }
    let fixture = Fixture::new();
    let name = format!("handy-pilot-{}", Uuid::new_v4().simple());
    let file = fixture.directory.join("compose.yaml");
    std::fs::write(
        &file,
        format!(
            r#"services:
  rabbitmq:
    image: busybox:1.37
    network_mode: none
    command: ["sleep","600"]
    labels: {{handy.pilot: "{name}"}}
    volumes: ["data:/data"]
  peer:
    image: busybox:1.37
    network_mode: none
    labels: {{handy.pilot: "{name}"}}
    command: ["sleep","600"]
volumes:
  data:
    labels: {{handy.pilot: "{name}"}}
"#
        ),
    )
    .unwrap();
    let compose = |args: &[&str]| {
        docker(
            &[
                &["compose", "-p", &name, "-f", file.to_str().unwrap()][..],
                args,
            ]
            .concat(),
        )
    };
    compose(&["create", "--pull", "never"]);
    let db = compose(&["ps", "-aq", "rabbitmq"]);
    let peer = compose(&["ps", "-aq", "peer"]);
    let _pilot = Pilot {
        name: name.clone(),
        ids: vec![db.clone(), peer.clone()],
    };
    docker(&["start", &db, &peer]);
    docker(&["exec", &db, "sh", "-c", "echo intact > /data/marker"]);
    let state = |id: &str| {
        docker(&[
            "inspect",
            "--format",
            "{{.State.Status}} {{.State.StartedAt}}",
            id,
        ])
    };
    let original = state(&db);
    let neighbor = state(&peer);
    std::fs::write(
        fixture.directory.join("bridge.py"),
        include_str!("../../scripts/compose-service.py"),
    )
    .unwrap();
    edit_command(&fixture, "db", |command| {
        command.command = format!("exec python3 bridge.py run {name} rabbitmq");
        command.status_command = Some(format!("python3 bridge.py status {name} rabbitmq"));
    });
    for external in [true, false] {
        let start = |group| {
            fixture
                .app
                .submit(
                    start_request(&fixture.app, group_target(group)),
                    Actor::agent(),
                )
                .unwrap()
        };
        let first = start("first");
        let second = start("second");
        for receipt in [&first, &second] {
            let operation = finished(&fixture.app, receipt).await;
            assert_eq!(operation.state, "succeeded", "{:?}", operation.results);
        }
        timeout(Duration::from_secs(5), async {
            while !state(&db).starts_with("running ") {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let active = state(&db);
        assert_eq!(fixture.app.runtime.entry("db").managed, !external);
        let snapshot = fixture
            .app
            .compact_desktop_snapshot_for_lab("default")
            .unwrap()
            .0;
        assert_eq!(
            snapshot.reuse_facts["db"].ownership_count,
            if external { 0 } else { 2 }
        );
        assert_eq!(
            release(
                &fixture.app,
                first.activation_id.as_ref().unwrap(),
                Actor::agent()
            )
            .await
            .state,
            "succeeded"
        );
        assert_eq!(state(&db), active);
        assert_eq!(
            release(
                &fixture.app,
                second.activation_id.as_ref().unwrap(),
                Actor::agent()
            )
            .await
            .state,
            "succeeded"
        );
        if external {
            assert_eq!(state(&db), original);
            docker(&["stop", "-t", "1", &db]);
        } else {
            assert!(
                state(&db).starts_with("exited "),
                "{:?}",
                fixture.app.runtime.entry("db")
            );
        }
    }
    docker(&["start", &db]);
    assert_eq!(docker(&["exec", &db, "cat", "/data/marker"]), "intact");
    assert_eq!(state(&peer), neighbor);
    fixture.close().await;
}

#[tokio::test]
async fn foreground_stop_requires_a_confirmed_stopped_probe() {
    let fixture = Fixture::new();
    edit_command(&fixture, "db", |command| {
        #[cfg(unix)]
        let probe = "if test -f unavailable; then exit 2; fi; test -f still-running";
        #[cfg(windows)]
        let probe = "if (Test-Path unavailable) { exit 2 }; if (Test-Path still-running) { exit 0 }; exit 1";
        command.status_command = Some(probe.into());
    });
    let receipt = fixture
        .app
        .submit(
            start_request(&fixture.app, command_target("db")),
            Actor::agent(),
        )
        .unwrap();
    assert_eq!(finished(&fixture.app, &receipt).await.state, "succeeded");
    let activation = receipt.activation_id.as_ref().unwrap();
    for marker in ["unavailable", "still-running"] {
        let path = fixture.directory.join(marker);
        std::fs::write(&path, "1").unwrap();
        let result = release(&fixture.app, activation, Actor::agent()).await;
        assert_eq!(result.state, "failed");
        assert!(fixture.app.runtime.entry("db").cleanup_pending);
        std::fs::remove_file(path).unwrap();
    }
    assert_eq!(
        release(&fixture.app, activation, Actor::agent())
            .await
            .state,
        "succeeded"
    );
    assert!(!fixture.app.runtime.entry("db").cleanup_pending);
    fixture.close().await;
}
