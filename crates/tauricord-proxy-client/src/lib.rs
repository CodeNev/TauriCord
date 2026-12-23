//! TCPR client and local SOCKS5 bridge.
//!
//! The WebView cannot speak TCPR directly, so TauriCord runs a
//! tiny SOCKS5 server on `127.0.0.1` and points the WebView's
//! proxy setting at it (`socks5://127.0.0.1:<port>`, supported by
//! Tauri/wry on Windows and Linux). Every SOCKS5 TCP connection and
//! UDP association is multiplexed as a stream over the single
//! encrypted TCPR session to the user's proxy server. Hostnames are
//! forwarded unresolved, so DNS for Discord also happens on the
//! proxy side. The bridge listens on loopback only and is never
//! reachable from the network.
//!
//! Reconnection: if the TCPR session drops and `auto_reconnect` is
//! on, the manager reconnects with exponential backoff (1s → 30s
//! cap). Existing WebView connections through the old session are
//! closed, exactly as with any proxy; Discord's own gateway
//! reconnect logic then re-establishes its session over the new
//! tunnel.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauricord_core::ProxyEntry;
use tauricord_protocol::{Frame, PROTOCOL_VERSION};
use tauricord_transport::{Session, SessionHandle, SessionStats};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch, Mutex};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("invalid proxy settings: {0}")]
    Settings(String),
    #[error("could not reach proxy server: {0}")]
    Unreachable(String),
    #[error("authentication failed (check the proxy secret)")]
    Authentication,
    #[error("proxy server did not answer in time")]
    Timeout,
    #[error("local bridge error: {0}")]
    Bridge(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeStatus {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
    Error(String),
}

impl BridgeStatus {
    pub fn label(&self) -> String {
        match self {
            BridgeStatus::Disconnected => "Disconnected".into(),
            BridgeStatus::Connecting => "Connecting…".into(),
            BridgeStatus::Connected => "Connected".into(),
            BridgeStatus::Reconnecting { attempt } => format!("Reconnecting (attempt {attempt})…"),
            BridgeStatus::Error(e) => format!("Error: {e}"),
        }
    }
}

/// Connect, authenticate, exchange Hello and Ping/Pong, and report
/// round-trip latency. Used by the "Test connection" button.
pub async fn test_connection(settings: &ProxyEntry) -> Result<Duration, ClientError> {
    settings
        .validate_for_connect()
        .map_err(|e| ClientError::Settings(e.to_string()))?;
    let started = Instant::now();
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(settings.endpoint()))
        .await
        .map_err(|_| ClientError::Timeout)?
        .map_err(|e| ClientError::Unreachable(e.kind().to_string()))?;
    let _ = stream.set_nodelay(true);
    let session = Session::connect(stream, &settings.secret)
        .await
        .map_err(|_| ClientError::Authentication)?;
    let (handle, mut frames) = session.into_parts();
    handle
        .send(&Frame::Hello {
            version: PROTOCOL_VERSION,
            client: format!("TauriCord/{} (test)", env!("CARGO_PKG_VERSION")),
        })
        .await
        .map_err(|_| ClientError::Unreachable("session closed".into()))?;
    let nonce = 0x7463_7072_u64; // "tcpr"
    let mut greeted = false;
    let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => return Err(ClientError::Timeout),
            frame = frames.recv() => {
                match frame {
                    Some(Frame::HelloAck { .. }) if !greeted => {
                        greeted = true;
                        handle.send(&Frame::Ping { nonce }).await
                            .map_err(|_| ClientError::Unreachable("session closed".into()))?;
                    }
                    Some(Frame::Pong { nonce: n }) if n == nonce => {
                        return Ok(started.elapsed());
                    }
                    Some(Frame::Error { message, .. }) => {
                        return Err(ClientError::Unreachable(message));
                    }
                    Some(_) => {}
                    None => return Err(ClientError::Unreachable("session closed".into())),
                }
            }
        }
    }
}

enum LocalEvent {
    Opened,
    Data(Vec<u8>),
    UdpData {
        host: String,
        port: u16,
        data: Vec<u8>,
    },
    Closed,
    Failed(String),
}

type Registry = Arc<Mutex<HashMap<u32, mpsc::Sender<LocalEvent>>>>;

