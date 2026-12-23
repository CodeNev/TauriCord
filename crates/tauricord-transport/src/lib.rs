//! Encrypted TCPR transport.
//!
//! One TCP connection between TauriCord and a TauriCord proxy server
//! carries every proxied stream, multiplexed by stream id. The
//! connection is encrypted and authenticated with the Noise protocol
//! pattern `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`:
//!
//! * The pre-shared key is derived from the user-configured proxy
//!   secret, so only a client that knows the secret can complete the
//!   handshake, and the client likewise authenticates the server.
//! * Ephemeral X25519 keys give forward secrecy per session.
//! * ChaChaPoly provides AEAD encryption for every frame.
//!
//! No custom cryptography is implemented here; the reviewed `snow`
//! crate provides the Noise implementation. Discord's TLS sessions
//! run end-to-end inside the tunnel and are never decrypted.
//!
//! Wire format: `u32be length || Noise transport message`, where the
//! plaintext of each message is one TCPR frame.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauricord_protocol::{Frame, ProtocolError};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const NOISE_PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
/// Noise messages are at most 65535 bytes on the wire.
const MAX_WIRE_MESSAGE: usize = 65_535;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("authentication failed (wrong secret or not a TCPR server)")]
    Authentication,
    #[error("handshake timed out")]
    Timeout,
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("session is closed")]
    Closed,
    #[error("noise error: {0}")]
    Noise(String),
}

impl From<snow::Error> for TransportError {
    fn from(e: snow::Error) -> Self {
        TransportError::Noise(e.to_string())
    }
}

/// Derive the 32-byte Noise pre-shared key from the user secret.
/// Domain-separated so the same secret used elsewhere does not
/// produce the same key.
pub fn derive_psk(secret: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"TauriCord TCPR v1 pre-shared key\0");
    hasher.update(secret.as_bytes());
    hasher.finalize().into()
}

#[derive(Default)]
pub struct SessionStats {
    pub bytes_sent: AtomicU64,
    pub bytes_received: AtomicU64,
    pub frames_sent: AtomicU64,
    pub frames_received: AtomicU64,
}

impl SessionStats {
    pub fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.bytes_sent.load(Ordering::Relaxed),
            self.bytes_received.load(Ordering::Relaxed),
            self.frames_sent.load(Ordering::Relaxed),
            self.frames_received.load(Ordering::Relaxed),
        )
    }
}

struct Inner {
    noise: Mutex<snow::TransportState>,
    stats: Arc<SessionStats>,
}

/// Cloneable sending half of a session. The write half lives only
/// in handles (not in the reader task), so dropping every handle
/// closes the connection and the peer sees a clean EOF.
#[derive(Clone)]
pub struct SessionHandle {
    inner: Arc<Inner>,
    writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
}

impl SessionHandle {
    pub fn stats(&self) -> Arc<SessionStats> {
        self.inner.stats.clone()
    }

    /// Encrypt and send one frame. Safe to call concurrently; frames
    /// from different streams interleave at frame granularity.
    pub async fn send(&self, frame: &Frame) -> Result<(), TransportError> {
        let mut plaintext = Vec::with_capacity(1024);
        frame.encode(&mut plaintext)?;
        let ciphertext = {
            let mut noise = self.inner.noise.lock().unwrap();
            let mut buf = vec![0u8; plaintext.len() + 16];
            let len = noise.write_message(&plaintext, &mut buf)?;
            buf.truncate(len);
            buf
        };
        let mut writer = self.writer.lock().await;
        writer
            .write_u32(ciphertext.len() as u32)
            .await
            .map_err(|_| TransportError::Closed)?;
        writer
            .write_all(&ciphertext)
            .await
            .map_err(|_| TransportError::Closed)?;
        writer.flush().await.map_err(|_| TransportError::Closed)?;
        self.inner
            .stats
            .bytes_sent
            .fetch_add(ciphertext.len() as u64, Ordering::Relaxed);
        self.inner.stats.frames_sent.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Send a TCP payload, chunking it into frames that fit the
    /// transport message limit.
    pub async fn send_tcp_data(&self, id: u32, data: &[u8]) -> Result<(), TransportError> {
        const CHUNK: usize = 32 * 1024;
        for chunk in data.chunks(CHUNK) {
            self.send(&Frame::TcpData {
                id,
                data: chunk.to_vec(),
            })
            .await?;
        }
        Ok(())
    }
}

/// An established TCPR session. Incoming frames arrive on the
/// receiver returned by [`Session::into_parts`].
pub struct Session {
    handle: SessionHandle,
    frames: mpsc::Receiver<Frame>,
}

impl Session {
    pub fn handle(&self) -> SessionHandle {
        self.handle.clone()
    }

    pub fn into_parts(self) -> (SessionHandle, mpsc::Receiver<Frame>) {
        (self.handle, self.frames)
    }

