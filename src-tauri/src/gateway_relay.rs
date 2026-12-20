//! Generation-scoped relay from an existing loopback lease to an exact Docker bridge endpoint.
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::ContainerClaim;
use crate::execution_bindings::docker_settings::{DockerSettingsError, LoopbackGateway};
use crate::lab_isolation::port_leases::PortLease;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::execution_bindings::docker_lifecycle::DockerLifecycle;
    use std::io;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpSocket, TcpStream};
    use tokio::task::JoinSet;
    use tokio::time::{sleep, timeout, timeout_at, Duration, Instant};

    const MAX_CLIENTS: usize = 32;
    const DIAL_LIMIT: Duration = Duration::from_secs(2);
    const ROUTE_LIMIT: Duration = Duration::from_secs(1);
    const READY_LIMIT: Duration = Duration::from_secs(4);
    const IDLE_LIMIT: Duration = Duration::from_secs(60);

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Bridge {
        name: String,
        index: u32,
    }

    impl Bridge {
        fn read(network_id: &str) -> Option<Self> {
            if network_id.len() != 64 || !network_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let name = format!("br-{}", &network_id[..12]);
            let path = std::path::Path::new("/sys/class/net").join(&name);
            if !path.join("bridge").is_dir() {
                return None;
            }
            let index = std::fs::read_to_string(path.join("ifindex"))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            (index != 0).then_some(Self { name, index })
        }

        fn routes_to(&self, address: Ipv4Addr) -> bool {
            std::fs::read_to_string("/proc/net/route")
                .is_ok_and(|table| directly_routes(&table, &self.name, address))
        }
    }

    pub(super) fn supported(network_id: &str) -> bool {
        Bridge::read(network_id).is_some()
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Target {
        address: Ipv4Addr,
        source: Ipv4Addr,
        bridge: Bridge,
    }

    async fn target(
        docker: &LocalDockerImages,
        claim: &ContainerClaim,
        port: u16,
    ) -> Result<Target, DockerSettingsError> {
        let (address, network_id) = DockerLifecycle::new(docker)
            .host_relay_target(claim)
            .await
            .map_err(|_| DockerSettingsError::GatewayUnsupported)?;
        let address = Ipv4Addr::from(address);
        let bridge = Bridge::read(&network_id)
            .filter(|bridge| address.is_private() && bridge.routes_to(address))
            .ok_or(DockerSettingsError::GatewayUnsupported)?;
        let source = effective_source(&bridge.name, address, port, None)
            .await
            .ok_or(DockerSettingsError::GatewayUnsupported)?;
        Ok(Target {
            address,
            source,
            bridge,
        })
    }

    async fn dial(target: &Target, port: u16) -> Result<TcpStream, DockerSettingsError> {
        let socket = TcpSocket::new_v4().map_err(|_| DockerSettingsError::GatewayUnsupported)?;
        let mut device = target.bridge.name.as_bytes().to_vec();
        device.push(0);
        socket
            .bind_device(Some(&device))
            .map_err(|_| DockerSettingsError::GatewayUnsupported)?;
        socket
            .bind(SocketAddrV4::new(target.source, 0).into())
            .map_err(|_| DockerSettingsError::GatewayUnsupported)?;
        let source = match socket.local_addr() {
            Ok(std::net::SocketAddr::V4(source))
                if *source.ip() == target.source && source.port() != 0 =>
            {
                source
            }
            _ => return Err(DockerSettingsError::GatewayUnsupported),
        };
        if effective_source(&target.bridge.name, target.address, port, Some(source)).await
            != Some(target.source)
        {
            return Err(DockerSettingsError::GatewayUnsupported);
        }
        let stream = timeout(
            DIAL_LIMIT,
            socket.connect(SocketAddrV4::new(target.address, port).into()),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(DockerSettingsError::GatewayUnreachable)?;
        if stream.local_addr().ok() != Some(source.into())
            || effective_source(&target.bridge.name, target.address, port, Some(source)).await
                != Some(target.source)
        {
            return Err(DockerSettingsError::GatewayUnsupported);
        }
        Ok(stream)
    }

    async fn verified_dial(
        docker: &LocalDockerImages,
        claim: &ContainerClaim,
        expected: &Target,
        port: u16,
    ) -> Result<TcpStream, DockerSettingsError> {
        if target(docker, claim, port).await? != *expected {
            return Err(DockerSettingsError::GatewayUnsupported);
        }
        let stream = dial(expected, port).await?;
        if stream.peer_addr().ok() != Some(SocketAddrV4::new(expected.address, port).into())
            || target(docker, claim, port).await? != *expected
        {
            return Err(DockerSettingsError::GatewayUnsupported);
        }
        Ok(stream)
    }

    pub(super) async fn start(
        docker: Arc<LocalDockerImages>,
        claim: Arc<ContainerClaim>,
        gateway: LoopbackGateway,
        lease: &PortLease,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<LoopbackRelay, DockerSettingsError> {
        let local = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, gateway.host_port));
        let listener = lease
            .relay_listener()
            .map_err(|_| DockerSettingsError::PortUnavailable)?;
        if listener.local_addr().ok() != Some(local) {
            return Err(DockerSettingsError::GatewayUnsupported);
        }
        let listener =
            TcpListener::from_std(listener).map_err(|_| DockerSettingsError::GatewayUnsupported)?;
        let expected = target(&docker, &claim, gateway.container_port).await?;
        let deadline = Instant::now() + READY_LIMIT;
        loop {
            match timeout_at(
                deadline,
                verified_dial(&docker, &claim, &expected, gateway.container_port),
            )
            .await
            {
                Ok(Ok(_)) => break,
                Ok(Err(DockerSettingsError::GatewayUnreachable)) => {
                    sleep(Duration::from_millis(100)).await
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(DockerSettingsError::GatewayUnreachable),
            }
        }
        let (stop, stopped) = oneshot::channel();
        let current = Arc::new(current);
        let task = tokio::spawn(serve(
            listener,
            docker,
            claim,
            expected,
            gateway.container_port,
            stopped,
            current,
        ));
        Ok(LoopbackRelay::from_task(stop, task))
    }

    async fn serve(
        listener: TcpListener,
        docker: Arc<LocalDockerImages>,
        claim: Arc<ContainerClaim>,
        expected: Target,
        port: u16,
        mut stopped: oneshot::Receiver<()>,
        current: Arc<impl Fn() -> bool + Send + Sync + 'static>,
    ) {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                _ = clients.join_next(), if !clients.is_empty() => {},
                connection = listener.accept() => {
                    let Ok((stream, peer)) = connection else { break; };
                    if !peer.ip().is_loopback() || clients.len() >= MAX_CLIENTS || !current() {
                        continue;
                    }
                    let (docker, claim, expected, current) =
                        (docker.clone(), claim.clone(), expected.clone(), current.clone());
                    clients.spawn(async move {
                        let Ok(Ok(target)) = timeout(READY_LIMIT, verified_dial(&docker, &claim, &expected, port)).await else {
                            return;
                        };
                        if current() {
                            let _ = forward(stream, target).await;
                        }
                    });
                }
            }
        }
        clients.shutdown().await;
    }

    async fn forward(client: TcpStream, container: TcpStream) -> io::Result<()> {
        let (client_read, client_write) = client.into_split();
        let (container_read, container_write) = container.into_split();
        let progress = AtomicU64::new(0);
        tokio::select! {
            result = async {
                tokio::try_join!(
                    pump(client_read, container_write, &progress),
                    pump(container_read, client_write, &progress),
                ).map(|_| ())
            } => result,
            _ = idle(&progress) => Ok(()),
        }
    }

    async fn pump(
        mut reader: impl AsyncRead + Unpin,
        mut writer: impl AsyncWrite + Unpin,
        progress: &AtomicU64,
    ) -> io::Result<()> {
        let mut buffer = [0u8; 8192];
        loop {
            let read = reader.read(&mut buffer).await?;
            if read == 0 {
                return writer.shutdown().await;
            }
            writer.write_all(&buffer[..read]).await?;
            progress.fetch_add(read as u64, Ordering::Relaxed);
        }
    }

    async fn idle(progress: &AtomicU64) {
        let mut observed = progress.load(Ordering::Relaxed);
        loop {
            sleep(IDLE_LIMIT).await;
            let current = progress.load(Ordering::Relaxed);
            if current == observed {
                return;
            }
            observed = current;
        }
    }

    async fn effective_source(
        device: &str,
        address: Ipv4Addr,
        port: u16,
        source: Option<SocketAddrV4>,
    ) -> Option<Ipv4Addr> {
        let executable = ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"]
            .into_iter()
            .map(Path::new)
            .find(|path| {
                std::fs::metadata(path).is_ok_and(|metadata| {
                    metadata.is_file()
                        && metadata.uid() == 0
                        && metadata.permissions().mode() & 0o022 == 0
                })
            })?;
        let address = address.to_string();
        let mut command = tokio::process::Command::new(executable);
        command.args([
            "-json",
            "-4",
            "route",
            "get",
            &address,
            "oif",
            device,
            "ipproto",
            "tcp",
            "dport",
            &port.to_string(),
        ]);
        if let Some(source) = source {
            command.args([
                "from",
                &source.ip().to_string(),
                "sport",
                &source.port().to_string(),
            ]);
        }
        let mut child = command
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?.take(4097);
        let mut output = Vec::new();
        timeout(ROUTE_LIMIT, async {
            stdout.read_to_end(&mut output).await.ok()?;
            (output.len() <= 4096 && child.wait().await.ok()?.success()).then_some(())
        })
        .await
        .ok()??;
        direct_effective_source(&output, device, &address, source.map(|source| *source.ip()))
    }

    fn direct_effective_source(
        output: &[u8],
        device: &str,
        address: &str,
        explicit_source: Option<Ipv4Addr>,
    ) -> Option<Ipv4Addr> {
        let [route]: [serde_json::Value; 1] = serde_json::from_slice(output).ok()?;
        let route = route.as_object()?;
        if route.get("dev")?.as_str()? != device
            || route.get("dst")?.as_str()? != address
            || route
                .get("type")
                .is_some_and(|kind| kind.as_str() != Some("unicast"))
            || ["gateway", "via", "nhid", "nexthops", "encap", "newdst"]
                .iter()
                .any(|key| route.contains_key(*key))
        {
            return None;
        }
        let key = if explicit_source.is_some() {
            "from"
        } else {
            "prefsrc"
        };
        let source: Ipv4Addr = route.get(key)?.as_str()?.parse().ok()?;
        (source.is_private() && explicit_source.is_none_or(|expected| expected == source))
            .then_some(source)
    }

    fn directly_routes(table: &str, device: &str, address: Ipv4Addr) -> bool {
        let address = u32::from_ne_bytes(address.octets());
        let mut best = None;
        let mut unambiguous = false;
        for line in table.lines().skip(1) {
            let mut parts = line.split_whitespace();
            let Some(interface) = parts.next() else {
                continue;
            };
            let next_hex =
                |value: Option<&str>| value.and_then(|value| u32::from_str_radix(value, 16).ok());
            let Some(destination) = next_hex(parts.next()) else {
                continue;
            };
            let Some(gateway) = next_hex(parts.next()) else {
                continue;
            };
            let Some(flags) = next_hex(parts.next()) else {
                continue;
            };
            let Some(mask) = next_hex(parts.nth(3)) else {
                continue;
            };
            if flags & 1 == 0 || address & mask != destination & mask {
                continue;
            }
            let prefix = mask.count_ones();
            // procfs prints the native-endian representation of the IPv4 mask.
            if mask.to_be() != u32::MAX.checked_shl(32 - prefix).unwrap_or(0) {
                return false;
            }
            if best.is_none_or(|best| prefix > best) {
                best = Some(prefix);
                unambiguous = interface == device && gateway == 0 && flags & (2 | 0x200) == 0;
            } else if best == Some(prefix) {
                unambiguous = false;
            }
        }
        best.is_some() && unambiguous
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn effective_route_must_not_redirect_through_an_on_device_gateway() {
            let direct = br#"[{"dev":"br-allowed","dst":"172.19.0.2","prefsrc":"172.19.0.1","flags":[],"uid":1000}]"#;
            assert_eq!(
                direct_effective_source(direct, "br-allowed", "172.19.0.2", None),
                Some(Ipv4Addr::new(172, 19, 0, 1))
            );
            let redirected = br#"[{"dev":"br-allowed","dst":"172.19.0.2","prefsrc":"172.19.0.1","gateway":"172.19.0.9"}]"#;
            assert_eq!(
                direct_effective_source(redirected, "br-allowed", "172.19.0.2", None),
                None
            );
            assert_eq!(
                direct_effective_source(direct, "br-neighbor", "172.19.0.2", None),
                None
            );
            let explicit = br#"[{"dev":"br-allowed","dst":"172.19.0.2","from":"172.19.0.1"}]"#;
            assert_eq!(
                direct_effective_source(
                    explicit,
                    "br-allowed",
                    "172.19.0.2",
                    Some(Ipv4Addr::new(172, 19, 0, 1))
                ),
                Some(Ipv4Addr::new(172, 19, 0, 1))
            );
            assert_eq!(
                direct_effective_source(
                    explicit,
                    "br-allowed",
                    "172.19.0.2",
                    Some(Ipv4Addr::new(172, 19, 0, 3))
                ),
                None
            );
        }

        #[test]
        fn only_unambiguous_best_direct_route_on_exact_bridge_is_accepted() {
            let address = Ipv4Addr::new(172, 19, 0, 2);
            let route = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\neth0 00000000 0100000A 0003 0 0 0 00000000 0 0 0\nbr-allowed 000013AC 00000000 0001 0 0 0 0000FFFF 0 0 0\n";
            assert!(directly_routes(route, "br-allowed", address));
            assert!(!directly_routes(route, "br-neighbor", address));
            assert!(!directly_routes(
                &format!("{route}eth0 020013AC 0100000A 0003 0 0 0 FFFFFFFF 0 0 0\n"),
                "br-allowed",
                address
            ));
            assert!(!directly_routes(
                &format!("{route}br-neighbor 000013AC 00000000 0001 0 0 0 0000FFFF 0 0 0\n"),
                "br-allowed",
                address
            ));
        }
    }
}

