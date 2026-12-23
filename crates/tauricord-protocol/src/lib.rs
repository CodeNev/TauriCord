//! TCPR — TauriCord Proxy Protocol, wire framing layer.
//!
//! TCPR carries many logical streams (TCP connections and UDP
//! associations) over one encrypted connection. This crate only
//! defines the plaintext frames that travel *inside* the encrypted
//! transport (see `tauricord-transport`, which uses the Noise
//! protocol). Discord's own TLS traffic is never decrypted,
//! inspected, or modified: TCP payloads are opaque bytes.
//!
//! Frame layout (all integers big-endian):
//!
//! ```text
//! byte 0      frame type
//! bytes 1..5  stream id (u32; 0 is reserved for session frames)
//! bytes 5..   type-specific payload
//! ```

use thiserror::Error;

/// Current TCPR protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Maximum plaintext bytes in one frame. The Noise transport message
/// limit is 65535 bytes including the 16-byte AEAD tag, so frames are
/// kept comfortably below that.
pub const MAX_FRAME_PLAINTEXT: usize = 60_000;

/// Stream id reserved for session-level frames (hello, ping, ...).
pub const SESSION_STREAM: u32 = 0;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("frame too short")]
    TooShort,
    #[error("unknown frame type {0}")]
    UnknownType(u8),
    #[error("frame payload truncated")]
    Truncated,
    #[error("invalid UTF-8 in frame")]
    InvalidUtf8,
    #[error("frame exceeds maximum size")]
    TooLarge,
}

/// One TCPR frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Client -> server, first frame after the handshake.
    Hello {
        version: u8,
        client: String,
    },
    /// Server -> client, accepts the session.
    HelloAck {
        version: u8,
        server: String,
    },
    /// Open a TCP stream to `host:port` (host may be a DNS name;
    /// resolution happens on the proxy server).
    OpenTcp {
        id: u32,
        host: String,
        port: u16,
    },
    /// The TCP stream connected successfully.
    TcpOpened {
        id: u32,
    },
    /// Opaque TCP payload.
    TcpData {
        id: u32,
        data: Vec<u8>,
    },
    /// Half-close / close a TCP stream.
    TcpClose {
        id: u32,
    },
    /// Start a UDP association on this stream id.
    UdpAssociate {
        id: u32,
    },
    /// One UDP datagram. Client->server carries the destination;
    /// server->client carries the source.
    UdpData {
        id: u32,
        host: String,
        port: u16,
        data: Vec<u8>,
    },
    /// End a UDP association.
    UdpClose {
        id: u32,
    },
    /// Keepalive / latency probe. `nonce` is echoed in `Pong`.
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    /// Stream-scoped or session-scoped error. Messages must never
    /// contain secrets.
    Error {
        id: u32,
        message: String,
    },
}

mod tag {
    pub const HELLO: u8 = 0x01;
    pub const HELLO_ACK: u8 = 0x02;
    pub const OPEN_TCP: u8 = 0x10;
    pub const TCP_OPENED: u8 = 0x11;
    pub const TCP_DATA: u8 = 0x12;
    pub const TCP_CLOSE: u8 = 0x13;
    pub const UDP_ASSOCIATE: u8 = 0x20;
    pub const UDP_DATA: u8 = 0x21;
    pub const UDP_CLOSE: u8 = 0x22;
    pub const PING: u8 = 0x30;
    pub const PONG: u8 = 0x31;
    pub const ERROR: u8 = 0x3f;
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(u16::MAX as usize) as u16;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&bytes[..len as usize]);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtocolError> {
        if self.pos + n > self.buf.len() {
            return Err(ProtocolError::Truncated);
        }
        let slice = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, ProtocolError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, ProtocolError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, ProtocolError> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<String, ProtocolError> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProtocolError::InvalidUtf8)
    }
    fn rest(&mut self) -> Vec<u8> {
        let data = self.buf[self.pos..].to_vec();
        self.pos = self.buf.len();
        data
    }
}

impl Frame {
    pub fn stream_id(&self) -> u32 {
        match self {
            Frame::Hello { .. }
            | Frame::HelloAck { .. }
            | Frame::Ping { .. }
            | Frame::Pong { .. } => SESSION_STREAM,
            Frame::OpenTcp { id, .. }
            | Frame::TcpOpened { id }
            | Frame::TcpData { id, .. }
            | Frame::TcpClose { id }
            | Frame::UdpAssociate { id }
            | Frame::UdpData { id, .. }
            | Frame::UdpClose { id }
            | Frame::Error { id, .. } => *id,
        }
    }

