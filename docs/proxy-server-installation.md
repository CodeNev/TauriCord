# TauriCord Proxy Server — Installation Tutorial

This tutorial takes you from an empty VPS to a working TCPR proxy
that TauriCord can connect to, and shows how to share it with a
`tcpr://` link, exactly like sharing a Telegram proxy.

## What you need

- A VPS (any provider, 1 vCPU / 512 MB RAM is plenty) running
  Linux x86_64 — or a Windows machine if you prefer.
- The `tauricord-proxy` binary for your platform from the release
  page (`tauricord-proxy-linux-x86_64.tar.gz` or
  `tauricord-proxy-windows-x86_64.zip`).
- One open TCP port (default `28443`). **No domain name is
  required** — clients can connect to the server's IP address.

## Step 1 — Put the binary on the server

```bash
# From your computer:
scp tauricord-proxy-linux-x86_64.tar.gz user@YOUR_SERVER_IP:/tmp/

# On the server:
sudo mkdir -p /opt/tauricord
sudo tar -xzf /tmp/tauricord-proxy-linux-x86_64.tar.gz -C /opt/tauricord
sudo chmod +x /opt/tauricord/tauricord-proxy
/opt/tauricord/tauricord-proxy --version
```

Windows: unzip `tauricord-proxy-windows-x86_64.zip` anywhere, e.g.
`C:\TauriCord\`, and run the commands below in PowerShell from
that folder (use `.\tauricord-proxy.exe`).

## Step 2 — Generate a secret

```bash
/opt/tauricord/tauricord-proxy --generate-secret
```

Copy the output. This secret is the only credential: anyone who
knows it (or holds a `tcpr://` link containing it) can use your
proxy. Treat it like a password. There is **no default secret** —
the server refuses to start with the placeholder from the example
config.

## Step 3 — Create the configuration

```bash
cd /opt/tauricord
cp config.example.toml config.toml
nano config.toml
```

Minimal working `config.toml`:

```toml
[server]
host = "0.0.0.0"
port = 28443
max_clients = 64
max_streams_per_client = 512

[security]
secret = "PASTE_YOUR_GENERATED_SECRET_HERE"
allow_all_destinations = false
allow_udp_ip_destinations = true
udp_port_min = 1024
udp_port_max = 65535

[transport]
protocol = "TCPR"
encryption = true

[logging]
level = "info"
```

Notes:

- `allow_all_destinations = false` (default) means the proxy only
  forwards TCP to Discord-owned hostnames, so it cannot be abused
  as an open proxy even if the secret leaks. Only set it to `true`
  if you deliberately want a general-purpose proxy.
- `allow_udp_ip_destinations = true` is needed for Discord voice,
  whose media endpoints are addressed by IP.
- Encryption is always on; it cannot be disabled.

Protect the config file, it contains the secret:

```bash
chmod 600 /opt/tauricord/config.toml
```

## Step 4 — Open the firewall port

```bash
# ufw (Ubuntu/Debian)
sudo ufw allow 28443/tcp

# firewalld (Fedora/RHEL)
sudo firewall-cmd --permanent --add-port=28443/tcp
sudo firewall-cmd --reload
```

Also open the port in your VPS provider's cloud firewall /
security group if it has one. Windows: allow `tauricord-proxy.exe`
through Windows Defender Firewall when prompted, or add an inbound
rule for TCP 28443.

## Step 5 — Run it

Quick test in the foreground:

```bash
/opt/tauricord/tauricord-proxy --config /opt/tauricord/config.toml
```

You should see:

```
INFO tauricord-proxy listening (TCPR, encrypted) addr=0.0.0.0:28443
```

Stop it with Ctrl-C (graceful shutdown), then install it as a
service so it survives reboots:

```bash
sudo tee /etc/systemd/system/tauricord-proxy.service > /dev/null <<'EOF'
[Unit]
Description=TauriCord TCPR proxy server
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/opt/tauricord/tauricord-proxy --config /opt/tauricord/config.toml
Restart=on-failure
RestartSec=3
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ReadOnlyPaths=/opt/tauricord

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable --now tauricord-proxy
sudo systemctl status tauricord-proxy
sudo journalctl -u tauricord-proxy -f
```

The server logs a health line every minute (active clients, total
clients, rejected unauthenticated connections, TCP streams, UDP
datagrams). Secrets are never logged.

## Step 6 — Connect from TauriCord

1. Open TauriCord and go to the **proxy** channel.
2. Click **Add proxy**, enter a name, your server IP (or domain),
   port `28443`, and the secret. Click **Test** — you should see an
   authenticated round-trip time — then **Save proxy**.
3. The proxy appears in your saved list with its ping. **Tap it**
   and a panel opens, like Telegram: press **Connect to proxy**.
4. Discord reopens through the tunnel. The proxy row shows
   **Connected**, and the bottom-left status shows your proxy name.

Use **Ping all** to measure every saved proxy at once; the list
sorts fastest-first. **Disconnect** returns Discord to a direct
connection.

## Step 7 — Share with a tcpr:// link

In the proxy panel, **Copy link** produces a link like:

```text
tcpr://proxy?server=203.0.113.7&port=28443&secret=YOUR_SECRET&name=My%20VPS
```

Send it to someone you trust. In their TauriCord they paste it into
**Import proxy link**, tap the imported proxy, and press
**Connect to proxy**. Remember: the link contains the secret, so
anyone holding it can use your proxy until you change the secret
in `config.toml` and restart the service.

## Troubleshooting

| Symptom | Cause / fix |
|---|---|
| Server exits immediately: "security.secret is not set" | You left the placeholder secret in `config.toml`. Generate one (Step 2) and paste it. |
| Test fails with authentication error | Secret mismatch between TauriCord and `config.toml`, or the address/port points at a different service. |
| Test times out | Server not running, or port blocked. Check `systemctl status tauricord-proxy`, the OS firewall, and the cloud security group. |
| Discord text works, voice does not | UDP is blocked between the VPS and Discord, or `allow_udp_ip_destinations` is off / the UDP port range is too narrow. |
| Connection drops and reconnects | Normal on unstable networks if auto-reconnect is on; check `journalctl -u tauricord-proxy` for rejected connections or client-limit hits. |
| "destination not allowed by proxy policy" | The client tried a non-Discord host while `allow_all_destinations = false`. This is the secure default working as intended. |

## Updating

Replace the binary and restart the service; `config.toml` stays
valid across 1.0.0 builds:

```bash
sudo systemctl stop tauricord-proxy
sudo tar -xzf tauricord-proxy-linux-x86_64.tar.gz -C /opt/tauricord
sudo systemctl start tauricord-proxy
```
