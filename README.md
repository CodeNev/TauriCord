# TauriCord

**An ultra-lightweight, high-performance Discord desktop client with its own dedicated proxy protocol.**

TauriCord loads the **official Discord web application** in your operating system's native WebView (WebView2 on Windows, WebKitGTK on Linux) using Rust and [Tauri 2](https://tauri.app). No bundled Chromium, no recreated interface, no unofficial APIs — the Discord you get is Discord, with normal login, servers, channels, messaging, attachments, notifications, and settings.

Its second half is **TCPR (TauriCord Proxy Protocol)**: a dedicated, encrypted proxy you deploy on your own VPS and connect to directly from TauriCord — the same idea as a Telegram MTProto proxy, built for Discord traffic (HTTPS, secure WebSocket, and UDP voice media).

![TauriCord shell](docs/screenshots/tauricord-shell.png)
*The TauriCord shell — Discord-style rail, channel sidebar, and user panel, with a custom in-app titlebar. Discord is embedded inside the same window, below the titlebar — one client, no second window.*

## Why TauriCord

- **Lightweight.** A small Rust binary plus the system WebView instead of a full Electron/Chromium bundle.
- **Fast warm starts.** A persistent WebView profile reuses Discord's cached JavaScript, CSS, fonts, and images, respecting Discord's own cache headers and update mechanism.
- **Official experience preserved.** TauriCord never modifies Discord's code, injects scripts, collects passwords, or touches authentication tokens. Login happens on Discord's own page.
- **Your own proxy.** Run `tauricord-proxy` on any VPS (no domain required), enter its address and secret in Proxy Settings, and Discord traffic is multiplexed over one authenticated, encrypted TCPR tunnel. Discord's TLS stays end-to-end; the proxy only forwards encrypted bytes.
- **Secure by default.** The proxy server refuses placeholder secrets and, by default, only forwards to Discord-owned hostnames.

## Features

- Official Discord web app in a native window, session and cache persistent across launches
- One-window Discord-style client: Discord fills the window below a custom titlebar with a proxy button in the top corner (live status), client-settings button, and minimize/maximize/close; shell pages (proxy list, settings, network, performance) open in the same window; SVG icons only (no emoji), red crab **RT** logo
- Telegram-style proxy experience: saved proxy list with authenticated ping per proxy, tap a proxy to open its connect panel, **Ping all** with fastest-first sorting, add/edit/delete, and shareable `tcpr://proxy?server=…&port=…&secret=…` links with one-paste import
- Client settings are fully separate from Discord's own settings; embedded adjustable fonts (Inter, Vazirmatn, JetBrains Mono — no system font) with size control
- Standalone `tauricord-proxy` server: encrypted Noise-protocol transport, multiplexed TCP streams + UDP associations, concurrent clients, connection/stream limits, keepalive, health logging, graceful shutdown, TOML configuration
- DNS for Discord hostnames resolved on the proxy side
- Performance page with real local metrics (binary size, cache size, tunnel traffic)

## Technology

| Layer | Choice |
|---|---|
| Language | Rust |
| Desktop framework | Tauri 2 + native WebView (WebView2 / WebKitGTK) |
| Frontend | Plain HTML/CSS/JavaScript, no framework, no build step |
| Async networking | Tokio |
| Serialization | Serde (+ JSON settings, TOML server config) |
| Encryption | Noise protocol (`Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`) via the `snow` crate |
| Local storage | Atomic JSON settings file (no database needed) |

## Architecture

```
TauriCord shell (main window)
        |
Discord window (official web app, persistent WebView profile)
        |  socks5://127.0.0.1:21080   (only when proxy enabled)
Loopback SOCKS5 bridge  ->  TCPR session (Noise-encrypted, multiplexed)
        |
tauricord-proxy on your VPS  ->  Discord infrastructure (TCP/UDP)
```