    /// Client side: run the Noise handshake as initiator.
    pub async fn connect(stream: TcpStream, secret: &str) -> Result<Session, TransportError> {
        let psk = derive_psk(secret);
        let mut handshake = snow::Builder::new(NOISE_PATTERN.parse().unwrap())
            .psk(0, &psk)
            .build_initiator()?;
        let (mut reader, mut writer) = stream.into_split();
        let transport = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            // -> psk, e
            let mut buf = vec![0u8; MAX_WIRE_MESSAGE];
            let len = handshake.write_message(&[], &mut buf)?;
            write_wire(&mut writer, &buf[..len]).await?;
            // <- e, ee
            let msg = read_wire(&mut reader).await?;
            handshake
                .read_message(&msg, &mut buf)
                .map_err(|_| TransportError::Authentication)?;
            if !handshake.is_handshake_finished() {
                return Err(TransportError::Authentication);
            }
            handshake
                .into_transport_mode()
                .map_err(TransportError::from)
        })
        .await
        .map_err(|_| TransportError::Timeout)??;
        Ok(Self::spawn(transport, reader, writer))
    }

    /// Server side: run the Noise handshake as responder. A client
    /// with the wrong secret fails here and learns nothing.
    pub async fn accept(stream: TcpStream, secret: &str) -> Result<Session, TransportError> {
        let psk = derive_psk(secret);
        let mut handshake = snow::Builder::new(NOISE_PATTERN.parse().unwrap())
            .psk(0, &psk)
            .build_responder()?;
        let (mut reader, mut writer) = stream.into_split();
        let transport = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let mut buf = vec![0u8; MAX_WIRE_MESSAGE];
            let msg = read_wire(&mut reader).await?;
            handshake
                .read_message(&msg, &mut buf)
                .map_err(|_| TransportError::Authentication)?;
            let len = handshake.write_message(&[], &mut buf)?;
            write_wire(&mut writer, &buf[..len]).await?;
            if !handshake.is_handshake_finished() {
                return Err(TransportError::Authentication);
            }
            handshake
                .into_transport_mode()
                .map_err(TransportError::from)
        })
        .await
        .map_err(|_| TransportError::Timeout)??;
        Ok(Self::spawn(transport, reader, writer))
    }

    fn spawn(
        transport: snow::TransportState,
        reader: OwnedReadHalf,
        writer: OwnedWriteHalf,
    ) -> Session {
        let stats = Arc::new(SessionStats::default());
        let inner = Arc::new(Inner {
            noise: Mutex::new(transport),
            stats: stats.clone(),
        });
        let writer = Arc::new(tokio::sync::Mutex::new(writer));
        let (tx, rx) = mpsc::channel::<Frame>(1024);
        let read_inner = inner.clone();
        tokio::spawn(async move {
            let mut reader = reader;
            loop {
                let msg = match read_wire(&mut reader).await {
                    Ok(m) => m,
                    Err(_) => break,
                };
                let plaintext = {
                    let mut noise = read_inner.noise.lock().unwrap();
                    let mut buf = vec![0u8; msg.len()];
                    match noise.read_message(&msg, &mut buf) {
                        Ok(len) => {
                            buf.truncate(len);
                            buf
                        }
                        Err(_) => break, // tampered or desynced: drop session
                    }
                };
                stats
                    .bytes_received
                    .fetch_add(msg.len() as u64, Ordering::Relaxed);
                stats.frames_received.fetch_add(1, Ordering::Relaxed);
                match Frame::decode(&plaintext) {
                    Ok(frame) => {
                        if tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            tracing::debug!("TCPR session reader finished");
        });
        Session {
            handle: SessionHandle { inner, writer },
            frames: rx,
        }
    }
}

async fn write_wire(writer: &mut OwnedWriteHalf, msg: &[u8]) -> Result<(), TransportError> {
    writer.write_u32(msg.len() as u32).await?;
    writer.write_all(msg).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_wire(reader: &mut OwnedReadHalf) -> Result<Vec<u8>, TransportError> {
    let len = reader.read_u32().await? as usize;
    if len == 0 || len > MAX_WIRE_MESSAGE {
        return Err(TransportError::Authentication);
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn handshake_and_frame_exchange() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let session = Session::accept(stream, "correct horse battery staple")
                .await
                .unwrap();
            let (handle, mut frames) = session.into_parts();
            let frame = frames.recv().await.unwrap();
            assert_eq!(frame, Frame::Ping { nonce: 7 });
            handle.send(&Frame::Pong { nonce: 7 }).await.unwrap();
            // Keep the session alive until the client goes away.
            while frames.recv().await.is_some() {}
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let session = Session::connect(stream, "correct horse battery staple")
            .await
            .unwrap();
        let (handle, mut frames) = session.into_parts();
        handle.send(&Frame::Ping { nonce: 7 }).await.unwrap();
        assert_eq!(frames.recv().await.unwrap(), Frame::Pong { nonce: 7 });
        drop(handle);
        drop(frames);
        let _ = server.await;
    }

    #[tokio::test]
    async fn wrong_secret_is_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            Session::accept(stream, "the real secret value").await
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let client = Session::connect(stream, "a wrong secret value").await;
        assert!(client.is_err(), "client with wrong secret must not connect");
        let server_result = server.await.unwrap();
        assert!(server_result.is_err(), "server must reject wrong secret");
    }
}
