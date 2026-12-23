//! Standalone TauriCord proxy server.
//!
//! Accepts TCPR sessions from TauriCord clients, authenticates them
//! with the configured secret (Noise NNpsk0 handshake, see
//! `tauricord-transport`), and forwards their TCP streams and UDP
//! datagrams to Discord infrastructure using ordinary TCP/UDP.
//! Discord's TLS is end-to-end between the client WebView and
//! Discord; this server only sees encrypted bytes and destination
//! hostnames.
//!
//! Secure defaults: the server refuses to start with a placeholder
//! or short secret, and by default only forwards to Discord-owned
//! hostnames (plus IP-literal UDP for voice media, which Discord
//! addresses by IP). Both can be changed in `config.toml`, but the
//! defaults keep a freshly deployed server from becoming an open
//! proxy.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tauricord_protocol::{Frame, PROTOCOL_VERSION};
use tauricord_transport::{Session, SessionHandle};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, Semaphore};

pub const PLACEHOLDER_SECRET: &str = "CHANGE_THIS_SECRET";
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
const IO_BUFFER: usize = 32 * 1024;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("config error: {0}")]
    Config(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerSection,
    pub security: SecuritySection,
    pub transport: TransportSection,
    pub logging: LoggingSection,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerSection {
    pub host: String,
    pub port: u16,
    pub max_clients: usize,
    pub max_streams_per_client: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecuritySection {
    pub secret: String,
    /// Hostname patterns the proxy will dial, e.g. `*.discord.com`.
    pub allowed_hosts: Vec<String>,
    /// Forward to any destination. Off by default; enabling this
    /// makes the server a general-purpose proxy for anyone who
    /// knows the secret.
    pub allow_all_destinations: bool,
    /// Allow UDP datagrams to IP-literal destinations. Discord
    /// voice/video media endpoints are addressed by IP, so this is
    /// required for voice. Restricted by `udp_port_min/max`.
    pub allow_udp_ip_destinations: bool,
    pub udp_port_min: u16,
    pub udp_port_max: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransportSection {
    pub protocol: String,
    pub encryption: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingSection {
    pub level: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerSection::default(),
            security: SecuritySection::default(),
            transport: TransportSection::default(),
            logging: LoggingSection::default(),
        }
    }
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            port: 28443,
            max_clients: 64,
            max_streams_per_client: 512,
        }
    }
}

