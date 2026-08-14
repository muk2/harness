//! A minimal on-disk secret store for provider API keys (design doc §8).
//!
//! Keys entered from a client (the TUI's provider screen) land here rather than in the
//! config TOML or the event log. This mirrors how opencode/openclaw keep an
//! `auth.json`: a `0600` file in the config dir. Encryption-at-rest (OS keyring / an
//! age-encrypted file) is the hardening follow-up tracked in the roadmap; the trait-ish
//! surface here (`get`/`set`) is what that upgrade slots behind without touching callers.

use crate::error::{CoreError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Default, Serialize, Deserialize)]
struct AuthFile {
    /// provider-id -> api key.
    #[serde(default)]
    providers: BTreeMap<String, String>,
}

/// Cheap-to-clone handle to the secret store.
pub struct SecretStore {
    /// `Some(path)` persists to disk; `None` is in-memory (tests).
    path: Option<PathBuf>,
    mem: Mutex<BTreeMap<String, String>>,
}

impl SecretStore {
    /// Open (loading if present) a persisted store at `path`.
    pub fn open(path: PathBuf) -> Self {
        let mem = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<AuthFile>(&text)
                .map(|a| a.providers)
                .unwrap_or_default(),
            Err(_) => BTreeMap::new(),
        };
        SecretStore {
            path: Some(path),
            mem: Mutex::new(mem),
        }
    }

    /// An in-memory store (no persistence) — used in tests.
    pub fn in_memory() -> Self {
        SecretStore {
            path: None,
            mem: Mutex::new(BTreeMap::new()),
        }
    }

    /// The stored key for a provider id, if any.
    pub fn get(&self, provider_id: &str) -> Option<String> {
        self.mem.lock().unwrap().get(provider_id).cloned()
    }

    /// Whether a key is stored for a provider id.
    pub fn has(&self, provider_id: &str) -> bool {
        self.mem.lock().unwrap().contains_key(provider_id)
    }

    /// Store (or replace) a provider's key and persist. Written `0600` on Unix.
    pub fn set(&self, provider_id: &str, key: &str) -> Result<()> {
        self.mem
            .lock()
            .unwrap()
            .insert(provider_id.to_string(), key.to_string());
        self.persist()
    }

    /// Remove a provider's key and persist.
    pub fn delete(&self, provider_id: &str) -> Result<()> {
        self.mem.lock().unwrap().remove(provider_id);
        self.persist()
    }

    fn persist(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let file = AuthFile {
            providers: self.mem.lock().unwrap().clone(),
        };
        let json = serde_json::to_string_pretty(&file)?;
        std::fs::write(path, json)
            .map_err(|e| CoreError::Config(format!("writing auth file: {e}")))?;
        // Lock the file down to the owner.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_roundtrip() {
        let s = SecretStore::in_memory();
        assert!(!s.has("anthropic"));
        s.set("anthropic", "sk-ant-123").unwrap();
        assert!(s.has("anthropic"));
        assert_eq!(s.get("anthropic").as_deref(), Some("sk-ant-123"));
        s.delete("anthropic").unwrap();
        assert!(!s.has("anthropic"));
    }

    #[test]
    fn persists_and_reloads_0600() {
        let dir = std::env::temp_dir().join(format!("harness-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        {
            let s = SecretStore::open(path.clone());
            s.set("openai", "sk-oai-xyz").unwrap();
        }
        // Reopen: value survives.
        let s2 = SecretStore::open(path.clone());
        assert_eq!(s2.get("openai").as_deref(), Some("sk-oai-xyz"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "auth file must be owner-only");
        }
    }
}
