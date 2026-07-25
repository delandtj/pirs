//! Per-backend authentication scheme, declared under `[backends.auth]` in
//! `~/.pirs/config.toml`. Defaults to `ApiKey` so existing configs keep working.
//! See `docs/adr/0001-multi-provider-login-schemes.md`.

use serde::Deserialize;

/// How a backend authenticates. Serde-tagged on `scheme = "..."`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "scheme", rename_all = "snake_case")]
pub enum AuthScheme {
    /// Static API key. `api_key_env` names an env var that may hold it and
    /// `api_key_file` a file whose whole contents are the key (leading `~/` is
    /// expanded). The credential store is preferred over both when present.
    ApiKey {
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        api_key_file: Option<String>,
    },
    /// OAuth / subscription login (device-code or authorization-code + PKCE).
    /// Endpoints are per-backend so each provider can differ.
    #[serde(rename = "oauth")]
    OAuth(OAuthConfig),
    /// An opaque bearer already in hand (pasted), stored verbatim.
    HeaderToken,
}

impl Default for AuthScheme {
    fn default() -> Self {
        AuthScheme::ApiKey {
            api_key_env: None,
            api_key_file: None,
        }
    }
}

impl AuthScheme {
    /// An `ApiKey` scheme reading only the named env var.
    pub fn api_key_env_only(env: impl Into<String>) -> Self {
        AuthScheme::ApiKey {
            api_key_env: Some(env.into()),
            api_key_file: None,
        }
    }

    /// The env var this scheme reads a key from, if any.
    pub fn api_key_env(&self) -> Option<&str> {
        match self {
            AuthScheme::ApiKey { api_key_env, .. } => api_key_env.as_deref(),
            _ => None,
        }
    }

    /// The token file this scheme reads a key from, if any (`~/` unexpanded).
    pub fn api_key_file(&self) -> Option<&str> {
        match self {
            AuthScheme::ApiKey { api_key_file, .. } => api_key_file.as_deref(),
            _ => None,
        }
    }

    pub fn is_oauth(&self) -> bool {
        matches!(self, AuthScheme::OAuth(_))
    }

    /// Short label for status output (`pirs backends`, `/setup`).
    pub fn label(&self) -> &'static str {
        match self {
            AuthScheme::ApiKey { .. } => "api_key",
            AuthScheme::OAuth(_) => "oauth",
            AuthScheme::HeaderToken => "header_token",
        }
    }
}

/// OAuth flow kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthFlow {
    /// Device-authorization grant (poll the token endpoint).
    Device,
    /// Authorization-code + PKCE with a loopback (127.0.0.1) redirect that pirs
    /// captures via a one-shot local HTTP listener (OpenAI Codex style).
    Pkce,
    /// Authorization-code + PKCE where the provider redirects to a hosted page
    /// showing a `code#state` the user pastes back (Anthropic Claude Code style).
    Manual,
}

/// Per-backend OAuth configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OAuthConfig {
    #[serde(default = "default_flow")]
    pub flow: OAuthFlow,
    pub client_id: String,
    /// Authorization / device-authorization endpoint.
    pub authorize_url: String,
    /// Token endpoint (exchange + refresh).
    pub token_url: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Redirect URI. For `Pkce` this is the loopback URL pirs listens on
    /// (default `http://localhost:<loopback_port>/auth/callback`); for `Manual`
    /// it is the provider's hosted callback page.
    #[serde(default)]
    pub redirect_url: Option<String>,
    /// Loopback port for the `Pkce` flow (default 1455).
    #[serde(default)]
    pub loopback_port: Option<u16>,
    /// Extra query params appended to the authorize URL (provider-specific, e.g.
    /// `id_token_add_organizations=true`).
    #[serde(default)]
    pub extra_params: std::collections::HashMap<String, String>,
    /// When true, after the code exchange run a second token-exchange grant to
    /// mint a provider API key from the `id_token` (OpenAI). The minted key is
    /// stored as the credential; the OAuth refresh token is kept to re-mint it.
    #[serde(default)]
    pub api_key_exchange: bool,
}

