//! Owner-scoped internal Docker bridges. Names and labels alone grant no authority.
use super::docker_images::{DockerReadError, LocalDockerImages};
use crate::lab_isolation::lab_records::valid_lab_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const LAB_LABEL: &str = "io.handy.network.lab";
const OWNER_LABEL: &str = "io.handy.network.owner";
const MAX_ENDPOINTS: usize = 128;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkIdentity {
    pub daemon_id: String,
    pub network_id: String,
    pub lab_id: String,
    pub owner_token: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkIntent {
    lab_id: String,
    owner_token: String,
    name: String,
}

impl NetworkIntent {
    pub fn new(lab_id: &str, owner_token: &str) -> Result<Self, NetworkError> {
        let owner = Uuid::parse_str(owner_token).map_err(|_| NetworkError::InvalidIdentity)?;
        if !valid_lab_id(lab_id) || owner.is_nil() {
            return Err(NetworkError::InvalidIdentity);
        }
        Ok(Self {
            lab_id: lab_id.into(),
            owner_token: owner.to_string(),
            name: format!("handy-net-{}", owner.simple()),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkClaim {
    identity: NetworkIdentity,
    name: String,
}

impl NetworkClaim {
    pub fn identity(&self) -> &NetworkIdentity {
        &self.identity
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeerSetting {
    pub variable: String,
    pub alias: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetworkError {
    InvalidIdentity,
    IdentityMismatch,
    Unavailable,
    Missing,
    Occupied,
    AliasInUse,
    Unconfirmed { identity: Option<NetworkIdentity> },
}

pub fn valid_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && !matches!(alias, "localhost" | "host" | "none")
}

pub fn valid_peer_settings(peers: &[PeerSetting]) -> bool {
    let mut seen = BTreeSet::new();
    peers.len() <= 32
        && peers.iter().all(|peer| {
            let key = &peer.variable;
            key.len() <= 64
                && (key.ends_with("_HOST") || key.starts_with("HANDY_PEER_"))
                && key.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
                && seen.insert(key.as_str())
                && valid_alias(&peer.alias)
        })
}

pub async fn create_bridge(
    docker: &LocalDockerImages,
    intent: &NetworkIntent,
) -> Result<NetworkClaim, NetworkError> {
    let daemon_id = docker
        .daemon_id()
        .await
        .map_err(|_| NetworkError::Unavailable)?;
    let lab = format!("{LAB_LABEL}={}", intent.lab_id);
    let owner = format!("{OWNER_LABEL}={}", intent.owner_token);
    let output = docker
        .run(&[
            "network",
            "create",
            "--driver",
            "bridge",
            "--internal",
            "--label",
            &lab,
            "--label",
            &owner,
            "--",
            intent.name(),
        ])
        .await
        .map_err(|_| NetworkError::Unconfirmed { identity: None })?;
    let id = std::str::from_utf8(&output)
        .ok()
        .map(str::trim)
        .filter(|value| exact_id(value))
        .ok_or(NetworkError::Unconfirmed { identity: None })?;
    let identity = NetworkIdentity {
        daemon_id,
        network_id: id.into(),
        lab_id: intent.lab_id.clone(),
        owner_token: intent.owner_token.clone(),
    };
    match verify_bridge(docker, &identity).await {
        Ok((claim, members)) if members.is_empty() => Ok(claim),
        _ => Err(NetworkError::Unconfirmed {
            identity: Some(identity),
        }),
    }
}

pub async fn verify_bridge(
    docker: &LocalDockerImages,
    identity: &NetworkIdentity,
) -> Result<(NetworkClaim, Vec<String>), NetworkError> {
    observe_bridge(docker, identity)
        .await?
        .ok_or(NetworkError::Missing)
}

pub async fn observe_bridge(
    docker: &LocalDockerImages,
    identity: &NetworkIdentity,
) -> Result<Option<(NetworkClaim, Vec<String>)>, NetworkError> {
    Ok(inspect_bridge(docker, identity)
        .await?
        .map(|(claim, members)| (claim, members.into_keys().collect())))
}

pub(super) async fn verify_bridge_endpoint(
    docker: &LocalDockerImages,
    claim: &NetworkClaim,
    container_id: &str,
    endpoint_id: &str,
    ip: std::net::Ipv4Addr,
) -> Result<(), NetworkError> {
    let (observed, members) = inspect_bridge(docker, claim.identity())
        .await?
        .ok_or(NetworkError::Missing)?;
    let Some(member) = members.get(container_id) else {
        return Err(NetworkError::IdentityMismatch);
    };
    let address = member
        .get("IPv4Address")
        .and_then(serde_json::Value::as_str)
        .and_then(|cidr| cidr.split_once('/'))
        .and_then(|(address, prefix)| {
            let prefix = prefix.parse::<u8>().ok()?;
            (1..=32)
                .contains(&prefix)
                .then(|| address.parse::<std::net::Ipv4Addr>().ok())
                .flatten()
        });
    if &observed != claim
        || !exact_id(endpoint_id)
        || member.get("EndpointID").and_then(serde_json::Value::as_str) != Some(endpoint_id)
        || address != Some(ip)
    {
        return Err(NetworkError::IdentityMismatch);
    }
    Ok(())
}

async fn inspect_bridge(
    docker: &LocalDockerImages,
    identity: &NetworkIdentity,
) -> Result<Option<(NetworkClaim, BTreeMap<String, serde_json::Value>)>, NetworkError> {
    let intent = NetworkIntent::new(&identity.lab_id, &identity.owner_token)?;
    if !exact_id(&identity.network_id) || intent.owner_token != identity.owner_token {
        return Err(NetworkError::InvalidIdentity);
    }
    if docker.daemon_id().await.as_deref() != Ok(identity.daemon_id.as_str()) {
        return Err(NetworkError::IdentityMismatch);
    }
    let output = match docker
        .run(&["network", "inspect", "--", &identity.network_id])
        .await
    {
        Ok(output) => output,
        Err(DockerReadError::CommandFailed) => {
            let filter = format!("id={}", identity.network_id);
            let output = docker
                .run(&[
                    "network",
                    "ls",
                    "--no-trunc",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.ID}}",
                ])
                .await
                .map_err(|_| NetworkError::Unavailable)?;
            if output.iter().all(u8::is_ascii_whitespace)
                && docker.daemon_id().await.as_deref() == Ok(identity.daemon_id.as_str())
            {
                return Ok(None);
            }
            return Err(NetworkError::Unavailable);
        }
        Err(_) => return Err(NetworkError::Unavailable),
    };
    let members = parse_network(&output, identity, intent.name())?;
    Ok(Some((
        NetworkClaim {
            identity: identity.clone(),
            name: intent.name,
        },
        members,
    )))
}

pub async fn remove_empty_bridge(
    docker: &LocalDockerImages,
    identity: &NetworkIdentity,
) -> Result<(), NetworkError> {
    let (_, members) = verify_bridge(docker, identity).await?;
    if !members.is_empty() {
        return Err(NetworkError::Occupied);
    }
    // Docker also refuses a removal if an endpoint joined after inspection.
    let output = docker
        .run(&["network", "rm", "--", &identity.network_id])
        .await
        .map_err(|_| NetworkError::Unconfirmed {
            identity: Some(identity.clone()),
        })?;
    if std::str::from_utf8(&output)
        .ok()
        .map(str::trim)
        .is_none_or(|ack| {
            ack != identity.network_id
                && NetworkIntent::new(&identity.lab_id, &identity.owner_token)
                    .map_or(true, |intent| ack != intent.name())
        })
    {
        return Err(NetworkError::Unconfirmed {
            identity: Some(identity.clone()),
        });
    }
    match observe_bridge(docker, identity).await {
        Ok(None) => Ok(()),
        _ => Err(NetworkError::Unconfirmed {
            identity: Some(identity.clone()),
        }),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NetworkView {
    id: String,
    name: String,
    driver: String,
    scope: String,
    internal: bool,
    ingress: bool,
    labels: BTreeMap<String, String>,
    containers: serde_json::Value,
}

fn parse_network(
    output: &[u8],
    expected: &NetworkIdentity,
    name: &str,
) -> Result<BTreeMap<String, serde_json::Value>, NetworkError> {
    let [network]: [NetworkView; 1] =
        serde_json::from_slice(output).map_err(|_| NetworkError::IdentityMismatch)?;
    if network.id != expected.network_id
        || network.name != name
        || network.driver != "bridge"
        || network.scope != "local"
        || !network.internal
        || network.ingress
        || network.labels.get(LAB_LABEL) != Some(&expected.lab_id)
        || network.labels.get(OWNER_LABEL) != Some(&expected.owner_token)
    {
        return Err(NetworkError::IdentityMismatch);
    }
    if network.containers.is_null() {
        return Ok(BTreeMap::new());
    }
    let members = network
        .containers
        .as_object()
        .ok_or(NetworkError::IdentityMismatch)?;
    if members.len() > MAX_ENDPOINTS || members.keys().any(|id| !exact_id(id)) {
        return Err(NetworkError::IdentityMismatch);
    }
    Ok(members
        .iter()
        .map(|(id, endpoint)| (id.clone(), endpoint.clone()))
        .collect())
}

fn exact_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_inspect_refuses_default_external_and_wrong_owner_attachments() {
        let intent = NetworkIntent::new("default", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").unwrap();
        let identity = NetworkIdentity {
            daemon_id: "daemon".into(),
            network_id: "a".repeat(64),
            lab_id: "default".into(),
            owner_token: intent.owner_token.clone(),
        };
        let member = "b".repeat(64);
        let mut view = serde_json::json!([{
            "Id": identity.network_id,
            "Name": intent.name(),
            "Driver": "bridge",
            "Scope": "local",
            "Internal": true,
            "Ingress": false,
            "Labels": {"io.handy.network.lab": identity.lab_id, "io.handy.network.owner": identity.owner_token},
            "Containers": { (member.clone()): {} }
        }]);
        let inspect = |value: &serde_json::Value| {
            parse_network(
                &serde_json::to_vec(value).unwrap(),
                &identity,
                intent.name(),
            )
        };
        assert_eq!(
            inspect(&view).map(|members| members.into_keys().collect::<Vec<_>>()),
            Ok(vec![member])
        );
        view[0]["Internal"] = false.into();
        assert_eq!(inspect(&view), Err(NetworkError::IdentityMismatch));
        view[0]["Internal"] = true.into();
        view[0]["Labels"]["io.handy.network.owner"] = "someone-else".into();
        assert_eq!(inspect(&view), Err(NetworkError::IdentityMismatch));
    }

    #[test]
    fn peers_only_expand_reviewed_dns_aliases() {
        assert!(valid_peer_settings(&[PeerSetting {
            variable: "DB_HOST".into(),
            alias: "db".into()
        }]));
        assert!(!valid_peer_settings(&[PeerSetting {
            variable: "LD_PRELOAD".into(),
            alias: "db".into()
        }]));
        assert!(!valid_alias("--privileged"));
        assert!(!valid_alias("localhost"));
    }
}
