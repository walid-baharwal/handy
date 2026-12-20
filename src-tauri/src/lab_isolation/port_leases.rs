//! Scoped TCP and UDP reservations retained until their generation exits.
use super::lab_records::valid_lab_id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const MAX_DYNAMIC_ATTEMPTS: usize = 16;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Tcp,
    Udp,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortRequest {
    pub name: String,
    pub address: IpAddr,
    /// Zero requests a dynamically assigned host port.
    pub port: u16,
    pub transport: Transport,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortAllocation {
    pub name: String,
    pub lab_id: String,
    pub instance_id: String,
    pub address: IpAddr,
    pub host_port: u16,
    pub transport: Transport,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortError {
    InvalidRequest,
    ClaimConflict,
    ExternalListener,
    BindFailed,
    DynamicPortUnavailable,
    BindRace,
}

#[derive(Clone, Default)]
pub struct PortAllocator {
    claims: Arc<Mutex<BTreeMap<Uuid, PortAllocation>>>,
}

pub struct PortLease {
    id: Uuid,
    claims: Arc<Mutex<BTreeMap<Uuid, PortAllocation>>>,
    allocation: PortAllocation,
    socket: Mutex<Option<BoundSocket>>,
}

enum BoundSocket {
    Tcp(TcpListener),
    Udp(UdpSocket),
}

impl BoundSocket {
    fn bind(request: &PortRequest) -> Result<Self, std::io::Error> {
        let address = SocketAddr::new(request.address, request.port);
        match request.transport {
            Transport::Tcp => TcpListener::bind(address).map(Self::Tcp),
            Transport::Udp => UdpSocket::bind(address).map(Self::Udp),
        }
    }

    fn address(&self) -> Result<SocketAddr, std::io::Error> {
        match self {
            Self::Tcp(listener) => listener.local_addr(),
            Self::Udp(socket) => socket.local_addr(),
        }
    }
}

#[derive(Default)]
pub(crate) struct RecordedPortLeases {
    pub instance_ids: std::collections::BTreeSet<String>,
    pub tcp: usize,
    pub udp: usize,
}

impl PortAllocator {
    pub(crate) fn recorded_for_lab(&self, lab_id: &str) -> RecordedPortLeases {
        let claims = self.claims.lock().unwrap();
        let mut recorded = RecordedPortLeases::default();
        for claim in claims.values().filter(|claim| claim.lab_id == lab_id) {
            recorded.instance_ids.insert(claim.instance_id.clone());
            match claim.transport {
                Transport::Tcp => recorded.tcp += 1,
                Transport::Udp => recorded.udp += 1,
            }
        }
        recorded
    }

    pub fn reserve(
        &self,
        lab_id: &str,
        instance_id: &str,
        request: &PortRequest,
    ) -> Result<PortLease, PortError> {
        if !valid_lab_id(lab_id)
            || instance_id.is_empty()
            || instance_id.len() > 512
            || instance_id.chars().any(char::is_control)
            || request.name.is_empty()
            || request.name.len() > 64
            || !request
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            || (!request.address.is_loopback() && !request.address.is_unspecified())
        {
            return Err(PortError::InvalidRequest);
        }
        let mut claims = self.claims.lock().unwrap();
        if request.port != 0
            && claims
                .values()
                .any(|active| conflicts(active, request.address, request.port, request.transport))
        {
            return Err(PortError::ClaimConflict);
        }
        let attempts = if request.port == 0 {
            MAX_DYNAMIC_ATTEMPTS
        } else {
            1
        };
        for _ in 0..attempts {
            let socket = BoundSocket::bind(request).map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => PortError::ExternalListener,
                _ => PortError::BindFailed,
            })?;
            let host_port = socket.address().map_err(|_| PortError::BindFailed)?.port();
            if claims
                .values()
                .any(|active| conflicts(active, request.address, host_port, request.transport))
            {
                continue;
            }
            let allocation = PortAllocation {
                name: request.name.clone(),
                lab_id: lab_id.into(),
                instance_id: instance_id.into(),
                address: request.address,
                host_port,
                transport: request.transport,
            };
            let id = Uuid::new_v4();
            if claims.contains_key(&id) {
                return Err(PortError::ClaimConflict);
            }
            claims.insert(id, allocation.clone());
            return Ok(PortLease {
                id,
                claims: Arc::clone(&self.claims),
                allocation,
                socket: Mutex::new(Some(socket)),
            });
        }
        Err(PortError::DynamicPortUnavailable)
    }
}