fn default_flow() -> OAuthFlow {
    OAuthFlow::Device
}

/// Default loopback port for the `Pkce` flow (OpenAI Codex uses 1455).
pub const DEFAULT_LOOPBACK_PORT: u16 = 1455;

/// Expand a leading `~/` (or a bare `~`) against `$HOME`. Any other path is
/// returned as-is, so absolute and relative paths keep working.
pub fn expand_tilde(path: &str) -> std::path::PathBuf {
    let Some(rest) = path.strip_prefix('~') else {
        return std::path::PathBuf::from(path);
    };
    let Some(home) = std::env::var_os("HOME") else {
        return std::path::PathBuf::from(path);
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        std::path::PathBuf::from(home)
    } else {
        std::path::PathBuf::from(home).join(rest)
    }
}

/// Read a key out of a token file: the whole file, trimmed. Missing, unreadable
/// or blank files yield `None` (a token file is an optional source, never a
/// hard error).
pub fn read_key_file(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(expand_tilde(path)).ok()?;
    let key = text.trim();
    if key.is_empty() {
        None
    } else {
        Some(key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Wrap {
        #[serde(default)]
        auth: AuthScheme,
    }

    #[test]
    fn absent_auth_defaults_to_apikey() {
        let w: Wrap = toml::from_str("").unwrap();
        assert_eq!(w.auth, AuthScheme::default());
        assert_eq!(w.auth.api_key_env(), None);
        assert_eq!(w.auth.api_key_file(), None);
        assert_eq!(w.auth.label(), "api_key");
    }

    #[test]
    fn apikey_with_token_file() {
        let w: Wrap = toml::from_str(
            r#"
            [auth]
            scheme = "api_key"
            api_key_file = "~/KIMI_TOKEN"
            "#,
        )
        .unwrap();
        assert_eq!(w.auth.api_key_file(), Some("~/KIMI_TOKEN"));
    }

    #[test]
    fn read_key_file_trims_and_ignores_blank() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("TOKEN");
        std::fs::write(&good, "  sk-kimi-abc\n\n").unwrap();
        assert_eq!(
            read_key_file(good.to_str().unwrap()).as_deref(),
            Some("sk-kimi-abc")
        );

        let blank = dir.path().join("BLANK");
        std::fs::write(&blank, "\n \n").unwrap();
        assert_eq!(read_key_file(blank.to_str().unwrap()), None);

        assert_eq!(read_key_file(dir.path().join("nope").to_str().unwrap()), None);
    }

    #[test]
    fn expand_tilde_uses_home() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        assert_eq!(
            expand_tilde("~/KIMI_TOKEN"),
            std::path::PathBuf::from(&home).join("KIMI_TOKEN")
        );
        assert_eq!(expand_tilde("/abs/path"), std::path::PathBuf::from("/abs/path"));
    }

    #[test]
    fn apikey_with_env() {
        let w: Wrap = toml::from_str(
            r#"
            [auth]
            scheme = "api_key"
            api_key_env = "OPENROUTER_WORK_API_KEY"
            "#,
        )
        .unwrap();
        assert_eq!(w.auth.api_key_env(), Some("OPENROUTER_WORK_API_KEY"));
    }

    #[test]
    fn oauth_device_defaults() {
        let w: Wrap = toml::from_str(
            r#"
            [auth]
            scheme = "oauth"
            client_id = "cid"
            authorize_url = "https://example/device"
            token_url = "https://example/token"
            scopes = ["chat"]
            "#,
        )
        .unwrap();
        match w.auth {
            AuthScheme::OAuth(cfg) => {
                assert_eq!(cfg.flow, OAuthFlow::Device);
                assert_eq!(cfg.client_id, "cid");
                assert_eq!(cfg.scopes, vec!["chat".to_string()]);
            }
            _ => panic!("expected oauth"),
        }
    }
}