impl Default for SecuritySection {
    fn default() -> Self {
        Self {
            secret: String::new(),
            allowed_hosts: [
                "*.discord.com",
                "discord.com",
                "*.discord.gg",
                "discord.gg",
                "*.discord.media",
                "*.discordapp.com",
                "*.discordapp.net",
                "*.discordcdn.com",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            allow_all_destinations: false,
            allow_udp_ip_destinations: true,
            udp_port_min: 1024,
            udp_port_max: 65535,
        }
    }
}

impl Default for TransportSection {
    fn default() -> Self {
        Self {
            protocol: "TCPR".into(),
            encryption: true,
        }
    }
}

impl Default for LoggingSection {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}

impl Config {
    pub fn from_toml_str(text: &str) -> Result<Config, ServerError> {
        let config: Config =
            toml::from_str(text).map_err(|e| ServerError::Config(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn from_file(path: &Path) -> Result<Config, ServerError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ServerError::Config(format!("cannot read {}: {e}", path.display())))?;
        Self::from_toml_str(&text)
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        let secret = &self.security.secret;
        if secret.is_empty() || secret == PLACEHOLDER_SECRET {
            return Err(ServerError::Config(
                "security.secret is not set. Generate a long random secret and put it in config.toml; \
                 the same secret is entered in TauriCord's Proxy Settings."
                    .into(),
            ));
        }
        if secret.chars().count() < 16 {
            return Err(ServerError::Config(
                "security.secret must be at least 16 characters (32+ random characters recommended)".into(),
            ));
        }
        if !self.transport.protocol.eq_ignore_ascii_case("TCPR") {
            return Err(ServerError::Config(
                "transport.protocol must be \"TCPR\"".into(),
            ));
        }
        if !self.transport.encryption {
            return Err(ServerError::Config(
                "transport.encryption cannot be disabled; TCPR is always encrypted".into(),
            ));
        }
        if self.server.port == 0 {
            return Err(ServerError::Config("server.port must not be 0".into()));
        }
        if self.security.udp_port_min > self.security.udp_port_max {
            return Err(ServerError::Config(
                "security.udp_port_min exceeds udp_port_max".into(),
            ));
        }
        Ok(())
    }

    fn host_allowed(&self, host: &str) -> bool {
        if self.security.allow_all_destinations {
            return true;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.security.allowed_hosts.iter().any(|pattern| {
            let pattern = pattern.trim_end_matches('.').to_ascii_lowercase();
            if let Some(suffix) = pattern.strip_prefix("*.") {
                host == suffix || host.ends_with(&format!(".{suffix}"))
            } else {
                host == pattern
            }
        })
    }

    /// May this TCP destination be dialed?
    pub fn tcp_destination_allowed(&self, host: &str, _port: u16) -> bool {
        if self.security.allow_all_destinations {
            return true;
        }
        if host.parse::<IpAddr>().is_ok() {
            // Discord web/gateway/CDN traffic is hostname-addressed.
            // Refusing IP-literal TCP by default prevents the server
            // being used to reach arbitrary internal addresses.
            return self.host_allowed(host);
        }
        self.host_allowed(host)
    }

    /// May this UDP datagram be forwarded?
    pub fn udp_destination_allowed(&self, host: &str, port: u16) -> bool {
        if !(self.security.udp_port_min..=self.security.udp_port_max).contains(&port) {
            return false;
        }
        if self.security.allow_all_destinations {
            return true;
        }
        if host.parse::<IpAddr>().is_ok() {
            return self.security.allow_udp_ip_destinations;
        }
        self.host_allowed(host)
    }
}

#[derive(Default)]
pub struct ServerStats {
    pub active_clients: AtomicUsize,
    pub total_clients: AtomicU64,
    pub rejected_clients: AtomicU64,
    pub tcp_streams: AtomicU64,
    pub udp_datagrams: AtomicU64,
}

pub struct ProxyServer {
    config: Arc<Config>,
    stats: Arc<ServerStats>,
}

impl ProxyServer {
    pub fn new(config: Config) -> Self {
        Self {
            config: Arc::new(config),
            stats: Arc::new(ServerStats::default()),
        }
    }

    pub fn stats(&self) -> Arc<ServerStats> {
        self.stats.clone()
    }

    /// Run until `shutdown` resolves, then stop accepting and let
    /// in-flight client tasks finish briefly before returning.
    pub async fn run<F>(&self, shutdown: F) -> Result<(), ServerError>
    where
        F: std::future::Future<Output = ()>,
    {
        let addr = format!("{}:{}", self.config.server.host, self.config.server.port);
        let listener = TcpListener::bind(&addr).await?;
        tracing::info!(%addr, "tauricord-proxy listening (TCPR, encrypted)");
        if self.config.security.allow_all_destinations {
            tracing::warn!("allow_all_destinations is ON: this server forwards to any destination for clients that know the secret");
        }
        let semaphore = Arc::new(Semaphore::new(self.config.server.max_clients.max(1)));
        let mut clients = tokio::task::JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    tracing::info!("shutdown requested; stopping listener");
                    break;
                }
                accepted = listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::warn!(error = %e, "accept failed");
                            continue;
                        }
                    };
                    let permit = match semaphore.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => {
                            tracing::warn!(%peer, "client limit reached; rejecting connection");
                            self.stats.rejected_clients.fetch_add(1, Ordering::Relaxed);
                            drop(stream);
                            continue;
                        }
                    };
                    let config = self.config.clone();
                    let stats = self.stats.clone();
                    clients.spawn(async move {
                        let _permit = permit;
                        stats.active_clients.fetch_add(1, Ordering::Relaxed);
                        stats.total_clients.fetch_add(1, Ordering::Relaxed);
                        if let Err(e) = handle_client(stream, config, stats.clone()).await {
                            tracing::debug!(%peer, error = %e, "client session ended");
                        }
                        stats.active_clients.fetch_sub(1, Ordering::Relaxed);
                    });
                }
            }
        }
        // Graceful drain with a bound so shutdown cannot hang forever.
        let drain = async { while clients.join_next().await.is_some() {} };
        if tokio::time::timeout(Duration::from_secs(5), drain)
            .await
            .is_err()
        {
            clients.abort_all();
        }
        tracing::info!("tauricord-proxy stopped");
        Ok(())
    }
}

