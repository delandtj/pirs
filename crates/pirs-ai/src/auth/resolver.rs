//! The single credential resolver. Every call site that needs auth for a
//! **named backend** goes through here, so precedence is defined once:
//!
//! ```text
//! explicit flag / inline
//!   > stored credential for this backend (credentials.json)
//!     > env var named by the backend's auth scheme (api_key_env)
//!       > token files named by the backend's auth scheme (api_key_files, in order)
//! ```
//!
//! Token files sit last because they are standing defaults (e.g. `~/KIMI_TOKEN`,
//! or the pi agent's `~/.pi/agent/auth.json`, dropped in a home dir once), while
//! the env var is the per-invocation override a user reaches for to point one run
//! at a different account.
//!
//! Model-aware base/key *guessing* ([`crate::env_auth`]) stays the last-resort
//! path used only when no registry backend matches the request at all; it sits
//! below everything here. See `docs/adr/0001-multi-provider-login-schemes.md`.

use super::oauth;
use super::oauth_builtin::builtin_oauth_config;
use super::scheme::AuthScheme;
use super::store::{Credential, CredentialStore};

/// Where a resolved secret came from (for status output and debugging).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthSource {
    /// An explicit `--api-key` flag or inline value.
    Flag,
    /// The credential store (`~/.pirs/credentials.json`).
    Store,
    /// The env var named by the backend's `api_key_env`.
    BackendEnv,
    /// One of the token files named by the backend's `api_key_files`.
    TokenFile,
    /// Nothing usable was found.
    None,
}

/// A resolved credential for a backend: the secret to send plus its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMaterial {
    pub secret: Option<String>,
    pub source: AuthSource,
}

impl AuthMaterial {
    fn found(secret: String, source: AuthSource) -> Self {
        Self {
            secret: Some(secret),
            source,
        }
    }

    fn missing() -> Self {
        Self {
            secret: None,
            source: AuthSource::None,
        }
    }

    pub fn is_present(&self) -> bool {
        self.secret.is_some()
    }
}

/// Login/credential status for a backend (drives `pirs backends`, `/setup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialStatus {
    /// No stored credential and no env var set.
    LoggedOut,
    /// A usable API key is present (store or env).
    KeySet,
    /// A stored OAuth token that is not expired.
    TokenValid,
    /// A stored OAuth token past (or near) its expiry -> needs refresh/re-login.
    TokenExpired,
}

/// Skew applied to token-expiry checks: treat a token expiring within this many
/// seconds as already expired so a refresh happens before the request.
pub const EXPIRY_SKEW_SECS: u64 = 60;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

/// Resolve the credential for `backend`, given its declared `scheme`, an
/// optional explicit `flag`, and the loaded `store`. Precedence as documented
/// above.
pub fn resolve_backend(
    store: &CredentialStore,
    backend: &str,
    scheme: &AuthScheme,
    flag: Option<&str>,
) -> AuthMaterial {
    if let Some(f) = flag.filter(|s| !s.is_empty()) {
        return AuthMaterial::found(f.to_string(), AuthSource::Flag);
    }
    if let Some(cred) = store.get(backend) {
        let secret = cred.secret();
        if !secret.is_empty() {
            return AuthMaterial::found(secret.to_string(), AuthSource::Store);
        }
    }
    if let Some(env) = scheme.api_key_env() {
        if let Some(v) = non_empty_env(env) {
            return AuthMaterial::found(v, AuthSource::BackendEnv);
        }
    }
    for file in scheme.api_key_files() {
        if let Some(v) = super::scheme::read_key_source(file) {
            return AuthMaterial::found(v, AuthSource::TokenFile);
        }
    }
    AuthMaterial::missing()
}

/// If `backend`'s stored credential is an OAuth token that is expired (within
/// the skew) and refreshable, and the backend has a built-in OAuth config,
/// refresh it and persist the new token. Best-effort: any failure is ignored so
/// resolution falls back to the (stale) stored value or env. Blocking network
/// call; intended for startup-time resolution, not a hot loop.
pub fn refresh_if_expired(backend: &str) {
    let store = CredentialStore::load();
    let Some(Credential::Token(t)) = store.get(backend) else {
        return;
    };
    if !t.is_expired(EXPIRY_SKEW_SECS) {
        return;
    }
    let Some(refresh) = t.refresh.clone() else {
        return;
    };
    let Some(cfg) = builtin_oauth_config(backend) else {
        return;
    };
    if let Ok(fresh) = oauth::refresh(&cfg, &refresh) {
        let _ = CredentialStore::update(|s| s.set(backend, Credential::Token(fresh)));
    }
}

