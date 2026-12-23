# Installation

## For users (compiled application)

### Windows

1. Download `TauriCord-Setup-1.0.0.exe` from the release page.
2. Run it. If Microsoft WebView2 is missing (older Windows 10), the
   installer downloads and installs it once; Windows 11 and current
   Windows 10 already include it.
3. Launch **TauriCord**. Discord opens in its own window; log in
   with your normal Discord account on Discord's own page.
4. Optional: open **Proxy Settings** to route Discord through your
   own TCPR proxy server (see below).

The installer is not code-signed in the 1.0 release, so Windows
SmartScreen may warn on first run: choose *More info → Run anyway*
only if you obtained the file from the official release page and
its checksum matches.

### Linux

Download the `.deb` (Debian/Ubuntu) or AppImage from the release
page. The deb declares its dependencies (`libwebkit2gtk-4.1-0`,
`libgtk-3-0`); install with `sudo apt install ./TauriCord.deb`.

## Proxy server (VPS)

You need any small Linux VPS. A domain name is **not** required.

```bash
# 1. Copy the binary and example config to the server
scp tauricord-proxy config.example.toml user@your-server:/opt/tauricord/

# 2. On the server
cd /opt/tauricord
chmod +x tauricord-proxy
./tauricord-proxy --generate-secret        # copy the output
cp config.example.toml config.toml
nano config.toml                          # paste the secret, check the port

# 3. Open the port in your firewall (example: ufw)
sudo ufw allow 28443/tcp

# 4. Run it (use systemd for a permanent service, see below)
./tauricord-proxy --config config.toml
```

Then in TauriCord → **Proxy Settings**: enable the proxy, enter the
server IP (or domain), port `28443`, protocol **TCPR**, and the same
secret. Press **Test connection**, then **Save & apply**.

### systemd unit (recommended)

```ini
# /etc/systemd/system/tauricord-proxy.service
[Unit]
Description=TauriCord TCPR proxy server
After=network-online.target

[Service]
ExecStart=/opt/tauricord/tauricord-proxy --config /opt/tauricord/config.toml
Restart=on-failure
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now tauricord-proxy
sudo journalctl -u tauricord-proxy -f
```

## Building from source

Requirements: Rust (stable), plus platform WebView development
libraries for the desktop app.

```bash
git clone https://github.com/tauricord/tauricord
cd tauricord

# Portable networking stack + proxy server (any platform)
cargo build --release
cargo test --release

# Desktop app
cargo build --release -p tauricord-desktop
```

Linux desktop build dependencies (Debian/Ubuntu):

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev
```

Windows desktop builds use the MSVC toolchain and WebView2; the
GitHub Actions workflow (`.github/workflows/release.yml`) builds
and packages Windows and Linux artifacts automatically on tags.
