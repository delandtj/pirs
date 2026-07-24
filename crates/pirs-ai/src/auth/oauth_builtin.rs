//! Built-in reference OAuth configs for subscription logins.
//!
//! Values are the public client identities of the vendor CLIs (OpenAI Codex,
//! Anthropic Claude Code). They are not secrets - PKCE clients are public by
//! design - but they are reverse-engineered and may change upstream; override
//! via a `[backends.auth]` block in `~/.pirs/config.toml` if they drift.
//! See `docs/adr/0001-multi-provider-login-schemes.md`.

use std::collections::HashMap;

use super::scheme::{OAuthConfig, OAuthFlow};

/// OpenAI (ChatGPT subscription, Codex-style). Loopback PKCE, then a
/// token-exchange that mints a standard `sk-` API key usable against
/// `api.openai.com/v1` - so the result drops straight into the openai backend.
pub fn openai() -> OAuthConfig {
    let mut extra = HashMap::new();
    extra.insert("id_token_add_organizations".into(), "true".into());
    extra.insert("codex_cli_simplified_flow".into(), "true".into());
    OAuthConfig {
        flow: OAuthFlow::Pkce,
        client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
        authorize_url: "https://auth.openai.com/oauth/authorize".into(),
        token_url: "https://auth.openai.com/oauth/token".into(),
        scopes: vec![
            "openid".into(),
            "profile".into(),
            "email".into(),
            "offline_access".into(),
        ],
        redirect_url: None,
        loopback_port: Some(1455),
        extra_params: extra,
        api_key_exchange: true,
    }
}

/// Anthropic (Claude subscription, Claude Code-style). Manual code-paste PKCE;
/// the access token is used directly as a bearer against the Anthropic API.
pub fn anthropic() -> OAuthConfig {
    OAuthConfig {
        flow: OAuthFlow::Manual,
        client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e".into(),
        authorize_url: "https://claude.ai/oauth/authorize".into(),
        token_url: "https://console.anthropic.com/v1/oauth/token".into(),
        scopes: vec![
            "org:create_api_key".into(),
            "user:profile".into(),
            "user:inference".into(),
        ],
        redirect_url: Some("https://platform.claude.com/oauth/code/callback".into()),
        loopback_port: None,
        extra_params: HashMap::new(),
        api_key_exchange: false,
    }
}

/// Reference OAuth config for a known provider name, if any.
pub fn builtin_oauth_config(provider: &str) -> Option<OAuthConfig> {
    match provider {
        "openai" => Some(openai()),
        "anthropic" => Some(anthropic()),
        _ => None,
    }
}

/// Providers that have a built-in OAuth reference config.
pub fn oauth_providers() -> &'static [&'static str] {
    &["openai", "anthropic"]
}
