use crate::application::AppError;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::time::timeout;

pub(crate) const MAX_ENDPOINTS: usize = 128;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointScheme {
    Http,
    Https,
}

impl EndpointScheme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointApproval {
    pub id: Option<String>,
    pub name: String,
    pub scheme: EndpointScheme,
    pub host: String,
    pub port: u16,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveApprovedEndpointRequest {
    pub endpoint: EndpointApproval,
    pub expected_config_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveApprovedEndpointRequest {
    pub id: String,
    pub expected_config_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ApprovedEndpoint {
    pub(crate) name: String,
    scheme: EndpointScheme,
    host: String,
    port: u16,
    path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointView {
    pub id: String,
    pub name: String,
    pub scheme: EndpointScheme,
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointObservation {
    pub endpoint_id: String,
    pub status_code: u16,
    pub elapsed_ms: u64,
    pub observed_at: u64,
}

fn invalid(message: &str) -> AppError {
    AppError::new("INVALID_ENDPOINT", message)
}

fn normalized_host(host: &str) -> Option<String> {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(addr) = host.parse::<IpAddr>() {
        return Some(addr.to_string());
    }
    if host.len() > 253 {
        return None;
    }
    let labels: Vec<_> = host.split('.').collect();
    if labels.iter().all(|label| {
        label.bytes().all(|byte| byte.is_ascii_digit())
            || label
                .to_ascii_lowercase()
                .strip_prefix("0x")
                .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
    }) {
        // Require standard IP syntax for numeric authorities.
        return None;
    }
    if !labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && label
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

impl TryFrom<EndpointApproval> for ApprovedEndpoint {
    type Error = AppError;

    fn try_from(input: EndpointApproval) -> Result<Self, Self::Error> {
        let endpoint = Self {
            name: input.name.trim().into(),
            scheme: input.scheme,
            host: normalized_host(&input.host).ok_or_else(|| {
                invalid("Use a hostname or IP address without credentials, a path or a port")
            })?,
            port: input.port,
            path: input.path,
        };
        endpoint.validate()?;
        Ok(endpoint)
    }
}

impl ApprovedEndpoint {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        if self.name.is_empty() || self.name.len() > 128 || self.name.chars().any(char::is_control)
        {
            return Err(invalid("Enter a display name of at most 128 bytes"));
        }
        if normalized_host(&self.host).as_deref() != Some(&self.host) || self.port == 0 {
            return Err(invalid("Use a valid approved host and port"));
        }
        if self.path.len() > 512
            || !self.path.starts_with('/')
            || self.path.starts_with("//")
            || self.path.split('/').any(|part| matches!(part, "." | ".."))
            || !self.path.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~')
            })
        {
            return Err(invalid(
                "Use an absolute endpoint path without parameters or URL escapes",
            ));
        }
        Ok(())
    }

    pub(crate) fn view(&self, id: &str, desktop: bool) -> EndpointView {
        EndpointView {
            id: id.into(),
            name: self.name.clone(),
            scheme: self.scheme,
            host: self.host.clone(),
            port: self.port,
            path: desktop.then(|| self.path.clone()),
        }
    }

    fn url(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "{}://{host}:{}{}",
            self.scheme.as_str(),
            self.port,
            self.path
        )
    }

    pub(crate) async fn observe(&self, id: &str) -> Result<EndpointObservation, AppError> {
        let started = Instant::now();
        let curl = system_curl()?;
        let mut command = tokio::process::Command::new(&curl);
        command
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "--disable",
                "--silent",
                "--head",
                "--globoff",
                "--proto",
                "=http,https",
                "--noproxy",
                "*",
                "--max-redirs",
                "0",
                "--connect-timeout",
                "3",
                "--max-time",
                "5",
                "--output",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
                "--write-out",
                "%{http_code}",
                "--url",
            ])
            .arg(self.url());
        #[cfg(windows)]
        if let Some(root) = curl.parent().and_then(std::path::Path::parent) {
            command.env("SystemRoot", root);
        }
        let output = timeout(Duration::from_secs(6), command.output())
            .await
            .map_err(|_| {
                AppError::new(
                    "ENDPOINT_UNAVAILABLE",
                    "The approved endpoint observation timed out",
                )
            })?
            .map_err(|_| {
                AppError::new(
                    "ENDPOINT_UNAVAILABLE",
                    "The system curl program could not be started",
                )
            })?;
        let status = output
            .status
            .success()
            .then(|| std::str::from_utf8(&output.stdout).ok())
            .flatten()
            .filter(|text| text.len() == 3)
            .and_then(|text| text.parse::<u16>().ok())
            .filter(|status| (100..=599).contains(status))
            .ok_or_else(|| {
                AppError::new(
                    "ENDPOINT_UNAVAILABLE",
                    "Could not observe the approved endpoint",
                )
            })?;
        if (300..400).contains(&status) {
            return Err(AppError::new(
                "ENDPOINT_REDIRECT",
                "The approved endpoint returned a redirect",
            ));
        }
        let observed_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        Ok(EndpointObservation {
            endpoint_id: id.into(),
            status_code: status,
            elapsed_ms: started.elapsed().as_millis() as u64,
            observed_at,
        })
    }
}

pub(crate) fn system_curl() -> Result<PathBuf, AppError> {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        #[link(name = "kernel32")]
        extern "system" {
            fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
        }

        let mut directory = vec![0u16; 32_768];
        // Windows writes at most the supplied number of UTF-16 code units.
        let length =
            unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
        if length == 0 || length >= directory.len() {
            return Err(AppError::new(
                "ENDPOINT_UNAVAILABLE",
                "Could not locate the Windows system curl program",
            ));
        }
        Ok(PathBuf::from(OsString::from_wide(&directory[..length])).join("curl.exe"))
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from("/usr/bin/curl"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(host: &str, path: &str) -> EndpointApproval {
        EndpointApproval {
            id: None,
            name: "Fixture".into(),
            scheme: EndpointScheme::Https,
            host: host.into(),
            port: 8443,
            path: path.into(),
        }
    }

    #[test]
    fn endpoint_origin_is_exact_and_private_path_is_desktop_only() {
        let definition = ApprovedEndpoint::try_from(input("[::1]", "/health")).unwrap();
        assert_eq!(definition.url(), "https://[::1]:8443/health");
        assert!(definition.view("id", false).path.is_none());
        assert_eq!(definition.view("id", true).path.as_deref(), Some("/health"));
        assert!(ApprovedEndpoint::try_from(input("Example.test", "/health")).is_ok());
    }

    #[test]
    fn endpoint_approval_rejects_authority_and_path_syntax_outside_its_typed_fields() {
        for host in [
            "user:password@example.test",
            "example.test:443",
            "https://example.test",
            "127.1",
            "0x7f.0.0.1",
            "[::1]@other.test",
        ] {
            assert!(
                ApprovedEndpoint::try_from(input(host, "/health")).is_err(),
                "{host}"
            );
        }
        for path in [
            "//external.test",
            "/health?token=value",
            "/%2fexternal.test",
            "/../health",
            "/a\\b",
        ] {
            assert!(
                ApprovedEndpoint::try_from(input("example.test", path)).is_err(),
                "{path}"
            );
        }
    }
}