enum StreamEvent {
    TcpData(Vec<u8>),
    TcpClose,
    UdpData {
        host: String,
        port: u16,
        data: Vec<u8>,
    },
    UdpClose,
}

async fn handle_client(
    stream: TcpStream,
    config: Arc<Config>,
    stats: Arc<ServerStats>,
) -> Result<(), ServerError> {
    let _ = stream.set_nodelay(true);
    let peer = stream
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "unknown".into());
    let session = match Session::accept(stream, &config.security.secret).await {
        Ok(s) => s,
        Err(e) => {
            stats.rejected_clients.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(%peer, "rejected unauthenticated connection");
            return Err(ServerError::Config(e.to_string()));
        }
    };
    let (handle, mut frames) = session.into_parts();
    let mut streams: HashMap<u32, mpsc::Sender<StreamEvent>> = HashMap::new();
    let mut greeted = false;

    while let Some(frame) = frames.recv().await {
        match frame {
            Frame::Hello { version, client } => {
                if version != PROTOCOL_VERSION {
                    let _ = handle
                        .send(&Frame::Error {
                            id: 0,
                            message: format!("unsupported TCPR version {version}"),
                        })
                        .await;
                    break;
                }
                greeted = true;
                tracing::info!(%peer, %client, "client connected");
                let _ = handle
                    .send(&Frame::HelloAck {
                        version: PROTOCOL_VERSION,
                        server: format!("tauricord-proxy/{}", env!("CARGO_PKG_VERSION")),
                    })
                    .await;
            }
            Frame::Ping { nonce } => {
                let _ = handle.send(&Frame::Pong { nonce }).await;
            }
            Frame::OpenTcp { id, host, port } => {
                if !greeted {
                    break;
                }
                if streams.len() >= config.server.max_streams_per_client {
                    send_error(&handle, id, "stream limit reached").await;
                    continue;
                }
                if !config.tcp_destination_allowed(&host, port) {
                    tracing::warn!(%peer, %host, port, "refused TCP destination outside allowlist");
                    send_error(&handle, id, "destination not allowed by proxy policy").await;
                    continue;
                }
                let (tx, rx) = mpsc::channel::<StreamEvent>(256);
                streams.insert(id, tx);
                stats.tcp_streams.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(run_tcp_stream(id, host, port, rx, handle.clone()));
            }
            Frame::TcpData { id, data } => {
                if let Some(tx) = streams.get(&id) {
                    let _ = tx.send(StreamEvent::TcpData(data)).await;
                }
            }
            Frame::TcpClose { id } => {
                if let Some(tx) = streams.remove(&id) {
                    let _ = tx.send(StreamEvent::TcpClose).await;
                }
            }
            Frame::UdpAssociate { id } => {
                if !greeted {
                    break;
                }
                if streams.len() >= config.server.max_streams_per_client {
                    send_error(&handle, id, "stream limit reached").await;
                    continue;
                }
                let (tx, rx) = mpsc::channel::<StreamEvent>(512);
                streams.insert(id, tx);
                tokio::spawn(run_udp_association(
                    id,
                    rx,
                    handle.clone(),
                    config.clone(),
                    stats.clone(),
                ));
            }
            Frame::UdpData {
                id,
                host,
                port,
                data,
            } => {
                if let Some(tx) = streams.get(&id) {
                    let _ = tx.send(StreamEvent::UdpData { host, port, data }).await;
                }
            }
            Frame::UdpClose { id } => {
                if let Some(tx) = streams.remove(&id) {
                    let _ = tx.send(StreamEvent::UdpClose).await;
                }
            }
            // Frames a server should never receive.
            Frame::HelloAck { .. }
            | Frame::TcpOpened { .. }
            | Frame::Pong { .. }
            | Frame::Error { .. } => {}
        }
    }
    tracing::info!(%peer, "client disconnected");
    Ok(())
}

async fn send_error(handle: &SessionHandle, id: u32, message: &str) {
    let _ = handle
        .send(&Frame::Error {
            id,
            message: message.to_string(),
        })
        .await;
}

