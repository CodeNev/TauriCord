//! Local settings persistence.
//!
//! Settings (including the proxy secret) live in one JSON file in
//! the per-user application data directory. Writes are atomic
//! (write-temp-then-rename) and, on Unix, the file is created with
//! owner-only `0600` permissions. The secret is never logged.
//!
//! Note: this is not an OS keychain. The file relies on the user
//! account's own file protection, the same model used by many
//! desktop clients. See `docs/architecture.md` for the rationale
//! and the planned keychain migration path.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use tauricord_core::Settings;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("storage I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("settings file is corrupted: {0}")]
    Corrupt(String),
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load settings; a missing file yields defaults. A corrupted
    /// file is reported, never silently overwritten.
    pub fn load(&self) -> Result<Settings, StorageError> {
        match fs::read_to_string(&self.path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| StorageError::Corrupt(e.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    pub fn save(&self, settings: &Settings) -> Result<(), StorageError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(settings)
            .map_err(|e| StorageError::Corrupt(e.to_string()))?;
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut file = fs::File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("tauricord-storage-test-{}", std::process::id()));
        let store = SettingsStore::new(dir.join("settings.json"));
        assert!(!store.load().unwrap().proxy.enabled);
        let mut settings = Settings::default();
        settings.proxy.enabled = true;
        settings.proxy.address = "proxy.example.com".into();
        settings.proxy.secret = "a-long-enough-secret".into();
        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.proxy.enabled);
        assert_eq!(loaded.proxy.address, "proxy.example.com");
        let _ = fs::remove_dir_all(&dir);
    }
}
