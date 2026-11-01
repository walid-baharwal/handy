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
            .filter(|(key, _)| sensitive_key(&key.to_string_lossy()))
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

    pub fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.redact(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.redact_value(item)),
            Value::Object(items) => {
                for (key, value) in items {
                    if sensitive_key(key) {
                        *value = Value::String("[redacted]".into());
                    } else {
                        self.redact_value(value);
                    }
                }
            }
            _ => {}
        }
    }
}

fn sensitive_key(key: &str) -> bool {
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
    fn multiline_credentials_are_redacted_when_output_one_line_at_a_time() {
        let env = Environment::from_values(BTreeMap::from([(
            "PRIVATE_KEY".into(),
            "-----BEGIN PRIVATE KEY-----\nprivate-key-body\n-----END PRIVATE KEY-----".into(),
        )]));
        assert_eq!(env.redact("private-key-body"), "[redacted]");
    }
}
