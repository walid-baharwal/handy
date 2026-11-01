use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub session_id: String,
    pub revision: u64,
}

pub struct Changes {
    pub session_id: String,
    revision: AtomicU64,
    sender: broadcast::Sender<Change>,
}

impl Changes {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(128);
        Self {
            session_id: Uuid::new_v4().to_string(),
            revision: AtomicU64::new(1),
            sender,
        }
    }

    pub fn current(&self) -> Change {
        Change {
            session_id: self.session_id.clone(),
            revision: self.revision.load(Ordering::SeqCst),
        }
    }

    pub fn notify(&self) {
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.sender.send(Change {
            session_id: self.session_id.clone(),
            revision,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.sender.subscribe()
    }
}
