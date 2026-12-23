//! Shared TauriCord types: settings, proxy list, and the
//! `tcpr://` proxy link format.
//!
//! Proxy links work like Telegram proxy links: one tap-ready URL
//! carries everything needed to connect.
//!
//! ```text
//! tcpr://proxy?server=proxy.example.com&port=28443&secret=SECRET&name=My%20Server
//! ```
//!
//! Anyone holding the link holds the secret, so links must be
//! shared only with people who are allowed to use the proxy.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DISCORD_URL: &str = "https://discord.com/app";
/// TauriCord dedicated TCPR port (proxy server + client default).
pub const DEFAULT_PROXY_PORT: u16 = 28443;
/// Local SOCKS5 bridge port used between the WebView and the TCPR
/// client. Bound to 127.0.0.1 only.
pub const DEFAULT_BRIDGE_PORT: u16 = 21080;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyProtocol {
    #[default]
    Tcpr,
}

/// One saved proxy server in the user's proxy list.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyEntry {
    pub id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    /// Never logged. Stored only in the local settings file.
    pub secret: String,
    pub protocol: ProxyProtocol,
    pub auto_reconnect: bool,
    /// Last measured authenticated round-trip, milliseconds.
    pub last_ping_ms: Option<u64>,
}

impl Default for ProxyEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            address: String::new(),
            port: DEFAULT_PROXY_PORT,
            secret: String::new(),
            protocol: ProxyProtocol::Tcpr,
            auto_reconnect: true,
            last_ping_ms: None,
        }
    }
}

impl ProxyEntry {
    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.address.clone()
        } else {
            self.name.clone()
        }
    }

    pub fn validate_for_connect(&self) -> Result<(), ValidationError> {
        let address = self.address.trim();
        if address.is_empty() {
            return Err(ValidationError::EmptyAddress);
        }
        if address
            .chars()
            .any(|c| c.is_whitespace() || "/\\@?#".contains(c))
        {
            return Err(ValidationError::InvalidAddress);
        }
        if self.port == 0 {
            return Err(ValidationError::InvalidPort);
        }
        if self.secret.is_empty() {
            return Err(ValidationError::EmptySecret);
        }
        if self.secret.chars().count() < 12 {
            return Err(ValidationError::SecretTooShort);
        }
        Ok(())
    }

    /// `host:port` suitable for `TcpStream::connect`, handling IPv6.
    pub fn endpoint(&self) -> String {
        let address = self.address.trim();
        if address.contains(':') && !address.starts_with('[') {
            format!("[{address}]:{}", self.port)
        } else {
            format!("{address}:{}", self.port)
        }
    }

    /// Serialize as a shareable `tcpr://proxy?...` link.
    pub fn to_link(&self) -> String {
        let mut link = format!(
            "tcpr://proxy?server={}&port={}&secret={}",
            percent_encode(self.address.trim()),
            self.port,
            percent_encode(&self.secret)
        );
        if !self.name.trim().is_empty() {
            link.push_str(&format!("&name={}", percent_encode(self.name.trim())));
        }
        link
    }

    /// Parse a `tcpr://proxy?...` link (also accepts the
    /// `https://tauricord.app/proxy?...` form for sharing in places
    /// that do not linkify custom schemes).
    pub fn from_link(link: &str) -> Result<ProxyEntry, ValidationError> {
        let link = link.trim();
        let query = link
            .strip_prefix("tcpr://proxy?")
            .or_else(|| link.strip_prefix("tcpr://proxy/?"))
            .or_else(|| link.strip_prefix("https://tauricord.app/proxy?"))
            .ok_or(ValidationError::InvalidLink)?;
        let mut entry = ProxyEntry::default();
        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let value = percent_decode(value);
            match key {
                "server" | "host" | "address" => entry.address = value,
                "port" => entry.port = value.parse().map_err(|_| ValidationError::InvalidLink)?,
                "secret" => entry.secret = value,
                "name" => entry.name = value,
                _ => {}
            }
        }
        entry.validate_for_connect()?;
        if entry.name.trim().is_empty() {
            entry.name = entry.address.clone();
        }
        Ok(entry)
    }
}

/// Legacy single-proxy settings (pre proxy-list). Kept so old
/// settings files migrate into the list instead of being lost.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProxySettings {
    pub enabled: bool,
    pub address: String,
    pub port: u16,
    pub secret: String,
    pub protocol: ProxyProtocol,
    pub auto_reconnect: bool,
}

