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
async fn rotated_credentials_are_revoked_and_reopening_disables_access() {
    let profile = TempProfile::new();
    let app = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(app.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled);
    let connection_file = PathBuf::from(endpoint.set_enabled(true).unwrap().connection_file);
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
    let reopened = HandyApplication::open(profile.0.clone()).unwrap();
    let endpoint = LocalEndpoint::start(reopened.clone(), &profile.0).unwrap();
    assert!(!endpoint.status().enabled);
    assert!(!connection_file.exists());
    assert!(connect(&old_credentials).await.is_err());
    endpoint.set_enabled(true).unwrap();
    assert!(connect(&connection_file).await.is_ok());
    drop(endpoint);
    reopened.shutdown().await;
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