async fn run_tcp_stream(
    id: u32,
    host: String,
    port: u16,
    mut events: mpsc::Receiver<StreamEvent>,
    handle: SessionHandle,
) {
    let target = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let stream = match tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(&target)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            send_error(&handle, id, &format!("connect failed: {}", e.kind())).await;
            return;
        }
        Err(_) => {
            send_error(&handle, id, "connect timed out").await;
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    if handle.send(&Frame::TcpOpened { id }).await.is_err() {
        return;
    }
    let (mut reader, mut writer) = stream.into_split();
    let read_handle = handle.clone();
    let reader_task = tokio::spawn(async move {
        let mut buf = vec![0u8; IO_BUFFER];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if read_handle.send_tcp_data(id, &buf[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
        let _ = read_handle.send(&Frame::TcpClose { id }).await;
    });
    while let Some(event) = events.recv().await {
        match event {
            StreamEvent::TcpData(data) => {
                if writer.write_all(&data).await.is_err() {
                    break;
                }
            }
            StreamEvent::TcpClose => {
                let _ = writer.shutdown().await;
                break;
            }
            _ => {}
        }
    }
    reader_task.abort();
}

async fn run_udp_association(
    id: u32,
    mut events: mpsc::Receiver<StreamEvent>,
    handle: SessionHandle,
    config: Arc<Config>,
    stats: Arc<ServerStats>,
) {
    let socket = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => Arc::new(s),
        Err(e) => {
            send_error(&handle, id, &format!("UDP bind failed: {}", e.kind())).await;
            return;
        }
    };
    let recv_socket = socket.clone();
    let recv_handle = handle.clone();
    let recv_stats = stats.clone();
    let recv_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 65_535];
        loop {
            match recv_socket.recv_from(&mut buf).await {
                Ok((n, source)) => {
                    recv_stats.udp_datagrams.fetch_add(1, Ordering::Relaxed);
                    let frame = Frame::UdpData {
                        id,
                        host: source.ip().to_string(),
                        port: source.port(),
                        data: buf[..n].to_vec(),
                    };
                    if recv_handle.send(&frame).await.is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });
    while let Some(event) = events.recv().await {
        match event {
            StreamEvent::UdpData { host, port, data } => {
                if !config.udp_destination_allowed(&host, port) {
                    tracing::warn!(%host, port, "refused UDP destination outside policy");
                    continue;
                }
                let target = if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]:{port}")
                } else {
                    format!("{host}:{port}")
                };
                // Resolution happens here, on the proxy, so DNS for
                // Discord hostnames also leaves from the VPS.
                let resolved = tokio::net::lookup_host(&target)
                    .await
                    .ok()
                    .and_then(|mut addrs| addrs.next());
                if let Some(addr) = resolved {
                    if socket.send_to(&data, addr).await.is_ok() {
                        stats.udp_datagrams.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            StreamEvent::UdpClose => break,
            _ => {}
        }
    }
    recv_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_secret_is_refused() {
        let cfg = Config::from_toml_str("[security]\nsecret = \"CHANGE_THIS_SECRET\"\n");
        assert!(cfg.is_err());
        let cfg = Config::from_toml_str("[security]\nsecret = \"short\"\n");
        assert!(cfg.is_err());
        let cfg = Config::from_toml_str(
            "[server]\nhost = \"0.0.0.0\"\nport = 28443\n[security]\nsecret = \"a-very-long-random-secret-value\"\n[transport]\nprotocol = \"TCPR\"\nencryption = true\n",
        )
        .unwrap();
        assert_eq!(cfg.server.port, 28443);
    }

    #[test]
    fn encryption_cannot_be_disabled() {
        let cfg = Config::from_toml_str(
            "[security]\nsecret = \"a-very-long-random-secret-value\"\n[transport]\nencryption = false\n",
        );
        assert!(cfg.is_err());
    }

    #[test]
    fn discord_allowlist() {
        let mut cfg = Config::default();
        cfg.security.secret = "a-very-long-random-secret-value".into();
        assert!(cfg.tcp_destination_allowed("gateway.discord.gg", 443));
        assert!(cfg.tcp_destination_allowed("discord.com", 443));
        assert!(cfg.tcp_destination_allowed("cdn.discordapp.com", 443));
        assert!(!cfg.tcp_destination_allowed("example.com", 443));
        assert!(!cfg.tcp_destination_allowed("discord.com.evil.example", 443));
        assert!(!cfg.tcp_destination_allowed("169.254.169.254", 80));
        // Voice media: IP-literal UDP inside the configured range.
        assert!(cfg.udp_destination_allowed("203.0.113.10", 50000));
        assert!(!cfg.udp_destination_allowed("203.0.113.10", 53));
        assert!(!cfg.udp_destination_allowed("example.com", 50000));
    }
}
