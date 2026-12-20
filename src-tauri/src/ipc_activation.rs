//! Profile-scoped window activation. This prelude never creates an MCP session.
#[cfg(any(feature = "desktop", test))]
use super::{check_peer, preferences::read_private_file, socket_name};
#[cfg(any(feature = "desktop", test))]
use interprocess::local_socket::tokio::{prelude::*, Stream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
#[cfg(any(feature = "desktop", test))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
#[cfg(any(feature = "desktop", test))]
use tokio::time::{sleep, timeout, Duration, Instant};
use uuid::Uuid;

const FILE_NAME: &str = "activate-window.v1.json";
pub(super) const PREFIX: &str = "SHOW ";
pub(super) const ACK: &[u8] = b"SHOWN\n";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Discovery {
    profile: String,
    endpoint: String,
    proof: String,
}

#[derive(Clone)]
pub(super) struct Activation {
    prelude: String,
    requests: mpsc::Sender<()>,
}

pub(super) struct Publication(PathBuf);

impl Drop for Publication {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn profile_key(directory: &Path) -> std::io::Result<String> {
    let path = directory.canonicalize()?;
    Ok(format!(
        "{:x}",
        Sha256::digest(path.as_os_str().as_encoded_bytes())
    ))
}

impl Activation {
    pub(super) fn publish(
        ipc_directory: &Path,
        endpoint: &str,
        requests: mpsc::Sender<()>,
    ) -> Result<(Self, Publication), String> {
        let profile = ipc_directory
            .parent()
            .ok_or_else(|| "Could not locate the Handy profile".to_owned())?;
        let profile = profile_key(profile)
            .map_err(|_| "Could not identify the Handy profile for window activation")?;
        if !super::trusted_directory(ipc_directory) {
            return Err("Handy's local activation directory is not private".into());
        }
        let record = Discovery {
            profile,
            endpoint: endpoint.into(),
            proof: Uuid::new_v4().simple().to_string(),
        };
        let target = ipc_directory.join(FILE_NAME);
        if crate::store::replace_private_json_unique(&target, &record).is_err() {
            let _ = std::fs::remove_file(&target);
            return Err("Could not publish Handy's local window activation endpoint".into());
        }
        Ok((
            Self {
                prelude: format!("{PREFIX}{} {}", record.profile, record.proof),
                requests,
            },
            Publication(target),
        ))
    }

    pub(super) fn request_window(&self, prelude: &str) -> bool {
        if prelude != self.prelude {
            return false;
        }
        !matches!(
            self.requests.try_send(()),
            Err(mpsc::error::TrySendError::Closed(()))
        )
    }
}

#[cfg(any(feature = "desktop", test))]
pub(super) async fn request(directory: &Path) -> Result<(), String> {
    let unavailable =
        || "Handy is already running, but its window could not be reopened".to_owned();
    let profile = profile_key(directory).map_err(|_| unavailable())?;
    let record = directory.join("ipc").join(FILE_NAME);
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(bytes) = read_private_file(&record, 4096) {
            let discovery: Discovery = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
            if discovery.profile != profile
                || discovery.proof.len() != 32
                || !discovery.proof.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(unavailable());
            }
            if timeout(Duration::from_millis(300), deliver(discovery))
                .await
                .is_ok_and(|result| result.is_ok())
            {
                return Ok(());
            }
        }
        if Instant::now() >= limit {
            return Err(unavailable());
        }
        sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(any(feature = "desktop", test))]
async fn deliver(discovery: Discovery) -> std::io::Result<()> {
    let mut stream = Stream::connect(socket_name(&discovery.endpoint)?).await?;
    check_peer(&stream)?;
    stream
        .write_all(format!("{PREFIX}{} {}\n", discovery.profile, discovery.proof).as_bytes())
        .await?;
    stream.flush().await?;
    let mut reply = [0; ACK.len()];
    stream.read_exact(&mut reply).await?;
    if reply == ACK {
        Ok(())
    } else {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::HandyApplication;
    use crate::ipc::LocalEndpoint;

    #[tokio::test]
    async fn activation_is_profile_scoped_and_works_with_automation_disabled() {
        let first = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let second = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(first.clone()).unwrap();
        let (sender, mut requests) = mpsc::channel(1);
        let endpoint =
            LocalEndpoint::start_with_desktop_controls(app.clone(), &first, None, Some(sender))
                .unwrap();
        assert!(!endpoint.status().enabled);
        assert!(!first.join("ipc/connection.json").exists());
        request(&first).await.unwrap();
        assert_eq!(requests.try_recv(), Ok(()));
        assert!(HandyApplication::open(first.clone()).is_err());

        let other = HandyApplication::open(second.clone()).unwrap();
        let other_endpoint = LocalEndpoint::start(other.clone(), &second).unwrap();
        let copied = std::fs::read(first.join("ipc").join(FILE_NAME)).unwrap();
        let copied: Discovery = serde_json::from_slice(&copied).unwrap();
        crate::store::write_private_json(&second.join("ipc").join(FILE_NAME), &copied).unwrap();
        assert!(request(&second).await.is_err());
        let mismatched_profile = Discovery {
            profile: profile_key(&second).unwrap(),
            ..copied
        };
        assert!(
            deliver(mismatched_profile).await.is_err(),
            "the owner must verify scope too"
        );
        assert_eq!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        assert!(!endpoint.status().enabled);

        drop(endpoint);
        assert!(!first.join("ipc").join(FILE_NAME).exists());
        drop(other_endpoint);
        crate::core_tests::close_profile(app, &first).await;
        crate::core_tests::close_profile(other, &second).await;
    }
}