impl PortLease {
    pub fn allocation(&self) -> &PortAllocation {
        &self.allocation
    }

    /// Release the socket immediately before the child bind. Retain this
    /// lease until failure or release so another Handy generation cannot race.
    pub fn handoff(&self) {
        self.socket.lock().unwrap().take();
    }

    /// Reacquire the exact TCP socket after its Docker generation released it.
    pub(crate) fn reclaim_tcp(&self) -> Result<(), PortError> {
        let mut socket = self.socket.lock().unwrap();
        if socket.is_some() {
            return Ok(());
        }
        if self.allocation.transport != Transport::Tcp {
            return Err(PortError::InvalidRequest);
        }
        *socket = Some(BoundSocket::Tcp(
            TcpListener::bind((self.allocation.address, self.allocation.host_port))
                .map_err(|error| Self::classify_launch_bind_error(&error))?,
        ));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn relay_listener(&self) -> Result<TcpListener, PortError> {
        let socket = self.socket.lock().unwrap();
        let Some(BoundSocket::Tcp(listener)) = socket.as_ref() else {
            return Err(PortError::InvalidRequest);
        };
        let listener = listener.try_clone().map_err(|_| PortError::BindFailed)?;
        listener
            .set_nonblocking(true)
            .map_err(|_| PortError::BindFailed)?;
        Ok(listener)
    }

    pub fn classify_launch_bind_error(error: &std::io::Error) -> PortError {
        match error.kind() {
            ErrorKind::AddrInUse => PortError::BindRace,
            _ => PortError::BindFailed,
        }
    }
}

impl Drop for PortLease {
    fn drop(&mut self) {
        self.socket.get_mut().unwrap().take();
        self.claims.lock().unwrap().remove(&self.id);
    }
}

fn conflicts(active: &PortAllocation, address: IpAddr, port: u16, transport: Transport) -> bool {
    if active.host_port != port || active.transport != transport {
        return false;
    }
    let existing = active.address.to_canonical();
    let address = address.to_canonical();
    existing == address
        || existing == IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
        || address == IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
        || (existing.is_ipv4()
            && address.is_ipv4()
            && (existing.is_unspecified() || address.is_unspecified()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_claims_cover_loopback_and_transport_has_distinct_namespace() {
        let claim = PortAllocation {
            name: "api".into(),
            lab_id: "default".into(),
            instance_id: "instance".into(),
            address: "0.0.0.0".parse().unwrap(),
            host_port: 5000,
            transport: Transport::Tcp,
        };
        assert!(conflicts(
            &claim,
            "127.0.0.1".parse().unwrap(),
            5000,
            Transport::Tcp
        ));
        assert!(conflicts(
            &claim,
            "::".parse().unwrap(),
            5000,
            Transport::Tcp
        ));
        assert!(!conflicts(
            &claim,
            "127.0.0.1".parse().unwrap(),
            5000,
            Transport::Udp
        ));
    }

    #[test]
    fn explicit_handoff_keeps_internal_claim_until_generation_releases_it() {
        let allocator = PortAllocator::default();
        let mut request = PortRequest {
            name: "api".into(),
            address: "127.0.0.1".parse().unwrap(),
            port: 0,
            transport: Transport::Tcp,
        };
        let lease = allocator.reserve("default", "first", &request).unwrap();
        request.port = lease.allocation().host_port;
        lease.handoff();
        assert!(matches!(
            allocator.reserve("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "second", &request),
            Err(PortError::ClaimConflict)
        ));
        drop(lease);
        assert!(allocator
            .reserve("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "second", &request)
            .is_ok());
    }
}
