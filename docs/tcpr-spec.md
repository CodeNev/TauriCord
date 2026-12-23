# TCPR — TauriCord Proxy Protocol Specification

Version 1. Implemented in `crates/tauricord-protocol` (framing) and
`crates/tauricord-transport` (encryption/session).

## Purpose

TCPR gives TauriCord users a dedicated Discord proxy experience,
similar in spirit to Telegram's MTProto proxies: deploy one small
server on a VPS, enter its address and secret in TauriCord, and
Discord traffic flows through it. Discord's infrastructure never
needs to understand TCPR; the proxy server speaks ordinary TCP/UDP
to Discord.

```
TauriCord (WebView) -> loopback SOCKS5 bridge -> TCPR session
    -> tauricord-proxy (VPS) -> Discord (HTTPS / WSS / UDP voice)
```

## Transport and cryptography

- One TCP connection per client session.
- Handshake and encryption: **Noise protocol**
  `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`, implemented by the
  reviewed `snow` crate. No custom cryptography.
- The pre-shared key is `SHA-256("TauriCord TCPR v1 pre-shared key\0"
  || secret)`, where `secret` is the user-configured proxy secret.
  Only a peer that knows the secret can complete the handshake;
  authentication is mutual.
- Ephemeral X25519 keys provide per-session forward secrecy.
- Every frame is AEAD-encrypted (ChaChaPoly). Tampering or a wrong
  secret terminates the session.
- Discord's TLS sessions run end-to-end inside TCPR streams. The
  proxy cannot decrypt, inspect, or modify Discord traffic; it sees
  destination hostnames (for TCP) and encrypted bytes.

## Wire format

Each Noise transport message is sent as `u32be length || message`.
The plaintext of each message is one TCPR frame:

```
byte 0      frame type
bytes 1..5  stream id (u32be; 0 = session)
bytes 5..   type-specific payload (strings are u16be length + UTF-8)
```

| Type | Name | Direction | Payload |
|---|---|---|---|
| 0x01 | Hello | client → server | version u8, client string |
| 0x02 | HelloAck | server → client | version u8, server string |
| 0x10 | OpenTcp | client → server | host string, port u16 |
| 0x11 | TcpOpened | server → client | — |
| 0x12 | TcpData | both | opaque bytes (chunked ≤ 32 KiB by senders) |
| 0x13 | TcpClose | both | — |
| 0x20 | UdpAssociate | client → server | — |
| 0x21 | UdpData | both | host string, port u16, datagram bytes |
| 0x22 | UdpClose | client → server | — |
| 0x30 | Ping | both | nonce u64 |
| 0x31 | Pong | both | nonce u64 |
| 0x3f | Error | server → client | message string (never contains secrets) |

Maximum frame plaintext is 60,000 bytes (Noise message limit is
65,535 including the AEAD tag).

## Session rules

1. Noise handshake (15 s timeout). Failure reveals nothing and the
   connection is dropped.
2. Client sends `Hello` with its protocol version. The server
   replies `HelloAck` or an `Error` and closes on version mismatch.
3. Client allocates stream ids (non-zero u32, monotonically
   increasing) for TCP connections and UDP associations. Streams
   are fully multiplexed over the one session; frames interleave at
   frame granularity.
4. `OpenTcp` hostnames are resolved **on the proxy server**, so DNS
   for Discord also leaves from the VPS.
5. Keepalive: the client sends `Ping` every 25 s; either side may
   ping. `Pong` echoes the nonce (also used for latency tests).
6. On session loss the client fails in-flight streams cleanly and,
   if auto-reconnect is enabled, reconnects with exponential
   backoff (1 s doubling, 30 s cap).

## Server policy (secure defaults)

- Refuses to start with a placeholder or < 16-character secret.
- TCP forwarding is restricted to Discord-owned hostnames
  (`*.discord.com`, `*.discord.gg`, `*.discord.media`,
  `*.discordapp.com`, `*.discordapp.net`, `*.discordcdn.com`)
  unless `allow_all_destinations = true` is set deliberately.
- UDP datagrams to IP-literal destinations are allowed inside a
  configurable port range (Discord voice media is IP-addressed);
  hostname UDP follows the same allowlist.
- Configurable caps: simultaneous clients, streams per client.
- Graceful shutdown on Ctrl-C/SIGINT with a bounded drain.

## Known limitations

- UDP is carried over the TCP session, so under heavy packet loss
  voice datagrams inherit TCP head-of-line blocking. This matches
  the behavior of TCP-based proxies generally; a future TCPR
  version may add a datagram transport. Voice compatibility must be
  verified against a real Discord call on the target network —
  the protocol support (UDP association end-to-end) is implemented
  and tested against echo servers, but no claim of measured call
  quality is made.
- No traffic obfuscation: a network observer can see that a client
  is connected to the proxy server (but not Discord content,
  hostnames inside the tunnel, or credentials).
