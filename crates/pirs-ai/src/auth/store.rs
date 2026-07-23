//! Typed credential store: `~/.pirs/credentials.json`, keyed by **backend name**.
//!
//! Supersedes the provider-keyed string map in `~/.pirs/auth.json`
//! (`crates/pirs/src/auth.rs`). Holds either a static API key or an OAuth token
//! bundle (access + refresh + expiry + scopes), so subscription / OAuth logins
//! have a home alongside keys. See `docs/adr/0001-multi-provider-login-schemes.md`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// One stored credential for a backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Credential {
    /// Static bearer/API key.
    ApiKey { key: String },
    /// OAuth / subscription token bundle.
    Token(Token),
}

/// OAuth token bundle. `expires_at` is unix seconds; `None` means non-expiring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub access: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Defaults to "Bearer" when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
}

impl Token {
    /// True when the token has an expiry and it is at or before `now + skew`
    /// seconds. A token with no expiry never reports expired.
    pub fn is_expired(&self, skew_secs: u64) -> bool {
        match self.expires_at {
            None => false,
            Some(exp) => now_unix().saturating_add(skew_secs) >= exp,
        }
    }
}

impl Credential {
    /// The value to send as the bearer secret, for API keys or the token's
    /// access token.
    pub fn secret(&self) -> &str {
        match self {
            Credential::ApiKey { key } => key,
            Credential::Token(t) => &t.access,
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `~/.pirs/credentials.json`.
pub fn store_path() -> Option<PathBuf> {
    Some(home_dir()?.join(".pirs").join("credentials.json"))
}

/// Legacy `~/.pirs/auth.json` (provider-keyed string map) for migration.
pub fn legacy_auth_path() -> Option<PathBuf> {
    Some(home_dir()?.join(".pirs").join("auth.json"))
}

/// Typed credential store keyed by backend name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CredentialStore {
    creds: HashMap<String, Credential>,
}

impl CredentialStore {
    /// Load `~/.pirs/credentials.json`. Missing / unreadable / malformed file
    /// yields an empty store (never an error), matching the tolerant behavior of
    /// the legacy `auth::load`.
    pub fn load() -> Self {
        let Some(path) = store_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Load the store, lazily migrating the legacy `auth.json` the first time
    /// (when `credentials.json` does not yet exist). Idempotent afterwards.
    pub fn load_or_migrate() -> Self {
        let exists = store_path().map(|p| p.exists()).unwrap_or(false);
        if exists {
            return Self::load();
        }
        let mut store = Self::default();
        if store.migrate_legacy() > 0 {
            let _ = store.save();
        }
        store
    }

    pub fn get(&self, backend: &str) -> Option<&Credential> {
        self.creds.get(backend)
    }

    pub fn set(&mut self, backend: impl Into<String>, cred: Credential) {
        self.creds.insert(backend.into(), cred);
    }

    pub fn remove(&mut self, backend: &str) -> Option<Credential> {
        self.creds.remove(backend)
    }

    pub fn is_empty(&self) -> bool {
        self.creds.is_empty()
    }

    pub fn backends(&self) -> impl Iterator<Item = &str> {
        self.creds.keys().map(String::as_str)
    }

    /// Atomically write `~/.pirs/credentials.json` (mode 600), same discipline as
    /// the legacy `auth::set`.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = store_path().ok_or_else(|| anyhow::anyhow!("HOME not set"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        set_owner_only(&tmp)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Load, mutate via `f`, and save in one shot. Uses `load_or_migrate` so the
    /// first write also folds in any legacy `auth.json` keys instead of stranding
    /// them (the new file would otherwise suppress later migration).
    pub fn update(f: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let mut store = Self::load_or_migrate();
        f(&mut store);
        store.save()
    }

    /// Migrate the legacy provider-keyed `auth.json` into this store, keying each
    /// provider entry by the same name (built-in provider name == default backend
    /// name). Existing entries are **not** overwritten. Returns the number of
    /// credentials imported. Absent / malformed legacy file is a no-op.
    pub fn migrate_legacy(&mut self) -> usize {
        let Some(path) = legacy_auth_path() else {
            return 0;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return 0;
        };
        let Ok(legacy) = serde_json::from_str::<HashMap<String, String>>(&text) else {
            return 0;
        };
        let mut imported = 0;
        for (provider, key) in legacy {
            if key.is_empty() || self.creds.contains_key(&provider) {
                continue;
            }
            self.creds.insert(provider, Credential::ApiKey { key });
            imported += 1;
        }
        imported
    }
}

#[cfg(unix)]
fn set_owner_only(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o600);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &std::path::Path) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // credentials.json is HOME-scoped; serialize env mutation across tests.
    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn set_get_save_load_roundtrip() {
        let _g = LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());

        let mut store = CredentialStore::load();
        assert!(store.is_empty());
        store.set("openrouter", Credential::ApiKey { key: "sk-or".into() });
        store.set(
            "anthropic-sub",
            Credential::Token(Token {
                access: "at".into(),
                refresh: Some("rt".into()),
                expires_at: Some(now_unix() + 3600),
                scopes: vec!["chat".into()],
                token_type: None,
            }),
        );
        store.save().unwrap();

        let loaded = CredentialStore::load();
        assert_eq!(
            loaded.get("openrouter").map(|c| c.secret()),
            Some("sk-or")
        );
        assert_eq!(loaded.get("anthropic-sub").map(|c| c.secret()), Some("at"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(".pirs/credentials.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn token_expiry_with_skew() {
        let never = Token {
            access: "a".into(),
            refresh: None,
            expires_at: None,
            scopes: vec![],
            token_type: None,
        };
        assert!(!never.is_expired(60));

        let soon = Token {
            expires_at: Some(now_unix() + 30),
            ..never.clone()
        };
        assert!(soon.is_expired(60)); // inside the 60s skew window
        assert!(!soon.is_expired(5)); // outside a 5s window

        let past = Token {
            expires_at: Some(now_unix().saturating_sub(1)),
            ..never
        };
        assert!(past.is_expired(0));
    }

    #[test]
    fn first_write_migrates_legacy_instead_of_stranding() {
        let _g = LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::fs::create_dir_all(dir.path().join(".pirs")).unwrap();
        std::fs::write(
            dir.path().join(".pirs/auth.json"),
            r#"{"openrouter":"sk-legacy-or"}"#,
        )
        .unwrap();
        // The very first write (no credentials.json yet) must fold in the legacy
        // key, not create a fresh file that suppresses later migration.
        CredentialStore::update(|s| s.set("kimi", Credential::ApiKey { key: "sk-kimi".into() }))
            .unwrap();
        let loaded = CredentialStore::load();
        assert_eq!(loaded.get("kimi").map(|c| c.secret()), Some("sk-kimi"));
        assert_eq!(
            loaded.get("openrouter").map(|c| c.secret()),
            Some("sk-legacy-or")
        );
    }

    #[test]
    fn migrate_legacy_auth_json_without_clobbering() {
        let _g = LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::fs::create_dir_all(dir.path().join(".pirs")).unwrap();
        std::fs::write(
            dir.path().join(".pirs/auth.json"),
            r#"{"anthropic":"sk-ant","openai":"sk-oai","blank":""}"#,
        )
        .unwrap();

        let mut store = CredentialStore::default();
        // pre-existing entry must win over the legacy value.
        store.set("anthropic", Credential::ApiKey { key: "kept".into() });
        let n = store.migrate_legacy();

        assert_eq!(n, 1); // only openai imported; anthropic kept, blank skipped
        assert_eq!(store.get("anthropic").map(|c| c.secret()), Some("kept"));
        assert_eq!(store.get("openai").map(|c| c.secret()), Some("sk-oai"));
        assert!(store.get("blank").is_none());
    }
}
