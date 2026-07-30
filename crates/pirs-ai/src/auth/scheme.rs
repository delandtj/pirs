//! Per-backend authentication scheme, declared under `[backends.auth]` in
//! `~/.pirs/config.toml`. Defaults to `ApiKey` so existing configs keep working.
//! See `docs/adr/0001-multi-provider-login-schemes.md`.

use serde::Deserialize;

/// How a backend authenticates. Serde-tagged on `scheme = "..."`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "scheme", rename_all = "snake_case")]
pub enum AuthScheme {
    /// Static API key. `api_key_env` names an env var that may hold it;
    /// `api_key_files` lists files to try in order, each either a raw token file
    /// or `path#entry` selecting one entry out of a JSON credential store (see
    /// [`read_key_source`]). Accepts a bare string or `api_key_file = "..."` for
    /// a single source. The credential store is preferred over both when present.
    ApiKey {
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default, alias = "api_key_file", deserialize_with = "string_or_seq")]
        api_key_files: Vec<String>,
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
            api_key_files: Vec::new(),
        }
    }
}

/// Accept either `x = "one"` or `x = ["one", "two"]` for a list-of-paths field,
/// so a single token file needs no brackets in `config.toml`.
pub(crate) fn string_or_seq<'de, D>(de: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a path string or a list of path strings")
        }
        fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Self::Value, E> {
            Ok(vec![s.to_string()])
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(V)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(s) = seq.next_element::<String>()? {
                out.push(s);
            }
            Ok(out)
        }
    }
    de.deserialize_any(V)
}

impl AuthScheme {
    /// An `ApiKey` scheme reading only the named env var.
    pub fn api_key_env_only(env: impl Into<String>) -> Self {
        AuthScheme::ApiKey {
            api_key_env: Some(env.into()),
            api_key_files: Vec::new(),
        }
    }

    /// The env var this scheme reads a key from, if any.
    pub fn api_key_env(&self) -> Option<&str> {
        match self {
            AuthScheme::ApiKey { api_key_env, .. } => api_key_env.as_deref(),
            _ => None,
        }
    }

