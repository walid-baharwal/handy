//! Exact Linux socket ownership verification for handed-off lab port leases.
use std::net::SocketAddr;

pub(crate) const LISTENER_PROOF_SUPPORTED: bool = cfg!(target_os = "linux");
pub(crate) const LISTENER_PROOF_UNSUPPORTED_MESSAGE: &str =
    "This platform cannot verify isolated lab listener ownership. Scoped TCP and HTTP readiness and dependency port forwarding require Linux.";

#[derive(Clone, Debug)]
pub(super) struct ProcessIdentity {
    pid: u32,
    #[cfg(target_os = "linux")]
    started: Option<u64>,
}

impl ProcessIdentity {
    pub(super) fn capture(pid: u32) -> Self {
        Self {
            pid,
            #[cfg(target_os = "linux")]
            started: linux::identity(pid)
                .filter(|(group, _)| *group == pid)
                .map(|(_, start)| start),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn usage_counters(&self) -> Option<(u64, u64, u64)> {
        linux::usage(self.pid, self.started?)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn usage_counters(&self) -> Option<(u64, u64, u64)> {
        None
    }

    #[cfg(target_os = "linux")]
    pub(super) fn listener_proof(&self, endpoint: SocketAddr) -> Option<Vec<u64>> {
        let started = self.started?;
        if linux::identity(self.pid) != Some((self.pid, started)) {
            return None;
        }
        let proof = linux::owned_listeners(self.pid, endpoint)?;
        (linux::identity(self.pid) == Some((self.pid, started))).then_some(proof)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn listener_proof(&self, _endpoint: SocketAddr) -> Option<Vec<u64>> {
        let _ = self.pid;
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeSet;
    use std::fs::{self, File};
    use std::io::Read;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::path::Path;

    const MAX_PROCESS_ROWS: usize = 8_192;
    const MAX_GROUP_FDS: usize = 8_192;
    const MAX_TCP_TABLE: u64 = 4 * 1024 * 1024;

    pub(super) fn identity(pid: u32) -> Option<(u32, u64)> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat_identity(&stat)
    }

    fn stat_identity(stat: &str) -> Option<(u32, u64)> {
        // Command names may contain spaces and parentheses. Fields after the
        // final closing parenthesis start with state (field 3).
        let (_, fields) = stat.rsplit_once(')')?;
        let fields: Vec<_> = fields.split_whitespace().collect();
        Some((fields.get(2)?.parse().ok()?, fields.get(19)?.parse().ok()?))
    }

    pub(super) fn usage(pid: u32, started: u64) -> Option<(u64, u64, u64)> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        if stat_identity(&stat)? != (pid, started) {
            return None;
        }
        let (_, fields) = stat.rsplit_once(')')?;
        let fields: Vec<_> = fields.split_whitespace().collect();
        if matches!(*fields.first()?, "Z" | "X") {
            return None;
        }
        let user = fields.get(11)?.parse::<u64>().ok()?;
        let system = fields.get(12)?.parse::<u64>().ok()?;
        let rss = fields.get(21)?.parse::<u64>().ok()?;
        // These sysconf selectors take no pointers and do not change process state.
        let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        if ticks == 0 || page == 0 {
            return None;
        }
        Some((user.checked_add(system)?, ticks, rss.checked_mul(page)?))
    }

    pub(super) fn owned_listeners(group: u32, endpoint: SocketAddr) -> Option<Vec<u64>> {
        let mut listeners = table(Path::new("/proc/net/tcp"), endpoint, false)?;
        listeners.extend(table(Path::new("/proc/net/tcp6"), endpoint, true)?);
        if listeners.is_empty() {
            return None;
        }
        let mut owned = BTreeSet::new();
        let mut examined_fds = 0;
        for (index, process) in fs::read_dir("/proc").ok()?.enumerate() {
            if index >= MAX_PROCESS_ROWS {
                return None;
            }
            let Ok(process) = process else { continue };
            let Some(pid) = process
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            if !identity(pid).is_some_and(|(actual, _)| actual == group) {
                continue;
            }
            let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for descriptor in descriptors {
                examined_fds += 1;
                if examined_fds > MAX_GROUP_FDS {
                    return None;
                }
                let Ok(descriptor) = descriptor else { continue };
                let Ok(link) = fs::read_link(descriptor.path()) else {
                    continue;
                };
                if let Some(inode) = link
                    .to_str()
                    .and_then(|name| name.strip_prefix("socket:["))
                    .and_then(|name| name.strip_suffix(']'))
                    .and_then(|inode| inode.parse::<u64>().ok())
                {
                    owned.insert(inode);
                }
            }
        }
        listeners
            .is_subset(&owned)
            .then(|| listeners.into_iter().collect())
    }

    fn table(path: &Path, endpoint: SocketAddr, optional: bool) -> Option<BTreeSet<u64>> {
        let mut body = String::new();
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => {
                return Some(BTreeSet::new())
            }
            Err(_) => return None,
        };
        file.take(MAX_TCP_TABLE + 1)
            .read_to_string(&mut body)
            .ok()?;
        if body.len() as u64 > MAX_TCP_TABLE {
            return None;
        }
        let mut result = BTreeSet::new();
        for row in body.lines().skip(1) {
            let fields: Vec<_> = row.split_whitespace().collect();
            if *fields.get(3)? != "0A" {
                continue;
            }
            let (address, port) = fields.get(1)?.split_once(':')?;
            let port = u16::from_str_radix(port, 16).ok()?;
            if port != endpoint.port() {
                continue;
            }
            let address = parse_address(address)?;
            if matches_endpoint(address, endpoint.ip()) {
                let inode = fields.get(9)?.parse::<u64>().ok()?;
                if inode == 0 {
                    return None;
                }
                result.insert(inode);
            }
        }
        Some(result)
    }

    fn parse_address(value: &str) -> Option<IpAddr> {
        let mut bytes = Vec::new();
        if !matches!(value.len(), 8 | 32) || !value.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        for offset in (0..value.len()).step_by(8) {
            bytes.extend(
                u32::from_str_radix(value.get(offset..offset + 8)?, 16)
                    .ok()?
                    .to_ne_bytes(),
            );
        }
        if let Ok(ip) = <[u8; 4]>::try_from(bytes.as_slice()) {
            Some(Ipv4Addr::from(ip).into())
        } else {
            Some(Ipv6Addr::from(<[u8; 16]>::try_from(bytes.as_slice()).ok()?).into())
        }
    }

    fn matches_endpoint(listening: IpAddr, endpoint: IpAddr) -> bool {
        let listening = listening.to_canonical();
        let endpoint = endpoint.to_canonical();
        listening == endpoint
            || listening == IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            || (endpoint.is_ipv4() && listening == IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_process_identity_and_covers_wildcard_listener() {
            let mut fields = ["0"; 20];
            fields[0] = "S";
            fields[2] = "42";
            fields[19] = "123456";
            let stat = format!("42 (name with ) parentheses) {}", fields.join(" "));
            assert_eq!(stat_identity(&stat), Some((42, 123456)));
            assert!(matches_endpoint(
                "::".parse().unwrap(),
                "127.0.0.1".parse().unwrap()
            ));
            assert!(matches_endpoint(
                "::ffff:127.0.0.1".parse().unwrap(),
                "127.0.0.1".parse().unwrap()
            ));
            assert!(!matches_endpoint(
                "127.0.0.2".parse().unwrap(),
                "127.0.0.1".parse().unwrap()
            ));
        }
        #[test]
        fn proves_only_the_spawned_process_groups_listener() {
            use std::io::{BufRead, BufReader};
            use std::net::TcpListener;
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            let mut child = Command::new("/usr/bin/python3")
                .args(["-c", "import socket,time; s=socket.socket(); s.bind(('127.0.0.1',0)); s.listen(); print(s.getsockname()[1],flush=True); time.sleep(10)"])
                .process_group(0)
                .stdout(Stdio::piped())
                .spawn().unwrap();
            let identity = super::super::ProcessIdentity::capture(child.id());
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let owned = ("127.0.0.1", line.trim().parse::<u16>().unwrap());
            let endpoint: SocketAddr = format!("{}:{}", owned.0, owned.1).parse().unwrap();
            let external = TcpListener::bind("127.0.0.1:0").unwrap();
            let owned_proof = identity.listener_proof(endpoint);
            let external_proof = identity.listener_proof(external.local_addr().unwrap());
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(owned_proof.is_some());
            assert!(external_proof.is_none());
        }
    }
}
