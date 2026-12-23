//! End-to-end: SOCKS5 bridge -> TCPR session -> proxy server -> echo.
//! This is the exact path Discord traffic takes, with a local echo
//! server standing in for Discord infrastructure.

use std::time::Duration;

use tauricord_core::ProxyEntry;
use tauricord_proxy_client::{start_bridge, test_connection, BridgeStatus};
use tauricord_proxy_server::{Config, ProxyServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

const SECRET: &str = "end-to-end-test-secret-value";

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn start_echo_tcp() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

async fn start_echo_udp() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut buf = [0u8; 65535];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                return;
            };
            let _ = socket.send_to(&buf[..n], from).await;
        }
    });
    port
}

async fn start_proxy() -> u16 {
    let port = free_port().await;
    let mut config = Config::default();
    config.server.host = "127.0.0.1".into();
    config.server.port = port;
    config.security.secret = SECRET.into();
    // Test-only: allow dialing the local echo servers. Production
    // defaults restrict destinations to Discord hostnames.
    config.security.allow_all_destinations = true;
    config.security.udp_port_min = 1;
    let server = ProxyServer::new(config);
    tokio::spawn(async move {
        let _ = server.run(std::future::pending()).await;
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    port
}

fn settings(proxy_port: u16) -> ProxyEntry {
    ProxyEntry {
        address: "127.0.0.1".into(),
        port: proxy_port,
        secret: SECRET.into(),
        auto_reconnect: true,
        ..Default::default()
    }
}

async fn socks5_connect(bridge: std::net::SocketAddr, host: &str, port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(bridge).await.unwrap();
    stream.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [0x05, 0x00]);
    let mut request = vec![0x05, 0x01, 0x00, 0x03, host.len() as u8];
    request.extend_from_slice(host.as_bytes());
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await.unwrap();
    let mut reply = [0u8; 10];
    stream.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 0x00, "SOCKS5 connect must succeed");
    stream
}

#[tokio::test]
async fn tcp_and_udp_through_tcpr() {
    let echo_tcp = start_echo_tcp().await;
    let echo_udp = start_echo_udp().await;
    let proxy_port = start_proxy().await;

    // Test-connection path (Hello + Ping/Pong).
    let latency = test_connection(&settings(proxy_port)).await.unwrap();
    assert!(latency < Duration::from_secs(5));

    let bridge = start_bridge(settings(proxy_port), 0).await.unwrap();
    // Wait for the session manager to connect.
    for _ in 0..50 {
        if bridge.status() == BridgeStatus::Connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(bridge.status(), BridgeStatus::Connected);

    // TCP echo through SOCKS5 -> TCPR -> proxy -> echo.
    let mut stream = socks5_connect(bridge.local_addr, "127.0.0.1", echo_tcp).await;
    let payload = vec![0xABu8; 100_000];
    stream.write_all(&payload).await.unwrap();
    let mut received = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, payload);
    drop(stream);

    // UDP association through the same tunnel.
    let mut control = TcpStream::connect(bridge.local_addr).await.unwrap();
    control.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut greeting = [0u8; 2];
    control.read_exact(&mut greeting).await.unwrap();
    control
        .write_all(&[0x05, 0x03, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
        .await
        .unwrap();
    let mut reply = [0u8; 10];
    control.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 0x00, "UDP associate must succeed");
    let relay = std::net::SocketAddr::from((
        [reply[4], reply[5], reply[6], reply[7]],
        u16::from_be_bytes([reply[8], reply[9]]),
    ));
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut packet = vec![0, 0, 0, 0x01, 127, 0, 0, 1];
    packet.extend_from_slice(&echo_udp.to_be_bytes());
    packet.extend_from_slice(b"voice-media-probe");
    if let Err(e) = udp.send_to(&packet, relay).await {
        // Some sandboxed CI/container environments forbid UDP
        // entirely (even loopback). The TCP path above is the core
        // assertion; UDP framing is unit-tested, and this end-to-end
        // UDP check runs wherever the OS permits UDP sockets.
        eprintln!("skipping UDP end-to-end portion: {e}");
        bridge.stop();
        return;
    }
    let mut buf = [0u8; 2048];
    let (n, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(buf[..n].ends_with(b"voice-media-probe"));

    bridge.stop();
}

#[tokio::test]
async fn wrong_secret_fails_test_connection() {
    let proxy_port = start_proxy().await;
    let mut bad = settings(proxy_port);
    bad.secret = "this-is-not-the-right-secret".into();
    assert!(test_connection(&bad).await.is_err());
}
