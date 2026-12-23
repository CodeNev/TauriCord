# TauriCord Architecture

## Principle

Optimize the application infrastructure, never Discord itself.
TauriCord loads the official Discord web application
(`https://discord.com/app`) in the native system WebView and does
not modify Discord's JavaScript, bundles, authentication, or
behavior. There are no self-bot features, no unofficial APIs, and
no token handling: login happens on Discord's own page, exactly as
in a browser.

## Components

```
apps/desktop            Tauri 2 shell (Rust) + framework-free HTML/CSS/JS UI
crates/tauricord-core        Settings types and validation
crates/tauricord-storage     Atomic JSON settings persistence (0600 on Unix)
crates/tauricord-protocol    TCPR frame definitions
crates/tauricord-transport   Noise-encrypted multiplexed TCPR session
crates/tauricord-proxy-client TCPR client + loopback SOCKS5 bridge
crates/tauricord-proxy-server Standalone `tauricord-proxy` server
```

### Desktop shell

Two windows:

- **main** — native TauriCord UI (Discord launcher, Network, Proxy
  Settings, Performance, About). Plain HTML/CSS/JS, no framework,
  no build step; the only IPC is Tauri commands.
- **discord** — the official Discord web app in WebView2 (Windows)
  or WebKitGTK (Linux), with a persistent data directory
  (`<app-data>/webview`) so the login session and HTTP cache are
  reused across launches. This window receives **no Tauri
  capabilities**; remote Discord content cannot call Tauri APIs.

Proxy switching: a WebView's proxy is fixed at creation, so saving
new proxy settings restarts the local bridge and recreates the
Discord window. The persistent profile keeps the session and cache,
so no re-login is needed.

### Networking path

The WebView is pointed at a loopback SOCKS5 bridge
(`socks5://127.0.0.1:21080` by default, Tauri/wry `proxy_url`).
The bridge converts each SOCKS5 CONNECT / UDP ASSOCIATE into a
multiplexed stream over the single encrypted TCPR session to the
user's proxy server, which dials Discord with ordinary TCP/UDP.
Hostnames are forwarded unresolved; DNS happens on the proxy.

Covered traffic: HTTPS (API/CDN/media), secure WebSocket (gateway),
and UDP (voice/video media). See `docs/tcpr-spec.md`.

### Performance choices

- Native WebView instead of a bundled Chromium: the shell binary is
  a few MB and idle memory is dominated by the WebView itself.
- Persistent WebView profile: JavaScript/CSS/font/image caching is
  the browser engine's own HTTP cache, respecting Discord's cache
  headers and update mechanism. No custom cache that could break
  Discord updates, and no claim of offline operation.
- One multiplexed, encrypted connection instead of per-request
  proxy connections; TCP_NODELAY on tunnel and stream sockets;
  32 KiB frame chunking; asynchronous I/O throughout (Tokio).
- Release profile: `opt-level = 3`, fat LTO, one codegen unit,
  stripped symbols.
- No background services; the bridge and session manager are tasks
  inside the app process and stop with it.

### Security choices

- Noise `NNpsk0` handshake authenticated by the shared secret;
  forward secrecy per session; AEAD on every frame.
- Proxy server secure defaults: no placeholder secret, Discord
  hostname allowlist for TCP, bounded UDP policy, client/stream
  caps. See `docs/tcpr-spec.md`.
- The proxy secret is stored in the local settings JSON (owner-only
  permissions on Unix) and never logged. It is not yet in an OS
  keychain; that is the planned migration path (`keyring` crate)
  and is called out as a limitation in the README.
- Discord TLS is end-to-end; neither the bridge nor the proxy can
  read message content or credentials.

## Platform notes

- **Windows** is the primary target (WebView2, usually preinstalled
  on Windows 10/11; the NSIS installer bootstraps it if missing).
- **Linux** uses WebKitGTK 4.1; packages declare the dependency.
- **macOS** is architecturally compatible (WKWebView) but note
  Tauri's `proxy_url` on macOS requires the `macos-proxy` feature
  and macOS 14+; macOS builds are not part of the 1.0 release.