struct Shared {
    settings: ProxyEntry,
    session: Mutex<Option<SessionHandle>>,
    registry: Registry,
    next_id: AtomicU32,
    stopped: AtomicBool,
    status: watch::Sender<BridgeStatus>,
}

impl Shared {
    fn alloc_id(&self) -> u32 {
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    async fn current_session(&self) -> Option<SessionHandle> {
        self.session.lock().await.clone()
    }

    /// Wait briefly for a (re)connecting session to become usable.
    async fn wait_session(&self, timeout: Duration) -> Option<SessionHandle> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(s) = self.current_session().await {
                return Some(s);
            }
            if self.stopped.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Handle to a running bridge. Dropping or calling `stop` shuts it
/// down; the WebView must then be recreated without the proxy (or
/// with a new bridge) to pick up the change.
pub struct Bridge {
    pub local_addr: SocketAddr,
    status_rx: watch::Receiver<BridgeStatus>,
    shared: Arc<Shared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Bridge {
    pub fn status(&self) -> BridgeStatus {
        self.status_rx.borrow().clone()
    }

    pub fn status_receiver(&self) -> watch::Receiver<BridgeStatus> {
        self.status_rx.clone()
    }

    pub async fn stats(&self) -> Option<Arc<SessionStats>> {
        self.shared.current_session().await.map(|s| s.stats())
    }

    pub fn stop(mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        for task in self.tasks.drain(..) {
            task.abort();
        }
        let _ = self.shared.status.send(BridgeStatus::Disconnected);
    }
}

/// Start the local SOCKS5 bridge and the TCPR session manager.
pub async fn start_bridge(settings: ProxyEntry, bridge_port: u16) -> Result<Bridge, ClientError> {
    settings
        .validate_for_connect()
        .map_err(|e| ClientError::Settings(e.to_string()))?;
    let listener = TcpListener::bind(("127.0.0.1", bridge_port))
        .await
        .map_err(|e| ClientError::Bridge(format!("cannot bind local bridge port: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| ClientError::Bridge(e.to_string()))?;
    let (status_tx, status_rx) = watch::channel(BridgeStatus::Connecting);
    let shared = Arc::new(Shared {
        settings,
        session: Mutex::new(None),
        registry: Arc::new(Mutex::new(HashMap::new())),
        next_id: AtomicU32::new(1),
        stopped: AtomicBool::new(false),
        status: status_tx,
    });
    let manager = tokio::spawn(run_session_manager(shared.clone()));
    let socks = tokio::spawn(run_socks_server(listener, shared.clone()));
    Ok(Bridge {
        local_addr,
        status_rx,
        shared,
        tasks: vec![manager, socks],
    })
}

async fn run_session_manager(shared: Arc<Shared>) {
    let mut attempt: u32 = 0;
    loop {
        if shared.stopped.load(Ordering::Relaxed) {
            return;
        }
        let _ = shared.status.send(if attempt == 0 {
            BridgeStatus::Connecting
        } else {
            BridgeStatus::Reconnecting { attempt }
        });
        match connect_session(&shared.settings).await {
            Ok((handle, frames)) => {
                attempt = 0;
                *shared.session.lock().await = Some(handle.clone());
                let _ = shared.status.send(BridgeStatus::Connected);
                tracing::info!("TCPR session established");
                dispatch_frames(frames, handle, shared.clone()).await;
                *shared.session.lock().await = None;
                // Fail every in-flight stream so the WebView sees a
                // clean close instead of hanging sockets.
                let mut registry = shared.registry.lock().await;
                for (_, tx) in registry.drain() {
                    let _ = tx.send(LocalEvent::Closed).await;
                }
                drop(registry);
                if shared.stopped.load(Ordering::Relaxed) {
                    return;
                }
                tracing::warn!("TCPR session lost");
                if !shared.settings.auto_reconnect {
                    let _ = shared
                        .status
                        .send(BridgeStatus::Error("connection lost".into()));
                    return;
                }
            }
            Err(e) => {
                if shared.stopped.load(Ordering::Relaxed) {
                    return;
                }
                tracing::warn!(error = %e, "TCPR connect failed");
                if !shared.settings.auto_reconnect {
                    let _ = shared.status.send(BridgeStatus::Error(e.to_string()));
                    return;
                }
            }
        }
        attempt += 1;
        let backoff = Duration::from_secs((1u64 << attempt.min(5)).min(30));
        tokio::time::sleep(backoff).await;
    }
}

async fn connect_session(
    settings: &ProxyEntry,
) -> Result<(SessionHandle, mpsc::Receiver<Frame>), ClientError> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(settings.endpoint()))
        .await
        .map_err(|_| ClientError::Timeout)?
        .map_err(|e| ClientError::Unreachable(e.kind().to_string()))?;
    let _ = stream.set_nodelay(true);
    let session = Session::connect(stream, &settings.secret)
        .await
        .map_err(|_| ClientError::Authentication)?;
    let (handle, mut frames) = session.into_parts();
    handle
        .send(&Frame::Hello {
            version: PROTOCOL_VERSION,
            client: format!("TauriCord/{}", env!("CARGO_PKG_VERSION")),
        })
        .await
        .map_err(|_| ClientError::Unreachable("session closed".into()))?;
    // Wait for HelloAck before declaring the session usable.
    let ack = tokio::time::timeout(CONNECT_TIMEOUT, async {
        while let Some(frame) = frames.recv().await {
            match frame {
                Frame::HelloAck { .. } => return Ok(()),
                Frame::Error { message, .. } => return Err(ClientError::Unreachable(message)),
                _ => {}
            }
        }
        Err(ClientError::Unreachable("session closed".into()))
    })
    .await
    .map_err(|_| ClientError::Timeout)??;
    let _ = ack;
    Ok((handle, frames))
}

async fn dispatch_frames(
    mut frames: mpsc::Receiver<Frame>,
    handle: SessionHandle,
    shared: Arc<Shared>,
) {
    let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.tick().await;
    let mut nonce: u64 = 0;
    loop {
        tokio::select! {
            _ = keepalive.tick() => {
                nonce += 1;
                if handle.send(&Frame::Ping { nonce }).await.is_err() {
                    return;
                }
            }
            frame = frames.recv() => {
                let Some(frame) = frame else { return };
                match frame {
                    Frame::Ping { nonce } => {
                        let _ = handle.send(&Frame::Pong { nonce }).await;
                    }
                    Frame::Pong { .. } | Frame::HelloAck { .. } | Frame::Hello { .. } => {}
                    Frame::TcpOpened { id } => {
                        send_local(&shared, id, LocalEvent::Opened).await;
                    }
                    Frame::TcpData { id, data } => {
                        send_local(&shared, id, LocalEvent::Data(data)).await;
                    }
                    Frame::TcpClose { id } => {
                        send_local(&shared, id, LocalEvent::Closed).await;
                        shared.registry.lock().await.remove(&id);
                    }
                    Frame::UdpData { id, host, port, data } => {
                        send_local(&shared, id, LocalEvent::UdpData { host, port, data }).await;
                    }
                    Frame::Error { id, message } => {
                        if id == 0 {
                            tracing::warn!(%message, "proxy session error");
                        } else {
                            send_local(&shared, id, LocalEvent::Failed(message)).await;
                            shared.registry.lock().await.remove(&id);
                        }
                    }
                    Frame::OpenTcp { .. } | Frame::UdpAssociate { .. } | Frame::UdpClose { .. } => {}
                }
            }
        }
    }
}

async fn send_local(shared: &Arc<Shared>, id: u32, event: LocalEvent) {
    let tx = { shared.registry.lock().await.get(&id).cloned() };
    if let Some(tx) = tx {
        let _ = tx.send(event).await;
    }
}

// ---------------------------------------------------------------------
// SOCKS5 bridge (RFC 1928, no-auth, CONNECT + UDP ASSOCIATE)
// ---------------------------------------------------------------------

async fn run_socks_server(listener: TcpListener, shared: Arc<Shared>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_socks(stream, shared).await;
                });
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

struct SocksTarget {
    host: String,
    port: u16,
}

async fn read_socks_target(stream: &mut TcpStream) -> std::io::Result<SocksTarget> {
    let atyp = stream.read_u8().await?;
    let host = match atyp {
        0x01 => {
            let mut octets = [0u8; 4];
            stream.read_exact(&mut octets).await?;
            IpAddr::V4(Ipv4Addr::from(octets)).to_string()
        }
        0x03 => {
            let len = stream.read_u8().await? as usize;
            let mut name = vec![0u8; len];
            stream.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        0x04 => {
            let mut octets = [0u8; 16];
            stream.read_exact(&mut octets).await?;
            IpAddr::V6(Ipv6Addr::from(octets)).to_string()
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad address type",
            ))
        }
    };
    let port = stream.read_u16().await?;
    Ok(SocksTarget { host, port })
}

async fn socks_reply(stream: &mut TcpStream, code: u8, addr: SocketAddr) -> std::io::Result<()> {
    let mut reply = vec![0x05, code, 0x00];
    match addr.ip() {
        IpAddr::V4(v4) => {
            reply.push(0x01);
            reply.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            reply.push(0x04);
            reply.extend_from_slice(&v6.octets());
        }
    }
    reply.extend_from_slice(&addr.port().to_be_bytes());
    stream.write_all(&reply).await
}

async fn handle_socks(mut stream: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    // Greeting: VER, NMETHODS, METHODS...
    let version = stream.read_u8().await?;
    if version != 0x05 {
        return Ok(());
    }
    let nmethods = stream.read_u8().await? as usize;
    let mut methods = vec![0u8; nmethods];
    stream.read_exact(&mut methods).await?;
    // No authentication: loopback only, the TCPR secret is the auth.
    stream.write_all(&[0x05, 0x00]).await?;
    // Request: VER, CMD, RSV, ATYP, DST, PORT
    let mut head = [0u8; 3];
    stream.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Ok(());
    }
    let command = head[1];
    let target = read_socks_target(&mut stream).await?;
    match command {
        0x01 => socks_connect(stream, shared, target).await,
        0x03 => socks_udp_associate(stream, shared).await,
        _ => {
            let _ = socks_reply(&mut stream, 0x07, "127.0.0.1:0".parse().unwrap()).await;
            Ok(())
        }
    }
}

async fn socks_connect(
    mut stream: TcpStream,
    shared: Arc<Shared>,
    target: SocksTarget,
) -> std::io::Result<()> {
    let Some(session) = shared.wait_session(OPEN_TIMEOUT).await else {
        let _ = socks_reply(&mut stream, 0x01, "127.0.0.1:0".parse().unwrap()).await;
        return Ok(());
    };
    let id = shared.alloc_id();
    let (tx, mut rx) = mpsc::channel::<LocalEvent>(256);
    shared.registry.lock().await.insert(id, tx);
    if session
        .send(&Frame::OpenTcp {
            id,
            host: target.host.clone(),
            port: target.port,
        })
        .await
        .is_err()
    {
        shared.registry.lock().await.remove(&id);
        let _ = socks_reply(&mut stream, 0x01, "127.0.0.1:0".parse().unwrap()).await;
        return Ok(());
    }
    // Wait for the proxy to confirm the outbound connection.
    let opened = tokio::time::timeout(OPEN_TIMEOUT, async {
        while let Some(event) = rx.recv().await {
            match event {
                LocalEvent::Opened => return true,
                LocalEvent::Failed(reason) => {
                    tracing::debug!(%reason, "proxy refused stream");
                    return false;
                }
                LocalEvent::Closed => return false,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if !opened {
        shared.registry.lock().await.remove(&id);
        let _ = socks_reply(&mut stream, 0x05, "127.0.0.1:0".parse().unwrap()).await;
        return Ok(());
    }
    socks_reply(&mut stream, 0x00, "127.0.0.1:0".parse().unwrap()).await?;
    let (mut reader, mut writer) = stream.into_split();
    let up_session = session.clone();
    let up = tokio::spawn(async move {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if up_session.send_tcp_data(id, &buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = up_session.send(&Frame::TcpClose { id }).await;
    });
    while let Some(event) = rx.recv().await {
        match event {
            LocalEvent::Data(data) => {
                if writer.write_all(&data).await.is_err() {
                    break;
                }
            }
            LocalEvent::Closed | LocalEvent::Failed(_) => break,
            _ => {}
        }
    }
    shared.registry.lock().await.remove(&id);
    up.abort();
    Ok(())
}

async fn socks_udp_associate(mut control: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let Some(session) = shared.wait_session(OPEN_TIMEOUT).await else {
        let _ = socks_reply(&mut control, 0x01, "127.0.0.1:0".parse().unwrap()).await;
        return Ok(());
    };
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    let relay_addr = udp.local_addr()?;
    let id = shared.alloc_id();
    let (tx, mut rx) = mpsc::channel::<LocalEvent>(512);
    shared.registry.lock().await.insert(id, tx);
    if session.send(&Frame::UdpAssociate { id }).await.is_err() {
        shared.registry.lock().await.remove(&id);
        let _ = socks_reply(&mut control, 0x01, "127.0.0.1:0".parse().unwrap()).await;
        return Ok(());
    }
    socks_reply(&mut control, 0x00, relay_addr).await?;

    // Client -> proxy datagrams.
    let up_udp = udp.clone();
    let up_session = session.clone();
    let client_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let up_client_addr = client_addr.clone();
    let up = tokio::spawn(async move {
        let mut buf = vec![0u8; 65_535];
        loop {
            let Ok((n, from)) = up_udp.recv_from(&mut buf).await else {
                return;
            };
            *up_client_addr.lock().await = Some(from);
            // SOCKS UDP header: RSV(2) FRAG(1) ATYP DST PORT DATA
            let Some((host, port, payload)) = parse_socks_udp(&buf[..n]) else {
                continue;
            };
            let frame = Frame::UdpData {
                id,
                host,
                port,
                data: payload.to_vec(),
            };
            if up_session.send(&frame).await.is_err() {
                return;
            }
        }
    });

    // Proxy -> client datagrams, until the control connection ends.
    let mut control_buf = [0u8; 1];
    loop {
        tokio::select! {
            read = control.read(&mut control_buf) => {
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            event = rx.recv() => {
                match event {
                    Some(LocalEvent::UdpData { host, port, data }) => {
                        if let Some(client) = *client_addr.lock().await {
                            let packet = build_socks_udp(&host, port, &data);
                            let _ = udp.send_to(&packet, client).await;
                        }
                    }
                    Some(LocalEvent::Closed) | Some(LocalEvent::Failed(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
    shared.registry.lock().await.remove(&id);
    let _ = session.send(&Frame::UdpClose { id }).await;
    up.abort();
    Ok(())
}

fn parse_socks_udp(packet: &[u8]) -> Option<(String, u16, &[u8])> {
    if packet.len() < 4 || packet[2] != 0 {
        return None; // fragmented datagrams are not supported
    }
    let atyp = packet[3];
    let (host, mut pos) = match atyp {
        0x01 => {
            if packet.len() < 10 {
                return None;
            }
            (
                IpAddr::V4(Ipv4Addr::new(packet[4], packet[5], packet[6], packet[7])).to_string(),
                8,
            )
        }
        0x03 => {
            let len = *packet.get(4)? as usize;
            let name = packet.get(5..5 + len)?;
            (String::from_utf8_lossy(name).into_owned(), 5 + len)
        }
        0x04 => {
            let octets: [u8; 16] = packet.get(4..20)?.try_into().ok()?;
            (IpAddr::V6(Ipv6Addr::from(octets)).to_string(), 20)
        }
        _ => return None,
    };
    let port = u16::from_be_bytes([*packet.get(pos)?, *packet.get(pos + 1)?]);
    pos += 2;
    Some((host, port, &packet[pos..]))
}

fn build_socks_udp(host: &str, port: u16, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0, 0, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            packet.push(0x01);
            packet.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            packet.push(0x04);
            packet.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            packet.push(0x03);
            packet.push(host.len().min(255) as u8);
            packet.extend_from_slice(&host.as_bytes()[..host.len().min(255)]);
        }
    }
    packet.extend_from_slice(&port.to_be_bytes());
    packet.extend_from_slice(data);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socks_udp_roundtrip() {
        let packet = build_socks_udp("203.0.113.10", 50000, b"opus-frame");
        let (host, port, payload) = parse_socks_udp(&packet).unwrap();
        assert_eq!(host, "203.0.113.10");
        assert_eq!(port, 50000);
        assert_eq!(payload, b"opus-frame");
    }
}
