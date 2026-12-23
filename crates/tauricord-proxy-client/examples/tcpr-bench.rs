//! Local TCPR overhead benchmark.
//!
//! Everything runs on loopback in one process (echo server, proxy
//! server, bridge), so the numbers isolate protocol/encryption
//! overhead from network latency. Run with:
//!
//!   cargo run --release --example tcpr-bench -p tauricord-proxy-client

use std::time::{Duration, Instant};

use tauricord_core::ProxyEntry;
use tauricord_proxy_client::{start_bridge, test_connection, BridgeStatus};
use tauricord_proxy_server::{Config, ProxyServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

const SECRET: &str = "benchmark-secret-value-123456";

async fn echo_tcp() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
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

async fn echo_udp() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65535];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                return;
            };
            let _ = socket.send_to(&buf[..n], from).await;
        }
    });
    port
}

async fn socks_connect(bridge: std::net::SocketAddr, port: u16) -> TcpStream {
    let mut s = TcpStream::connect(bridge).await.unwrap();
    s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    let host = b"127.0.0.1";
    let mut req = vec![0x05, 0x01, 0x00, 0x03, host.len() as u8];
    req.extend_from_slice(host);
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.unwrap();
    let mut reply = [0u8; 10];
    s.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 0);
    s
}

fn percentile(samples: &mut [Duration], p: f64) -> Duration {
    samples.sort();
    let idx = ((samples.len() as f64 - 1.0) * p).round() as usize;
    samples[idx]
}

async fn tcp_rtt(stream: &mut TcpStream, rounds: usize) -> Vec<Duration> {
    let payload = [0x5Au8; 256];
    let mut buf = [0u8; 256];
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let start = Instant::now();
        stream.write_all(&payload).await.unwrap();
        stream.read_exact(&mut buf).await.unwrap();
        samples.push(start.elapsed());
    }
    samples
}

async fn tcp_throughput(stream: TcpStream, total: usize) -> f64 {
    let chunk = vec![0xA5u8; 65536];
    let (mut reader, mut writer) = stream.into_split();
    let start = Instant::now();
    let write_task = tokio::spawn(async move {
        let mut sent = 0usize;
        while sent < total {
            let n = chunk.len().min(total - sent);
            writer.write_all(&chunk[..n]).await.unwrap();
            sent += n;
        }
        writer.shutdown().await.ok();
    });
    let mut received = 0usize;
    let mut buf = vec![0u8; 65536];
    while received < total {
        let n = reader.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        received += n;
    }
    let elapsed = start.elapsed().as_secs_f64();
    write_task.await.ok();
    (received as f64 / 1_048_576.0) / elapsed
}

#[tokio::main]
async fn main() {
    let echo_port = echo_tcp().await;
    let echo_udp_port = echo_udp().await;

    // Proxy server (in-process, loopback, allow-all for the bench).
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    drop(proxy_listener);
    let mut config = Config::default();
    config.server.host = "127.0.0.1".into();
    config.server.port = proxy_port;
    config.security.secret = SECRET.into();
    config.security.allow_all_destinations = true;
    config.security.udp_port_min = 1;
    let server = ProxyServer::new(config);
    tokio::spawn(async move {
        let _ = server.run(std::future::pending()).await;
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    let settings = ProxyEntry {
        address: "127.0.0.1".into(),
        port: proxy_port,
        secret: SECRET.into(),
        auto_reconnect: true,
        ..Default::default()
    };

    // Handshake + hello + ping latency.
    let mut handshakes = Vec::new();
    for _ in 0..20 {
        handshakes.push(test_connection(&settings).await.unwrap());
    }

    let bridge = start_bridge(settings, 0).await.unwrap();
    for _ in 0..100 {
        if bridge.status() == BridgeStatus::Connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(bridge.status(), BridgeStatus::Connected);

    // Direct TCP echo.
    let mut direct = TcpStream::connect(("127.0.0.1", echo_port)).await.unwrap();
    let mut direct_rtt = tcp_rtt(&mut direct, 200).await;
    let direct_mbps = tcp_throughput(direct, 32 * 1024 * 1024).await;

    // Through SOCKS5 bridge -> TCPR -> proxy -> echo.
    let mut tunneled = socks_connect(bridge.local_addr, echo_port).await;
    let mut tunneled_rtt = tcp_rtt(&mut tunneled, 200).await;
    let tunneled_mbps = tcp_throughput(tunneled, 32 * 1024 * 1024).await;

    // UDP echo RTT through the tunnel.
    let mut control = TcpStream::connect(bridge.local_addr).await.unwrap();
    control.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut g = [0u8; 2];
    control.read_exact(&mut g).await.unwrap();
    control
        .write_all(&[0x05, 0x03, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
        .await
        .unwrap();
    let mut reply = [0u8; 10];
    control.read_exact(&mut reply).await.unwrap();
    let relay = std::net::SocketAddr::from((
        [reply[4], reply[5], reply[6], reply[7]],
        u16::from_be_bytes([reply[8], reply[9]]),
    ));
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut packet = vec![0, 0, 0, 0x01, 127, 0, 0, 1];
    packet.extend_from_slice(&echo_udp_port.to_be_bytes());
    packet.extend_from_slice(&[0x42u8; 200]);
    let mut udp_rtt = Vec::new();
    let mut buf = [0u8; 2048];
    let mut udp_blocked = false;
    for _ in 0..100 {
        let start = Instant::now();
        if udp.send_to(&packet, relay).await.is_err() {
            udp_blocked = true;
            break;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        udp_rtt.push(start.elapsed());
    }

    println!("| Measurement (loopback, release build) | Result |");
    println!("|---|---|");
    println!(
        "| TCPR connect + Noise handshake + Hello + Ping/Pong (median of 20) | {:.2} ms |",
        percentile(&mut handshakes, 0.5).as_secs_f64() * 1000.0
    );
    println!(
        "| TCP echo RTT 256 B, direct (median / p95 of 200) | {:.3} ms / {:.3} ms |",
        percentile(&mut direct_rtt.clone(), 0.5).as_secs_f64() * 1000.0,
        percentile(&mut direct_rtt, 0.95).as_secs_f64() * 1000.0
    );
    println!(
        "| TCP echo RTT 256 B, through TCPR tunnel (median / p95 of 200) | {:.3} ms / {:.3} ms |",
        percentile(&mut tunneled_rtt.clone(), 0.5).as_secs_f64() * 1000.0,
        percentile(&mut tunneled_rtt, 0.95).as_secs_f64() * 1000.0
    );
    println!("| TCP echo throughput 32 MiB, direct | {direct_mbps:.1} MiB/s |");
    println!("| TCP echo throughput 32 MiB, through TCPR tunnel | {tunneled_mbps:.1} MiB/s |");
    if udp_blocked || udp_rtt.is_empty() {
        println!("| UDP echo RTT through TCPR tunnel | not measured (this environment forbids UDP sockets) |");
    } else {
        println!(
            "| UDP echo RTT 200 B, through TCPR tunnel (median / p95 of 100) | {:.3} ms / {:.3} ms |",
            percentile(&mut udp_rtt.clone(), 0.5).as_secs_f64() * 1000.0,
            percentile(&mut udp_rtt, 0.95).as_secs_f64() * 1000.0
        );
    }

    bridge.stop();
}