impl ProxySettings {
    pub fn validate_for_connect(&self) -> Result<(), ValidationError> {
        self.to_entry().validate_for_connect()
    }
    pub fn endpoint(&self) -> String {
        self.to_entry().endpoint()
    }
    pub fn to_entry(&self) -> ProxyEntry {
        ProxyEntry {
            id: "legacy".into(),
            name: self.address.clone(),
            address: self.address.clone(),
            port: if self.port == 0 {
                DEFAULT_PROXY_PORT
            } else {
                self.port
            },
            secret: self.secret.clone(),
            protocol: self.protocol,
            auto_reconnect: self.auto_reconnect,
            last_ping_ms: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FontFamily {
    #[default]
    Inter,
    Vazirmatn,
    JetBrainsMono,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Saved proxy servers.
    pub proxies: Vec<ProxyEntry>,
    /// Id of the proxy currently selected for connection.
    pub active_proxy_id: Option<String>,
    /// Master switch: route Discord through the active proxy.
    pub proxy_enabled: bool,
    /// Legacy single proxy (migrated into `proxies` on load).
    pub proxy: ProxySettings,
    /// Local bridge port (127.0.0.1). 0 picks an ephemeral port.
    pub bridge_port: u16,
    /// Start Discord automatically when TauriCord launches.
    pub open_discord_on_start: bool,
    /// Client UI font (embedded in the app, not a system font).
    pub font_family: FontFamily,
    /// Client UI font size in px (12..=20).
    pub font_size: u8,
    /// Free client theme: "discord" | "midnight" | "amoled" | "light".
    pub client_theme: String,
    /// Discord webview zoom (0.5..=2.0).
    pub discord_zoom: f64,
    /// Keep the client window always on top.
    pub always_on_top: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            proxies: Vec::new(),
            active_proxy_id: None,
            proxy_enabled: false,
            proxy: ProxySettings::default(),
            bridge_port: DEFAULT_BRIDGE_PORT,
            open_discord_on_start: true,
            font_family: FontFamily::Inter,
            font_size: 15,
            client_theme: "discord".into(),
            discord_zoom: 1.0,
            always_on_top: false,
        }
    }
}

impl Settings {
    /// Migrate legacy settings and fill in missing ids. Idempotent.
    pub fn normalized(mut self) -> Self {
        if self.proxies.is_empty() && !self.proxy.address.trim().is_empty() {
            let mut entry = self.proxy.to_entry();
            entry.id = "proxy-1".into();
            self.active_proxy_id = Some(entry.id.clone());
            self.proxy_enabled = self.proxy.enabled;
            self.proxies.push(entry);
        }
        for (i, entry) in self.proxies.iter_mut().enumerate() {
            if entry.id.trim().is_empty() {
                entry.id = format!("proxy-{}", i + 1);
            }
            if entry.port == 0 {
                entry.port = DEFAULT_PROXY_PORT;
            }
        }
        if self.active_proxy_id.is_none() {
            self.active_proxy_id = self.proxies.first().map(|p| p.id.clone());
        }
        self.font_size = self.font_size.clamp(12, 20);
        self.discord_zoom = self.discord_zoom.clamp(0.5, 2.0);
        // Keep the legacy mirror in sync for downgrade safety.
        if let Some(active) = self.active_proxy() {
            self.proxy = ProxySettings {
                enabled: self.proxy_enabled,
                address: active.address.clone(),
                port: active.port,
                secret: active.secret.clone(),
                protocol: active.protocol,
                auto_reconnect: active.auto_reconnect,
            };
        }
        self
    }

    pub fn active_proxy(&self) -> Option<&ProxyEntry> {
        let id = self.active_proxy_id.as_deref()?;
        self.proxies.iter().find(|p| p.id == id)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("proxy address is empty")]
    EmptyAddress,
    #[error("proxy address contains invalid characters")]
    InvalidAddress,
    #[error("proxy port must be between 1 and 65535")]
    InvalidPort,
    #[error("proxy secret is empty")]
    EmptySecret,
    #[error("proxy secret must be at least 12 characters")]
    SecretTooShort,
    #[error("not a valid tcpr:// proxy link")]
    InvalidLink,
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(address: &str, secret: &str) -> ProxyEntry {
        ProxyEntry {
            id: "p1".into(),
            name: "My Server".into(),
            address: address.into(),
            secret: secret.into(),
            ..Default::default()
        }
    }

    #[test]
    fn validation() {
        assert!(entry("proxy.example.com", "a-long-enough-secret")
            .validate_for_connect()
            .is_ok());
        assert_eq!(
            entry("", "a-long-enough-secret").validate_for_connect(),
            Err(ValidationError::EmptyAddress)
        );
        assert_eq!(
            entry("https://proxy.example.com", "a-long-enough-secret").validate_for_connect(),
            Err(ValidationError::InvalidAddress)
        );
        assert_eq!(
            entry("proxy.example.com", "short").validate_for_connect(),
            Err(ValidationError::SecretTooShort)
        );
    }

    #[test]
    fn endpoints() {
        assert_eq!(
            entry("proxy.example.com", "x").endpoint(),
            "proxy.example.com:28443"
        );
        assert_eq!(entry("203.0.113.7", "x").endpoint(), "203.0.113.7:28443");
        assert_eq!(entry("2001:db8::1", "x").endpoint(), "[2001:db8::1]:28443");
    }

    #[test]
    fn proxy_link_roundtrip() {
        let original = entry("proxy.example.com", "s3cr3t value/with+special=chars");
        let link = original.to_link();
        assert!(link.starts_with("tcpr://proxy?server=proxy.example.com&port=28443&secret="));
        let parsed = ProxyEntry::from_link(&link).unwrap();
        assert_eq!(parsed.address, original.address);
        assert_eq!(parsed.port, original.port);
        assert_eq!(parsed.secret, original.secret);
        assert_eq!(parsed.name, "My Server");
        assert!(ProxyEntry::from_link("https://example.com/not-a-proxy").is_err());
        assert!(ProxyEntry::from_link("tcpr://proxy?server=x").is_err());
    }

    #[test]
    fn legacy_settings_migrate_to_list() {
        let mut settings = Settings::default();
        settings.proxy.enabled = true;
        settings.proxy.address = "203.0.113.7".into();
        settings.proxy.port = 28443;
        settings.proxy.secret = "a-long-enough-secret".into();
        let settings = settings.normalized();
        assert_eq!(settings.proxies.len(), 1);
        assert!(settings.proxy_enabled);
        assert_eq!(settings.active_proxy().unwrap().address, "203.0.113.7");
    }
}
