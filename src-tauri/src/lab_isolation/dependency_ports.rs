//! Pure mapping for explicitly declared dependencies of an isolated process.
use super::port_leases::{PortAllocation, PortRequest, Transport};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyPortBinding {
    pub service_id: String,
    pub port_name: String,
    pub host_variable: String,
    pub port_variable: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndpointBindingError {
    DependencyNotDeclared,
    GenerationSuperseded,
    EndpointUnavailable,
    TransportUnverified,
    DuplicateVariable,
}

pub struct ProviderPorts<'a> {
    pub instance_id: &'a str,
    pub generation_id: &'a str,
    pub allocations: &'a [PortAllocation],
}

pub struct ExpectedProvider<'a> {
    pub instance_id: &'a str,
    pub generation_id: &'a str,
}

pub fn bind_dependency_ports<'a>(
    lab_id: &str,
    mappings: &[DependencyPortBinding],
    declared_dependencies: &BTreeMap<String, ExpectedProvider<'a>>,
    provider_ports: impl Fn(&str) -> Option<ProviderPorts<'a>>,
) -> Result<BTreeMap<OsString, OsString>, EndpointBindingError> {
    let mut result = BTreeMap::new();
    let mut variable_names = BTreeSet::new();
    for mapping in mappings {
        let expected = declared_dependencies
            .get(&mapping.service_id)
            .ok_or(EndpointBindingError::DependencyNotDeclared)?;
        let provider =
            provider_ports(&mapping.service_id).ok_or(EndpointBindingError::EndpointUnavailable)?;
        if provider.generation_id != expected.generation_id
            || provider.instance_id != expected.instance_id
        {
            return Err(EndpointBindingError::GenerationSuperseded);
        }
        let mut ports = provider.allocations.iter().filter(|port| {
            port.lab_id == lab_id
                && port.instance_id == expected.instance_id
                && port.name == mapping.port_name
        });
        let port = ports
            .next()
            .ok_or(EndpointBindingError::EndpointUnavailable)?;
        if port.host_port == 0 || ports.next().is_some() {
            return Err(EndpointBindingError::EndpointUnavailable);
        }
        if port.transport != Transport::Tcp {
            return Err(EndpointBindingError::TransportUnverified);
        }
        for (key, value) in [
            (
                &mapping.host_variable,
                loopback_address(port.address).to_string(),
            ),
            (&mapping.port_variable, port.host_port.to_string()),
        ] {
            if !valid_key(key) || !variable_names.insert(key) {
                return Err(EndpointBindingError::DuplicateVariable);
            }
            result.insert(OsString::from(key.as_str()), OsString::from(value));
        }
    }
    Ok(result)
}

pub(crate) fn tcp_probe_port<'a>(
    requests: impl Iterator<Item = &'a PortRequest> + Clone,
    host: IpAddr,
    port: u16,
) -> Option<&'a PortRequest> {
    let mut tcp = requests.filter(|request| request.transport == Transport::Tcp);
    let mut exact = tcp.clone().filter(|request| {
        request.port == port && request.port != 0 && loopback_address(request.address) == host
    });
    if let Some(first) = exact.next() {
        return exact.next().is_none().then_some(first);
    }
    let only = tcp.next()?;
    // The legacy numeric probe can follow one explicitly dynamic TCP allocation.
    (only.port == 0 && tcp.next().is_none() && loopback_address(only.address) == host)
        .then_some(only)
}

pub(crate) fn tcp_probe_endpoint(
    allocations: &[PortAllocation],
    request: &PortRequest,
) -> Option<(IpAddr, u16)> {
    let mut matches = allocations.iter().filter(|allocation| {
        allocation.name == request.name
            && allocation.transport == Transport::Tcp
            && allocation.address == request.address
            && allocation.host_port != 0
            && (request.port == 0 || allocation.host_port == request.port)
    });
    let first = matches.next()?;
    matches
        .next()
        .is_none()
        .then(|| (loopback_address(first.address), first.host_port))
}

fn loopback_address(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(address) if address.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(address) if address.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => address,
    }
}

fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    key.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_requires_exact_scope_and_generation_and_uses_allocated_port() {
        let mappings = [DependencyPortBinding {
            service_id: "db".into(),
            port_name: "sql".into(),
            host_variable: "DB_HOST".into(),
            port_variable: "DB_PORT".into(),
        }];
        let expected = BTreeMap::from([(
            "db".into(),
            ExpectedProvider {
                instance_id: "a-db",
                generation_id: "generation-2",
            },
        )]);
        let mut ports = vec![PortAllocation {
            name: "sql".into(),
            lab_id: "lab-a".into(),
            instance_id: "a-db".into(),
            address: "0.0.0.0".parse().unwrap(),
            host_port: 42193,
            transport: Transport::Tcp,
        }];
        let result = bind_dependency_ports("lab-a", &mappings, &expected, |_| {
            Some(ProviderPorts {
                instance_id: "a-db",
                generation_id: "generation-2",
                allocations: &ports,
            })
        })
        .unwrap();
        assert_eq!(
            result[std::ffi::OsStr::new("DB_HOST")],
            OsString::from("127.0.0.1")
        );
        assert_eq!(
            result[std::ffi::OsStr::new("DB_PORT")],
            OsString::from("42193")
        );
        let host = "127.0.0.1".parse().unwrap();
        let mut request = PortRequest {
            name: "sql".into(),
            address: ports[0].address,
            port: 0,
            transport: Transport::Tcp,
        };
        assert_eq!(
            tcp_probe_port(std::iter::once(&request), host, 5432)
                .and_then(|request| tcp_probe_endpoint(&ports, request)),
            Some((host, 42193))
        );
        request.port = 42193;
        assert!(tcp_probe_port(std::iter::once(&request), host, 5432).is_none());
        assert!(tcp_probe_port(std::iter::once(&request), "::1".parse().unwrap(), 42193).is_none());
        assert!(tcp_probe_port(std::iter::once(&request), host, 42193).is_some());
        assert_eq!(
            bind_dependency_ports("lab-a", &mappings, &expected, |_| Some(ProviderPorts {
                instance_id: "a-db",
                generation_id: "generation-1",
                allocations: &ports,
            })),
            Err(EndpointBindingError::GenerationSuperseded)
        );
        ports[0].transport = Transport::Udp;
        assert_eq!(
            bind_dependency_ports("lab-a", &mappings, &expected, |_| Some(ProviderPorts {
                instance_id: "a-db",
                generation_id: "generation-2",
                allocations: &ports,
            })),
            Err(EndpointBindingError::TransportUnverified)
        );
        ports[0].transport = Transport::Tcp;
        ports[0].lab_id = "lab-b".into();
        assert_eq!(
            bind_dependency_ports("lab-a", &mappings, &expected, |_| Some(ProviderPorts {
                instance_id: "a-db",
                generation_id: "generation-2",
                allocations: &ports,
            })),
            Err(EndpointBindingError::EndpointUnavailable)
        );
    }
}