    /// Token file sources this scheme reads a key from, in order (`~/` unexpanded).
    pub fn api_key_files(&self) -> &[String] {
        match self {
            AuthScheme::ApiKey { api_key_files, .. } => api_key_files,
            _ => &[],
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

/// Split a source spec into `(path, entry)`. `path#entry` selects one entry from
/// a JSON credential store; a bare path is a raw token file. A `#` inside the
/// path itself is not supported (use a symlink).
pub fn split_source(spec: &str) -> (&str, Option<&str>) {
    match spec.rsplit_once('#') {
        Some((path, entry)) if !path.is_empty() && !entry.is_empty() => (path, Some(entry)),
        _ => (spec, None),
    }
}

/// Read a key from a token-file source.
///
/// - `path` -> the whole file, trimmed (a raw token file such as `~/KIMI_TOKEN`).
/// - `path#entry` -> that entry of a JSON credential store, accepting either a
///   bare string value (`{"kimi":"sk-..."}`, pirs' own legacy `auth.json`) or an
///   object carrying the secret under `key` / `api_key` / `token` /
///   `access_token` (`{"kimi-coding":{"type":"api_key","key":"sk-..."}}`, which
///   is what the pi agent writes to `~/.pi/agent/auth.json`).
///
/// Missing, unreadable, blank, malformed, or entry-not-found all yield `None`: a
/// token file is an optional source, never a hard error.
pub fn read_key_source(spec: &str) -> Option<String> {
    let (path, entry) = split_source(spec);
    let text = std::fs::read_to_string(expand_tilde(path)).ok()?;
    match entry {
        None => non_empty(text.trim()),
        Some(entry) => json_entry_key(&text, entry),
    }
}

fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Pull `entry`'s secret out of a JSON credential store.
fn json_entry_key(text: &str, entry: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    match value.get(entry)? {
        serde_json::Value::String(s) => non_empty(s.trim()),
        obj @ serde_json::Value::Object(_) => ["key", "api_key", "token", "access_token"]
            .into_iter()
            .find_map(|f| obj.get(f).and_then(|v| v.as_str()))
            .and_then(|s| non_empty(s.trim())),
        _ => None,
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
        assert!(w.auth.api_key_files().is_empty());
        assert_eq!(w.auth.label(), "api_key");
    }

    #[test]
    fn token_file_accepts_bare_string_or_list() {
        let one: Wrap = toml::from_str(
            r#"
            [auth]
            scheme = "api_key"
            api_key_file = "~/KIMI_TOKEN"
            "#,
        )
        .unwrap();
        assert_eq!(one.auth.api_key_files(), ["~/KIMI_TOKEN"]);

        let many: Wrap = toml::from_str(
            r#"
            [auth]
            scheme = "api_key"
            api_key_files = ["~/.pi/agent/auth.json#kimi-coding", "~/KIMI_TOKEN"]
            "#,
        )
        .unwrap();
        assert_eq!(
            many.auth.api_key_files(),
            ["~/.pi/agent/auth.json#kimi-coding", "~/KIMI_TOKEN"]
        );
    }

    #[test]
    fn split_source_separates_json_entry() {
        assert_eq!(split_source("~/KIMI_TOKEN"), ("~/KIMI_TOKEN", None));
        assert_eq!(
            split_source("~/.pi/agent/auth.json#kimi-coding"),
            ("~/.pi/agent/auth.json", Some("kimi-coding"))
        );
        // A trailing bare '#' is not an entry selector.
        assert_eq!(split_source("~/TOKEN#"), ("~/TOKEN#", None));
    }

    #[test]
    fn read_raw_token_file_trims_and_ignores_blank() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("TOKEN");
        std::fs::write(&good, "  sk-kimi-abc\n\n").unwrap();
        assert_eq!(
            read_key_source(good.to_str().unwrap()).as_deref(),
            Some("sk-kimi-abc")
        );

        let blank = dir.path().join("BLANK");
        std::fs::write(&blank, "\n \n").unwrap();
        assert_eq!(read_key_source(blank.to_str().unwrap()), None);

        assert_eq!(
            read_key_source(dir.path().join("nope").to_str().unwrap()),
            None
        );
    }

    #[test]
    fn read_json_credential_store_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        // The shape the pi agent writes.
        std::fs::write(
            &path,
            r#"{"kimi-coding":{"type":"api_key","key":"sk-kimi-from-pi"},
                "bare":"sk-bare","junk":{"nope":1},"num":7}"#,
        )
        .unwrap();
        let p = path.to_str().unwrap();

        assert_eq!(
            read_key_source(&format!("{p}#kimi-coding")).as_deref(),
            Some("sk-kimi-from-pi")
        );
        // A plain string value works too (pirs' own legacy auth.json shape).
        assert_eq!(
            read_key_source(&format!("{p}#bare")).as_deref(),
            Some("sk-bare")
        );
        // Absent entry, secret-less object, and non-string all fall through.
        assert_eq!(read_key_source(&format!("{p}#missing")), None);
        assert_eq!(read_key_source(&format!("{p}#junk")), None);
        assert_eq!(read_key_source(&format!("{p}#num")), None);

        // Selecting an entry out of a non-JSON file is a miss, not a panic.
        let raw = dir.path().join("RAW");
        std::fs::write(&raw, "sk-raw").unwrap();
        assert_eq!(
            read_key_source(&format!("{}#any", raw.to_str().unwrap())),
            None
        );
    }

    #[test]
    fn expand_tilde_uses_home() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        assert_eq!(
            expand_tilde("~/KIMI_TOKEN"),
            std::path::PathBuf::from(&home).join("KIMI_TOKEN")
        );
        assert_eq!(
            expand_tilde("/abs/path"),
            std::path::PathBuf::from("/abs/path")
        );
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