    /// Encode into `out` (cleared first). Returns an error if the
    /// frame would exceed [`MAX_FRAME_PLAINTEXT`]; callers must chunk
    /// large TCP payloads before framing.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
        out.clear();
        match self {
            Frame::Hello { version, client } => {
                out.push(tag::HELLO);
                out.extend_from_slice(&SESSION_STREAM.to_be_bytes());
                out.push(*version);
                put_str(out, client);
            }
            Frame::HelloAck { version, server } => {
                out.push(tag::HELLO_ACK);
                out.extend_from_slice(&SESSION_STREAM.to_be_bytes());
                out.push(*version);
                put_str(out, server);
            }
            Frame::OpenTcp { id, host, port } => {
                out.push(tag::OPEN_TCP);
                out.extend_from_slice(&id.to_be_bytes());
                put_str(out, host);
                out.extend_from_slice(&port.to_be_bytes());
            }
            Frame::TcpOpened { id } => {
                out.push(tag::TCP_OPENED);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Frame::TcpData { id, data } => {
                out.push(tag::TCP_DATA);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(data);
            }
            Frame::TcpClose { id } => {
                out.push(tag::TCP_CLOSE);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Frame::UdpAssociate { id } => {
                out.push(tag::UDP_ASSOCIATE);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Frame::UdpData {
                id,
                host,
                port,
                data,
            } => {
                out.push(tag::UDP_DATA);
                out.extend_from_slice(&id.to_be_bytes());
                put_str(out, host);
                out.extend_from_slice(&port.to_be_bytes());
                out.extend_from_slice(data);
            }
            Frame::UdpClose { id } => {
                out.push(tag::UDP_CLOSE);
                out.extend_from_slice(&id.to_be_bytes());
            }
            Frame::Ping { nonce } => {
                out.push(tag::PING);
                out.extend_from_slice(&SESSION_STREAM.to_be_bytes());
                out.extend_from_slice(&nonce.to_be_bytes());
            }
            Frame::Pong { nonce } => {
                out.push(tag::PONG);
                out.extend_from_slice(&SESSION_STREAM.to_be_bytes());
                out.extend_from_slice(&nonce.to_be_bytes());
            }
            Frame::Error { id, message } => {
                out.push(tag::ERROR);
                out.extend_from_slice(&id.to_be_bytes());
                put_str(out, message);
            }
        }
        if out.len() > MAX_FRAME_PLAINTEXT {
            return Err(ProtocolError::TooLarge);
        }
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<Frame, ProtocolError> {
        if buf.len() < 5 {
            return Err(ProtocolError::TooShort);
        }
        if buf.len() > MAX_FRAME_PLAINTEXT {
            return Err(ProtocolError::TooLarge);
        }
        let mut r = Reader { buf, pos: 0 };
        let kind = r.u8()?;
        let id = r.u32()?;
        let frame = match kind {
            tag::HELLO => Frame::Hello {
                version: r.u8()?,
                client: r.string()?,
            },
            tag::HELLO_ACK => Frame::HelloAck {
                version: r.u8()?,
                server: r.string()?,
            },
            tag::OPEN_TCP => {
                let host = r.string()?;
                let port = r.u16()?;
                Frame::OpenTcp { id, host, port }
            }
            tag::TCP_OPENED => Frame::TcpOpened { id },
            tag::TCP_DATA => Frame::TcpData { id, data: r.rest() },
            tag::TCP_CLOSE => Frame::TcpClose { id },
            tag::UDP_ASSOCIATE => Frame::UdpAssociate { id },
            tag::UDP_DATA => {
                let host = r.string()?;
                let port = r.u16()?;
                let data = r.rest();
                Frame::UdpData {
                    id,
                    host,
                    port,
                    data,
                }
            }
            tag::UDP_CLOSE => Frame::UdpClose { id },
            tag::PING => Frame::Ping { nonce: r.u64()? },
            tag::PONG => Frame::Pong { nonce: r.u64()? },
            tag::ERROR => Frame::Error {
                id,
                message: r.string()?,
            },
            other => return Err(ProtocolError::UnknownType(other)),
        };
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(frame: Frame) {
        let mut buf = Vec::new();
        frame.encode(&mut buf).unwrap();
        assert_eq!(Frame::decode(&buf).unwrap(), frame);
    }

    #[test]
    fn roundtrips_all_frame_types() {
        roundtrip(Frame::Hello {
            version: 1,
            client: "TauriCord/1.0.0".into(),
        });
        roundtrip(Frame::HelloAck {
            version: 1,
            server: "tauricord-proxy/1.0.0".into(),
        });
        roundtrip(Frame::OpenTcp {
            id: 7,
            host: "gateway.discord.gg".into(),
            port: 443,
        });
        roundtrip(Frame::TcpOpened { id: 7 });
        roundtrip(Frame::TcpData {
            id: 7,
            data: vec![0u8; 4096],
        });
        roundtrip(Frame::TcpClose { id: 7 });
        roundtrip(Frame::UdpAssociate { id: 9 });
        roundtrip(Frame::UdpData {
            id: 9,
            host: "1.2.3.4".into(),
            port: 50000,
            data: b"voice".to_vec(),
        });
        roundtrip(Frame::UdpClose { id: 9 });
        roundtrip(Frame::Ping { nonce: 42 });
        roundtrip(Frame::Pong { nonce: 42 });
        roundtrip(Frame::Error {
            id: 7,
            message: "connection refused".into(),
        });
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(Frame::decode(&[]), Err(ProtocolError::TooShort));
        assert_eq!(
            Frame::decode(&[0xff, 0, 0, 0, 1]),
            Err(ProtocolError::UnknownType(0xff))
        );
        // OpenTcp with a truncated host string.
        let mut buf = vec![tag::OPEN_TCP, 0, 0, 0, 1, 0, 10, b'a'];
        assert_eq!(Frame::decode(&buf), Err(ProtocolError::Truncated));
        buf.clear();
        let big = Frame::TcpData {
            id: 1,
            data: vec![0u8; MAX_FRAME_PLAINTEXT],
        };
        assert_eq!(big.encode(&mut buf), Err(ProtocolError::TooLarge));
    }
}
