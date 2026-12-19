use serde::Serialize;
use std::sync::Mutex;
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
    revision: Mutex<u64>,
    sender: broadcast::Sender<Change>,
}

impl Changes {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(128);
        Self {
            session_id: Uuid::new_v4().to_string(),
            revision: Mutex::new(1),
            sender,
        }
    }

    pub fn current(&self) -> Change {
        Change {
            session_id: self.session_id.clone(),
            revision: *self.revision.lock().unwrap(),
        }
    }

    pub fn notify(&self) {
        let mut revision = self.revision.lock().unwrap();
        *revision += 1;
        let _ = self.sender.send(Change {
            session_id: self.session_id.clone(),
            revision: *revision,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.sender.subscribe()
    }
}