/// Compute the login status for a backend (no flag, no request context).
pub fn status(store: &CredentialStore, backend: &str, scheme: &AuthScheme) -> CredentialStatus {
    match store.get(backend) {
        Some(Credential::Token(t)) => {
            if t.is_expired(EXPIRY_SKEW_SECS) {
                CredentialStatus::TokenExpired
            } else {
                CredentialStatus::TokenValid
            }
        }
        Some(Credential::ApiKey { key }) if !key.is_empty() => CredentialStatus::KeySet,
        _ => {
            // No usable stored credential; fall back to the backend env var,
            // then its token file (same order as `resolve_backend`).
            let from_env = scheme.api_key_env().and_then(non_empty_env);
            let from_file = || {
                scheme
                    .api_key_files()
                    .iter()
                    .find_map(|f| super::scheme::read_key_source(f))
            };
            match from_env.or_else(from_file) {
                Some(_) => CredentialStatus::KeySet,
                None => CredentialStatus::LoggedOut,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::Token;

    fn apikey_scheme(env: &str) -> AuthScheme {
        AuthScheme::api_key_env_only(env)
    }

    #[test]
    fn flag_beats_store_and_env() {
        let _g = crate::test_env_guard();
        std::env::set_var("PIRS_RES_TEST", "from-env");
        let mut store = CredentialStore::default();
        store.set(
            "b",
            Credential::ApiKey {
                key: "from-store".into(),
            },
        );

        let m = resolve_backend(
            &store,
            "b",
            &apikey_scheme("PIRS_RES_TEST"),
            Some("from-flag"),
        );
        assert_eq!(m.secret.as_deref(), Some("from-flag"));
        assert_eq!(m.source, AuthSource::Flag);
        std::env::remove_var("PIRS_RES_TEST");
    }

    #[test]
    fn store_beats_env() {
        let _g = crate::test_env_guard();
        std::env::set_var("PIRS_RES_TEST", "from-env");
        let mut store = CredentialStore::default();
        store.set(
            "b",
            Credential::ApiKey {
                key: "from-store".into(),
            },
        );

        let m = resolve_backend(&store, "b", &apikey_scheme("PIRS_RES_TEST"), None);
        assert_eq!(m.secret.as_deref(), Some("from-store"));
        assert_eq!(m.source, AuthSource::Store);
        std::env::remove_var("PIRS_RES_TEST");
    }

    #[test]
    fn env_when_no_store_entry() {
        let _g = crate::test_env_guard();
        std::env::set_var("PIRS_RES_TEST", "from-env");
        let store = CredentialStore::default();

        let m = resolve_backend(&store, "b", &apikey_scheme("PIRS_RES_TEST"), None);
        assert_eq!(m.secret.as_deref(), Some("from-env"));
        assert_eq!(m.source, AuthSource::BackendEnv);
        std::env::remove_var("PIRS_RES_TEST");
    }

    #[test]
    fn empty_flag_and_empty_env_fall_through() {
        let _g = crate::test_env_guard();
        std::env::set_var("PIRS_RES_TEST", "");
        let store = CredentialStore::default();

        let m = resolve_backend(&store, "b", &apikey_scheme("PIRS_RES_TEST"), Some(""));
        assert!(!m.is_present());
        assert_eq!(m.source, AuthSource::None);
        std::env::remove_var("PIRS_RES_TEST");
    }

    #[test]
    fn token_file_is_last_resort_under_env() {
        let _g = crate::test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("KIMI_TOKEN");
        std::fs::write(&token, "sk-from-file\n").unwrap();
        let scheme = AuthScheme::ApiKey {
            api_key_env: Some("PIRS_RES_TEST".into()),
            api_key_files: vec![token.to_string_lossy().into_owned()],
        };

        // No env, no store -> the file is used.
        std::env::remove_var("PIRS_RES_TEST");
        let store = CredentialStore::default();
        let m = resolve_backend(&store, "kimi", &scheme, None);
        assert_eq!(m.secret.as_deref(), Some("sk-from-file"));
        assert_eq!(m.source, AuthSource::TokenFile);
        assert_eq!(status(&store, "kimi", &scheme), CredentialStatus::KeySet);

        // Env overrides the standing file.
        std::env::set_var("PIRS_RES_TEST", "from-env");
        let m = resolve_backend(&store, "kimi", &scheme, None);
        assert_eq!(m.secret.as_deref(), Some("from-env"));
        assert_eq!(m.source, AuthSource::BackendEnv);

        // Stored credential overrides both.
        let mut store = CredentialStore::default();
        store.set(
            "kimi",
            Credential::ApiKey {
                key: "from-store".into(),
            },
        );
        let m = resolve_backend(&store, "kimi", &scheme, None);
        assert_eq!(m.secret.as_deref(), Some("from-store"));
        assert_eq!(m.source, AuthSource::Store);
        std::env::remove_var("PIRS_RES_TEST");
    }

    #[test]
    fn missing_token_file_is_logged_out_not_an_error() {
        let _g = crate::test_env_guard();
        std::env::remove_var("PIRS_RES_TEST");
        let scheme = AuthScheme::ApiKey {
            api_key_env: Some("PIRS_RES_TEST".into()),
            api_key_files: vec!["/definitely/not/here/KIMI_TOKEN".into()],
        };
        let store = CredentialStore::default();
        assert!(!resolve_backend(&store, "kimi", &scheme, None).is_present());
        assert_eq!(status(&store, "kimi", &scheme), CredentialStatus::LoggedOut);
    }

    #[test]
    fn status_reflects_token_lifecycle() {
        let mut store = CredentialStore::default();
        let scheme = AuthScheme::default();

        assert_eq!(status(&store, "gone", &scheme), CredentialStatus::LoggedOut);

        store.set(
            "valid",
            Credential::Token(Token {
                access: "a".into(),
                refresh: Some("r".into()),
                expires_at: Some(u64::MAX),
                scopes: vec![],
                token_type: None,
            }),
        );
        assert_eq!(
            status(&store, "valid", &scheme),
            CredentialStatus::TokenValid
        );

        store.set(
            "old",
            Credential::Token(Token {
                access: "a".into(),
                refresh: Some("r".into()),
                expires_at: Some(1),
                scopes: vec![],
                token_type: None,
            }),
        );
        assert_eq!(
            status(&store, "old", &scheme),
            CredentialStatus::TokenExpired
        );
    }
}
