use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::OnceLock;

/// Execution-only data. Never Serialize or Debug this type.
pub struct Environment {
    pub values: BTreeMap<OsString, OsString>,
    secrets: Vec<String>,
}

impl Environment {
    pub fn capture() -> Self {
        Self::from_values(std::env::vars_os().collect())
    }

    pub fn from_values(values: BTreeMap<OsString, OsString>) -> Self {
        let mut secrets: Vec<_> = values
            .iter()
            .filter(|(key, _)| looks_sensitive_key(&key.to_string_lossy()))
            .flat_map(|(_, value)| {
                let value = value.to_string_lossy().into_owned();
                let mut parts = vec![value.clone()];
                parts.extend(value.lines().map(str::to_owned));
                parts
            })
            .filter(|value| !value.is_empty())
            .collect();
        secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
        Self { values, secrets }
    }

    pub(crate) fn with_additional_secrets<'a>(
        mut self,
        values: impl Iterator<Item = &'a OsString>,
    ) -> Self {
        for value in values {
            let value = value.to_string_lossy();
            if !value.is_empty() {
                self.secrets.push(value.to_string());
                self.secrets.extend(
                    value
                        .lines()
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned),
                );
            }
        }
        self.secrets
            .sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        self
    }

    pub fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for value in &self.secrets {
            text = text.replace(value, "[redacted]");
        }
        static ASSIGNMENT: OnceLock<Regex> = OnceLock::new();
        let pattern = ASSIGNMENT.get_or_init(|| {
            Regex::new(r#"(?i)((?:[\w-]*(?:password|passwd|secret|token|credential|api[_-]?key|access[_-]?key|private[_-]?key)[\w-]*)[\s\"']*[:=]\s*)(?:\"[^\"]*\"|'[^']*'|[^\s,;]+)"#).unwrap()
        });
        text = pattern.replace_all(&text, "${1}[redacted]").into_owned();
        static BEARER: OnceLock<Regex> = OnceLock::new();
        text = BEARER
            .get_or_init(|| Regex::new(r"(?i)(bearer\s+)[a-z0-9._~+/=-]+").unwrap())
            .replace_all(&text, "${1}[redacted]")
            .into_owned();
        static USERINFO: OnceLock<Regex> = OnceLock::new();
        USERINFO
            .get_or_init(|| Regex::new(r"(://)[^\s/@:]+:[^\s/@]+@").unwrap())
            .replace_all(&text, "${1}[redacted]@")
            .into_owned()
    }

    /// Project only human-authored text; identifiers and protocol fields are public routing data.
    pub fn project_agent(&self, value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.project_agent(item)),
            Value::Object(items) => {
                items.remove("originalIntent");
                items.remove("observedServiceIds");
                items.remove("acquiredGenerations");
                items.remove("readinessGraph");
                items.remove("peerSettings");
                for (key, value) in items {
                    if matches!(key.as_str(), "projects" | "commands" | "groups")
                        && value.is_object()
                    {
                        for item in value.as_object_mut().unwrap().values_mut() {
                            self.project_agent(item);
                        }
                    } else if matches!(key.as_str(), "command" | "stopCommand" | "statusCommand") {
                        if value.is_string() {
                            *value = Value::String("[legacy shell text withheld]".into());
                        } else {
                            self.project_agent(value);
                        }
                    } else if matches!(
                        key.as_str(),
                        "name" | "baseDir" | "cwd" | "message" | "startupWarning" | "text" | "tag"
                    ) {
                        if let Value::String(text) = value {
                            *text = self.redact(text);
                        }
                    } else {
                        self.project_agent(value);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Legacy IDs are routing data, unless they themselves resemble credentials.
pub fn safe_routing_id(id: &str) -> bool {
    if id.chars().any(char::is_control) {
        return false;
    }
    static CREDENTIAL: OnceLock<Regex> = OnceLock::new();
    !CREDENTIAL.get_or_init(|| Regex::new(r"(?i)(bearer\s+|://[^/\s]*@|(?:password|passwd|secret|token|credential|api[_-]?key|access[_-]?key|private[_-]?key)\s*[:=])").unwrap()).is_match(id)
}

fn safe_instance_route(id: &str) -> bool {
    let Some((length, pair)) = id.split_once(':') else {
        return false;
    };
    let Some((lab, command)) = length
        .parse::<usize>()
        .ok()
        .and_then(|length| pair.split_at_checked(length))
    else {
        return false;
    };
    crate::application::validate_lab(lab).is_ok() && safe_routing_id(command)
}

pub fn safe_agent_routes(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(safe_agent_routes),
        Value::Object(items) => items.iter().all(|(key, value)| {
            if key == "instanceId" {
                value.as_str().is_some_and(safe_instance_route)
            } else if matches!(
                key.as_str(),
                "instanceIds" | "currentInstanceIds" | "affectedActiveInstances"
            ) {
                value.as_array().is_some_and(|ids| {
                    ids.iter()
                        .all(|id| id.as_str().is_some_and(safe_instance_route))
                })
            } else if matches!(
                key.as_str(),
                "id" | "projectId"
                    | "commandId"
                    | "activationId"
                    | "labId"
                    | "serviceId"
                    | "bindingId"
                    | "candidateId"
                    | "sourceId"
            ) {
                value
                    .as_str()
                    .map_or_else(|| safe_agent_routes(value), safe_routing_id)
            } else if matches!(key.as_str(), "commandIds" | "serviceIds") {
                value.as_array().is_none_or(|items| {
                    items
                        .iter()
                        .all(|item| item.as_str().is_none_or(safe_routing_id))
                })
            } else if matches!(key.as_str(), "projects" | "commands" | "groups") {
                value.as_object().map_or_else(
                    || safe_agent_routes(value),
                    |items| {
                        items
                            .iter()
                            .all(|(id, item)| safe_routing_id(id) && safe_agent_routes(item))
                    },
                )
            } else {
                safe_agent_routes(value)
            }
        }),
        _ => true,
    }
}

pub(crate) fn looks_sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "API_KEY",
        "APIKEY",
        "ACCESS_KEY",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|part| key.contains(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_environment_values_assignments_bearer_and_urls() {
        let env = Environment::from_values(BTreeMap::from([
            ("AWS_SECRET_ACCESS_KEY".into(), "a-private-value".into()),
            ("PATH".into(), "/bin".into()),
        ]));
        let output = env.redact(
            "a-private-value PASSWORD='inline secret' Bearer abc.def https://user:pass@host /bin",
        );
        assert!(!output.contains("a-private-value"));
        assert!(!output.contains("inline secret"));
        assert!(!output.contains("abc.def"));
        assert!(!output.contains("user:pass"));
        assert!(output.contains("/bin"));
    }

    #[test]
    fn projections_preserve_routing_fields_and_redact_text() {
        let env = Environment::from_values(BTreeMap::from([("API_KEY".into(), "api".into())]));
        let mut value = serde_json::json!({"id":"api", "status":"api", "name":"api", "command":"echo api", "originalIntent":{"id":"api"}});
        env.project_agent(&mut value);
        assert_eq!(value["id"], "api");
        assert_eq!(value["status"], "api");
        assert_eq!(value["name"], "[redacted]");
        assert_eq!(value["command"], "[legacy shell text withheld]");
        assert!(value.get("originalIntent").is_none());
        assert!(safe_routing_id("api"));
        assert!(!safe_routing_id("token=secret"));
        assert!(!safe_routing_id("id\nnext"));
        assert!(!safe_agent_routes(
            &serde_json::json!({"entries":[{"commandId":"token=private"}]})
        ));
        assert!(!safe_agent_routes(
            &serde_json::json!({"results":[{"commandId":"secret=value"}]})
        ));
        let mut tricky = serde_json::json!({"config":{"commands":{"originalIntent":{"id":"originalIntent","command":"hidden"}}}});
        env.project_agent(&mut tricky);
        assert_eq!(
            tricky["config"]["commands"]["originalIntent"]["id"],
            "originalIntent"
        );
    }

    #[test]
    fn multiline_credentials_are_redacted_when_output_one_line_at_a_time() {
        let env = Environment::from_values(BTreeMap::from([(
            "PRIVATE_KEY".into(),
            "-----BEGIN PRIVATE KEY-----\nprivate-key-body\n-----END PRIVATE KEY-----".into(),
        )]));
        assert_eq!(env.redact("private-key-body"), "[redacted]");
    }
}
