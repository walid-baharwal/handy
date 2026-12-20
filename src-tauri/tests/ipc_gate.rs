#![cfg(feature = "core")]

use handy_lib::application::HandyApplication;
use handy_lib::ipc::{bridge, connect, InstanceGuard, LocalEndpoint};
use std::fs;
use std::path::PathBuf;
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

struct TempProfile(PathBuf);

impl TempProfile {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for TempProfile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn bridge_without_desktop_does_not_initialize_profile() {
    let profile = TempProfile::new();
    let error = bridge(profile.0.join("ipc/connection.json"))
        .await
        .unwrap_err();
    assert!(error.starts_with("HANDY_UNAVAILABLE"));
    assert!(fs::read_dir(&profile.0).unwrap().next().is_none());
}

#[tokio::test]
async fn rotated_credentials_are_revoked_and_reopening_issues_a_fresh_credential() {
    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled);
    let connection_file = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    endpoint.set_definition_edits(true).unwrap();
    let preference_file = profile.0.join("ipc/access.v1.json");
    let settings: serde_json::Value =
        serde_json::from_slice(&fs::read(&preference_file).unwrap()).unwrap();
    assert_eq!(
        settings,
        serde_json::json!({
            "enabled":true, "definitionEdits":true, "fullAgentControl":false
        })
    );
    let old_credentials = profile.0.join("ipc/previous.json");
    fs::copy(&connection_file, &old_credentials).unwrap();
    assert!(connect(&connection_file).await.is_ok());

    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let directory = connection_file.parent().unwrap();
        let directory_metadata = fs::metadata(directory).unwrap();
        let credential: serde_json::Value =
            serde_json::from_slice(&fs::read(&connection_file).unwrap()).unwrap();
        let socket = PathBuf::from(credential["endpoint"].as_str().unwrap());
        let socket_metadata = fs::metadata(&socket).unwrap();
        assert_eq!(
            fs::metadata(socket.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        let file_metadata = fs::metadata(&connection_file).unwrap();
        assert_eq!(directory_metadata.mode() & 0o777, 0o700);
        assert!(socket_metadata.file_type().is_socket());
        assert_eq!(socket_metadata.mode() & 0o777, 0o600);
        assert_eq!(file_metadata.mode() & 0o077, 0);
        let policy_metadata = fs::metadata(&preference_file).unwrap();
        assert_eq!(policy_metadata.mode() & 0o077, 0);
        assert_eq!(policy_metadata.uid(), directory_metadata.uid());
        assert_eq!(socket_metadata.uid(), directory_metadata.uid());
        assert_eq!(file_metadata.uid(), directory_metadata.uid());
    }

    endpoint.set_enabled(true).unwrap();
    let error = connect(&old_credentials).await.err().unwrap();
    assert!(error.starts_with("MCP_ACCESS_DENIED"));
    assert!(connect(&connection_file).await.is_ok());
    let current_credentials = fs::read(&connection_file).unwrap();

    drop(endpoint);
    app.shutdown().await;
    drop(app);
    timeout(Duration::from_secs(5), async {
        loop {
            match InstanceGuard::acquire(&profile.0) {
                Ok(_owner) => break,
                Err(error) if error.contains("HANDY_ALREADY_RUNNING") => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Could not reacquire fixture ownership: {error}"),
            }
        }
    })
    .await
    .expect("desktop IPC tasks did not release the owner");

    // Restore only the connection file to model a desktop that exited before deleting it.
    fs::write(&connection_file, current_credentials).unwrap();
    let crash_credentials = profile.0.join("ipc/before-reopen.json");
    fs::copy(&connection_file, &crash_credentials).unwrap();
    let reopened = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(reopened.clone(), &profile.0).unwrap();
    assert!(endpoint.status().enabled && endpoint.status().definition_edits_enabled);
    assert!(!endpoint.status().full_agent_control_enabled);
    assert!(connect(&old_credentials).await.is_err());
    assert!(connect(&crash_credentials).await.is_err());
    assert!(
        fs::read(&crash_credentials).unwrap() != fs::read(&connection_file).unwrap(),
        "Reopen reused the stale connection descriptor"
    );
    assert!(connect(&connection_file).await.is_ok());
    endpoint.set_enabled(false).unwrap();
    assert!(!connection_file.exists());
    drop(endpoint);
    reopened.shutdown().await;
}

#[tokio::test]
async fn malformed_saved_policy_and_failed_credential_publication_leave_access_off() {
    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    let connection = PathBuf::from(status.connection_file);
    drop(endpoint);
    let preference_file = profile.0.join("ipc/access.v1.json");
    fs::write(
        &preference_file,
        r#"{"enabled":true,"definitionEdits":true}"#,
    )
    .unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let status = endpoint.status();
    assert!(
        !status.enabled && !status.definition_edits_enabled && !status.full_agent_control_enabled
    );
    assert!(endpoint.startup_warning().is_some());
    assert!(!connection.exists());
    fs::create_dir(&connection).unwrap();
    assert!(endpoint.set_enabled(true).is_err());
    assert!(!endpoint.status().enabled);
    assert!(connect(&connection).await.is_err());
    fs::remove_dir(&connection).unwrap();
    drop(endpoint);
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled && !connection.exists());
    drop(endpoint);
    assert!(app.shutdown().await);
}

