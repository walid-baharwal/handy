use crate::application::AppError;
use crate::ipc::Access;
use serde_json::{json, Value};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
pub(crate) struct AgentQuit(pub(crate) Option<mpsc::Sender<()>>);

impl AgentQuit {
    pub(crate) fn request(&self, confirmed: bool) -> Result<(), AppError> {
        if !confirmed {
            return Err(AppError::new(
                "CONTROL_CONFIRMATION_REQUIRED",
                "Set confirm to true to quit Handy and release its managed services",
            ));
        }
        let unavailable = || {
            AppError::new(
                "DESKTOP_CONTROL_UNAVAILABLE",
                "Graceful quit is available only from the running desktop",
            )
        };
        let sender = self.0.as_ref().ok_or_else(unavailable)?;
        match sender.try_send(()) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(())) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(())) => Err(unavailable()),
        }
    }
}

pub(crate) fn action() -> Value {
    json!({
        "action": "quit_handy",
        "description": "Ask the running desktop to quit gracefully and release managed services.",
        "inputExample": {},
        "inputSchema": {"type": "object", "additionalProperties": false},
        "destructive": true
    })
}

pub(crate) fn dispatch(
    access: &Access,
    token: &str,
    input: Value,
    confirmed: bool,
) -> Result<Value, AppError> {
    if !input.as_object().is_some_and(|object| object.is_empty()) {
        return Err(AppError::new(
            "INVALID_ARGUMENTS",
            "quit_handy takes an empty input",
        ));
    }
    access.request_graceful_quit(token, confirmed)?;
    Ok(json!({"accepted": true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::HandyApplication;
    use crate::ipc::LocalEndpoint;
    use std::fs;
    use uuid::Uuid;

    #[tokio::test]
    async fn only_confirmed_full_access_can_enqueue_graceful_desktop_quit() {
        let profile = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(profile.clone()).unwrap();
        let (sender, mut accepted) = mpsc::channel(1);
        let endpoint =
            LocalEndpoint::start_with_agent_quit(app.clone(), &profile, Some(sender)).unwrap();
        let connection = endpoint.set_enabled(true).unwrap().connection_file;
        let credential: Value = serde_json::from_slice(&fs::read(&connection).unwrap()).unwrap();
        let token = credential["token"].as_str().unwrap();
        let invoke = |confirmed| dispatch(&endpoint.access, token, json!({}), confirmed);

        assert_eq!(
            invoke(true).unwrap_err().code,
            "FULL_AGENT_CONTROL_DISABLED"
        );
        assert!(accepted.try_recv().is_err());
        endpoint.set_full_agent_control(true).unwrap();
        assert_eq!(
            invoke(false).unwrap_err().code,
            "CONTROL_CONFIRMATION_REQUIRED"
        );
        assert!(accepted.try_recv().is_err());
        assert_eq!(invoke(true).unwrap(), json!({"accepted": true}));
        assert_eq!(invoke(true).unwrap(), json!({"accepted": true}));
        assert_eq!(accepted.try_recv(), Ok(()));
        assert!(accepted.try_recv().is_err());
        endpoint.set_enabled(true).unwrap();
        assert_eq!(invoke(true).unwrap_err().code, "ACCESS_REVOKED");
        assert!(accepted.try_recv().is_err());

        drop(accepted);
        let fresh: Value = serde_json::from_slice(&fs::read(&connection).unwrap()).unwrap();
        endpoint.set_full_agent_control(true).unwrap();
        assert_eq!(
            dispatch(
                &endpoint.access,
                fresh["token"].as_str().unwrap(),
                json!({}),
                true
            )
            .unwrap_err()
            .code,
            "DESKTOP_CONTROL_UNAVAILABLE"
        );

        drop(endpoint);
        crate::core_tests::close_profile(app, &profile).await;
    }
}