The WebView cannot speak TCPR directly, so TauriCord runs a loopback-only SOCKS5 bridge and points the WebView's proxy setting at it. Every connection becomes a stream over the single TCPR session. Full details: [docs/architecture.md](docs/architecture.md) and [docs/tcpr-spec.md](docs/tcpr-spec.md).

## Installation (users)

### Windows

1. Download `TauriCord-Setup-1.0.0.exe` from the [Releases](https://github.com/tauricord/tauricord/releases) page and run it. WebView2 is preinstalled on Windows 11 and current Windows 10; the installer bootstraps it if missing.
2. Launch **TauriCord** and log in to Discord normally.

The 1.0 installer is not code-signed, so SmartScreen may warn on first run. Verify the SHA-256 checksum from the release page before choosing *More info → Run anyway*.

### Linux

Download the `.deb` or AppImage from Releases. The deb depends on `libwebkit2gtk-4.1-0` and `libgtk-3-0`:

```bash
sudo apt install ./TauriCord_1.0.0_amd64.deb
```

## Proxy server

Deploy on any small VPS. **A domain name is not required** — an IP address works.

```bash
scp tauricord-proxy config.example.toml user@your-server:/opt/tauricord/
ssh user@your-server
cd /opt/tauricord
chmod +x tauricord-proxy
./tauricord-proxy --generate-secret     # copy the output
cp config.example.toml config.toml
nano config.toml                       # paste the secret
sudo ufw allow 28443/tcp                # open the port
./tauricord-proxy --config config.toml
```

A systemd unit and hardening notes are in [docs/installation.md](docs/installation.md).

### Connect TauriCord to your proxy

Full step-by-step tutorial: [docs/proxy-server-installation.md](docs/proxy-server-installation.md).

In TauriCord, open the **proxy** channel, click **Add proxy**, and enter a name, your
server IP (or domain), port `28443`, protocol **TCPR**, and the secret from `config.toml`.
**Test** performs a real authenticated handshake and reports latency. Save it, then tap the
proxy in the list and press **Connect to proxy** in the panel — exactly like Telegram.
**Copy link** in the panel creates a shareable
`tcpr://proxy?server=…&port=…&secret=…` link that others can paste into
**Import proxy link**.

### Server configuration

```toml
[server]
host = "0.0.0.0"
port = 28443
max_clients = 64
max_streams_per_client = 512

[security]
secret = "CHANGE_THIS_SECRET"   # required; server refuses to start with this
allow_all_destinations = false  # default: Discord hostnames only
allow_udp_ip_destinations = true
udp_port_min = 1024
udp_port_max = 65535

[transport]
protocol = "TCPR"
encryption = true               # always on; cannot be disabled
```

See [`proxy/config.example.toml`](proxy/config.example.toml) for the annotated version.

## Building from source (developers)

```bash
git clone https://github.com/tauricord/tauricord
cd tauricord

# Portable stack + proxy server (any platform)
cargo build --release
cargo test --release

# Desktop app (needs platform WebView dev libraries)
cargo build --release -p tauricord-desktop
```

Linux desktop dependencies: `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev`. Windows builds use MSVC + WebView2. GitHub Actions builds Windows (NSIS installer + proxy exe) and Linux (deb/AppImage + proxy binary) on every version tag — see [`.github/workflows/release.yml`](.github/workflows/release.yml).

Repository layout:

```
crates/tauricord-core           settings + validation
crates/tauricord-storage        local settings persistence
crates/tauricord-protocol       TCPR framing
crates/tauricord-transport      Noise-encrypted multiplexed session
crates/tauricord-proxy-client   TCPR client + loopback SOCKS5 bridge
crates/tauricord-proxy-server   standalone tauricord-proxy binary
apps/desktop                    Tauri 2 app (src-tauri + src frontend)
proxy/                          example server configuration
docs/                           architecture, TCPR spec, installation, benchmarking
```

## Performance

TauriCord optimizes the environment around Discord — native WebView, persistent HTTP cache, one multiplexed tunnel, TCP_NODELAY, async I/O, fat-LTO release builds — and rejects optimizations that could break login, messaging, notifications, or updates. It does not claim offline operation.

Measured TCPR overhead (loopback, release build; methodology and full table in [docs/benchmarking.md](docs/benchmarking.md)):

| Measurement (loopback, release build) | Result |
|---|---|
| TCPR connect + Noise handshake + Hello + Ping/Pong (median of 20) | 0.49 ms |
| TCP echo RTT 256 B, direct (median / p95 of 200) | 0.023 ms / 0.053 ms |
| TCP echo RTT 256 B, through TCPR tunnel (median / p95 of 200) | 0.079 ms / 0.100 ms |
| TCP echo throughput 32 MiB, direct | 1849.5 MiB/s |
| TCP echo throughput 32 MiB, through TCPR tunnel | 132.8 MiB/s |
| UDP echo RTT through TCPR tunnel | not measured (this environment forbids UDP sockets) |

Desktop startup/RAM comparisons against the official Discord client must be measured on the target machine; TauriCord does not publish invented numbers. The in-app Performance page shows your binary size, cache size, and tunnel traffic.

## Security considerations

- TCPR authentication and encryption use the Noise protocol with a pre-shared key derived from your secret; ephemeral keys give forward secrecy. A wrong secret cannot complete the handshake.
- Discord TLS is end-to-end. The proxy sees destination hostnames and encrypted bytes — never message content, passwords, or tokens.
- The server defaults to a Discord-hostname allowlist so a leaked secret does not turn your VPS into an open proxy. `allow_all_destinations = true` disables that; use it deliberately.
- The client stores the proxy secret in its local settings file (owner-only permissions on Unix) and never logs it. OS-keychain storage is planned; until then, protect your user account as you would for any desktop client.
- A network observer can see that you connect to your proxy server, but not Discord content or the hostnames inside the tunnel. TCPR is not an anonymity network and does not obfuscate traffic shape.

## Known limitations

- **Voice/video:** UDP associations are implemented end-to-end and tested against echo servers, and Discord voice media is IP-addressed UDP, which the server policy allows. Call quality on a real network (especially under packet loss, where UDP-over-TCP inherits head-of-line blocking) has not been measured; treat voice as supported-by-design, verify on your network.
- **Proxy switching** recreates the Discord window (WebView proxies are fixed at creation). Login and cache persist, but an in-progress call or unsent message draft in the old window will be interrupted.
- **macOS** is not part of the 1.0 release (Tauri proxy support there needs macOS 14+ and an extra feature flag).
- **Unsigned Windows installer** in 1.0 (SmartScreen warning; verify checksums).
- The proxy secret is not yet stored in an OS keychain.

## Troubleshooting

- **Test connection fails with authentication error** — the secret in TauriCord does not match `config.toml`, or the address/port points at a non-TCPR service.
- **Test connection times out** — check the server is running (`journalctl -u tauricord-proxy`), the port is open in the VPS firewall/security group, and `host`/`port` in `config.toml` match what you entered.
- **Server refuses to start** — the secret is still the placeholder or under 16 characters. Generate one with `tauricord-proxy --generate-secret`.
- **Discord loads but voice does not connect** — ensure UDP is not blocked between the VPS and Discord, and that `allow_udp_ip_destinations` is enabled with a port range covering Discord's media ports.
- **Login loop or blank Discord window** — clear the WebView profile from Performance → *Clear cache & Discord session*, then log in again.
- **Bridge port already in use** — another app holds `127.0.0.1:21080`. Close it, or change `bridge_port` in the settings file shown on the Performance page.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Ground rules: never modify Discord, no custom cryptography, secure defaults, measured performance claims only.

## License

MIT — see [LICENSE](LICENSE).

TauriCord is an independent open-source project and is not affiliated with or endorsed by Discord Inc.