#[tokio::test]
async fn a_failed_tier_downgrade_revokes_live_access_before_returning_an_error() {
    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let connection = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    endpoint.set_full_agent_control(true).unwrap();
    let saved = profile.0.join("ipc/access.v1.json");
    fs::remove_file(&saved).unwrap();
    fs::create_dir(&saved).unwrap();
    assert!(endpoint.set_full_agent_control(false).is_err());
    let status = endpoint.status();
    assert!(
        !status.enabled && !status.definition_edits_enabled && !status.full_agent_control_enabled
    );
    assert!(!connection.exists());
    drop(endpoint);
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled && endpoint.startup_warning().is_some());
    drop(endpoint);
    assert!(app.shutdown().await);
}

#[cfg(unix)]
#[tokio::test]
async fn restored_policy_symlinks_and_public_files_are_ignored() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    let status = endpoint.set_enabled(true).unwrap();
    drop(endpoint);
    let saved = profile.0.join("ipc/access.v1.json");
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o644)).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled && endpoint.startup_warning().is_some());
    drop(endpoint);

    let other = profile.0.join("copied-policy.json");
    fs::rename(&saved, &other).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&other, &saved).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled && endpoint.startup_warning().is_some());
    assert!(!PathBuf::from(status.connection_file).exists());

    // Previous fixed staging names in a restored profile cannot be followed on a fresh grant.
    let unrelated = profile.0.join("unrelated.txt");
    fs::write(&unrelated, "unchanged").unwrap();
    symlink(&unrelated, profile.0.join("ipc/connection.tmp")).unwrap();
    symlink(&unrelated, profile.0.join("ipc/access.v1.tmp")).unwrap();
    assert!(endpoint.set_enabled(true).unwrap().enabled);
    assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unchanged");
    assert!(fs::symlink_metadata(&saved).unwrap().is_file());
    drop(endpoint);
    assert!(app.shutdown().await);
}

#[cfg(unix)]
#[tokio::test]
async fn long_profile_paths_use_a_private_short_socket_and_clean_it_up() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let profile = TempProfile::new();
    let directory = profile.0.join("long profile ".repeat(12));
    let app = HandyApplication::open(directory.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &directory).unwrap();
    let connection_file = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
    assert_eq!(connection_file, directory.join("ipc/connection.json"));
    let connection: serde_json::Value =
        serde_json::from_slice(&fs::read(&connection_file).unwrap()).unwrap();
    let socket = PathBuf::from(connection["endpoint"].as_str().unwrap());
    let socket_dir = socket.parent().unwrap();
    assert!(!socket.starts_with(&directory));

    let socket_metadata = fs::metadata(&socket).unwrap();
    let directory_metadata = fs::metadata(socket_dir).unwrap();
    let file_metadata = fs::metadata(&connection_file).unwrap();
    assert!(socket_metadata.file_type().is_socket());
    assert_eq!(directory_metadata.mode() & 0o777, 0o700);
    assert_eq!(socket_metadata.mode() & 0o777, 0o600);
    assert_eq!(file_metadata.mode() & 0o077, 0);
    assert_eq!(socket_metadata.uid(), file_metadata.uid());
    assert_eq!(directory_metadata.uid(), file_metadata.uid());
    assert!(connect(&connection_file).await.is_ok());

    drop(endpoint);
    assert!(!socket.exists());
    assert!(!socket_dir.exists());
    assert!(!connection_file.exists());
    app.shutdown().await;
}
