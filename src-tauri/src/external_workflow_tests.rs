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
    let request = || OperationRequest {
        request_id: stop.request_id.clone(),
        expected_session_id: stop.expected_session_id.clone(),
        action: Action::Stop,
        target: stop.target.clone(),
        activation_id: None,
    };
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