pub(crate) fn host_relay_supported(network_id: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::supported(network_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = network_id;
        false
    }
}

pub(super) struct LoopbackRelay {
    stop_signal: Mutex<Option<oneshot::Sender<()>>>,
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl LoopbackRelay {
    #[cfg(any(target_os = "linux", test))]
    fn from_task(stop: oneshot::Sender<()>, task: JoinHandle<()>) -> Self {
        Self {
            stop_signal: Mutex::new(Some(stop)),
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    pub(super) async fn start(
        docker: Arc<LocalDockerImages>,
        claim: Arc<ContainerClaim>,
        gateway: LoopbackGateway,
        lease: &PortLease,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self, DockerSettingsError> {
        #[cfg(target_os = "linux")]
        {
            linux::start(docker, claim, gateway, lease, current).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (docker, claim, gateway, lease, current);
            Err(DockerSettingsError::GatewayUnsupported)
        }
    }

    pub(super) fn running(&self) -> bool {
        self.stop_signal
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|stop| !stop.is_closed())
    }

    pub(super) async fn stop(&self) {
        if let Some(stop) = self.stop_signal.lock().unwrap().take() {
            let _ = stop.send(());
        }
        let mut task = self.task.lock().await;
        if let Some(worker) = task.as_mut() {
            // A cancelled waiter leaves the join handle for the next release.
            let _ = worker.await;
            task.take();
        }
    }
}

impl Drop for LoopbackRelay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_signal.get_mut().unwrap().take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.get_mut().take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{poll_fn, Future};
    use std::task::Poll;

    #[tokio::test]
    async fn concurrent_or_cancelled_relay_stop_still_joins_client_shutdown() {
        for cancel_first in [false, true] {
            let (stop, stopped) = oneshot::channel();
            let (drained, finish) = oneshot::channel();
            let relay = LoopbackRelay::from_task(
                stop,
                tokio::spawn(async move {
                    let _ = stopped.await;
                    let _ = finish.await;
                }),
            );
            let mut first = Some(Box::pin(relay.stop()));
            assert!(
                poll_fn(|cx| Poll::Ready(first.as_mut().unwrap().as_mut().poll(cx).is_pending()))
                    .await
            );
            if cancel_first {
                drop(first.take());
            }
            let mut second = Box::pin(relay.stop());
            assert!(
                poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx).is_pending())).await,
                "the exact container stop may proceed only after relay client shutdown"
            );
            drained.send(()).unwrap();
            if let Some(first) = first {
                first.await;
            }
            second.await;
        }
    }
}
