use crate::approved_endpoints::{EndpointScheme, EndpointView};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{timeout, Duration};

const BODY_LIMIT: u64 = 4096;
const OUTPUT_LIMIT: u64 = BODY_LIMIT + 4;

pub(crate) fn gateway_url(endpoint: &EndpointView) -> Option<String> {
    let ip = endpoint
        .host
        .parse::<IpAddr>()
        .ok()?
        .is_loopback()
        .then_some(&endpoint.host)?;
    let host = if ip.contains(':') {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    let scheme = match endpoint.scheme {
        EndpointScheme::Http => "http",
        EndpointScheme::Https => "https",
    };
    let path = endpoint.path.as_ref()?;
    Some(format!("{scheme}://{host}:{}{path}", endpoint.port))
}

pub(crate) fn valid_synthetic_token(value: &str) -> bool {
    (16..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SampleState {
    Passed,
    Failed,
    Unavailable,
    Skipped,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observation {
    pub state: SampleState,
    pub status: Option<u16>,
    pub elapsed_ms: u64,
}

pub(super) async fn observe_read(
    url: &str,
    token: Option<&str>,
    expected: &str,
    refusal: u16,
) -> Observation {
    let started = tokio::time::Instant::now();
    let result = timeout(Duration::from_secs(6), fetch(url, token))
        .await
        .ok()
        .flatten();
    let elapsed_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    let (state, status) = match result {
        None => (SampleState::Unavailable, None),
        Some((status, body)) => {
            let matched = if token.is_some() {
                (200..300).contains(&status) && body == expected.as_bytes()
            } else {
                status == refusal
            };
            (
                if matched {
                    SampleState::Passed
                } else {
                    SampleState::Failed
                },
                Some(status),
            )
        }
    };
    Observation {
        state,
        status,
        elapsed_ms,
    }
}

async fn fetch(url: &str, token: Option<&str>) -> Option<(u16, Vec<u8>)> {
    let curl = crate::approved_endpoints::system_curl().ok()?;
    let mut command = tokio::process::Command::new(&curl);
    command
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "--disable",
            "--silent",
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
            "--max-filesize",
            "4096",
            "--request",
            "GET",
            "--write-out",
            "\n%{http_code}",
            "--config",
            "-",
            "--url",
        ])
        .arg(url);
    #[cfg(windows)]
    if let Some(root) = curl.parent().and_then(std::path::Path::parent) {
        command.env("SystemRoot", root);
    }
    let mut child = command.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    if let Some(token) = token {
        if !valid_synthetic_token(token) {
            return None;
        }
        let header = format!("header = \"Authorization: Bearer {token}\"\n");
        stdin.write_all(header.as_bytes()).await.ok()?;
    }
    drop(stdin);
    let mut output = Vec::new();
    child
        .stdout
        .take()?
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut output)
        .await
        .ok()?;
    if output.len() > OUTPUT_LIMIT as usize || !child.wait().await.ok()?.success() {
        return None;
    }
    let (position, status) = output.len().checked_sub(4).and_then(|offset| {
        (output[offset] == b'\n')
            .then_some(offset)
            .and_then(|position| {
                let status = std::str::from_utf8(&output[(position + 1)..])
                    .ok()?
                    .parse::<u16>()
                    .ok()?;
                (100..=599).contains(&status).then_some((position, status))
            })
    })?;
    output.truncate(position);
    Some((status, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn bounded_fixture_read_checks_both_effect_and_refusal() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}/fixture", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut request, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    assert!(headers.len() < 4096);
                    headers.push(request.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("GET /fixture HTTP/1."));
                let response = if headers
                    .contains("\r\nAuthorization: Bearer fixture-token-1234\r\n")
                {
                    "HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\nfixture-effect"
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                request.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let authenticated =
            observe_read(&url, Some("fixture-token-1234"), "fixture-effect", 401).await;
        let refused = observe_read(&url, None, "fixture-effect", 401).await;
        assert_eq!(authenticated.state, SampleState::Passed);
        assert_eq!(authenticated.status, Some(200));
        assert_eq!(refused.state, SampleState::Passed);
        assert_eq!(refused.status, Some(401));
        server.await.unwrap();
    }
}
