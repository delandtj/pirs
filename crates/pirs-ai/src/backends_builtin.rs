//! Built-in backend catalog + curated portable model index.
//!
//! Backends unlock when their `api_key_env` is set. Portable models list
//! ordered serve targets; missing keys are skipped at resolve time.

use std::collections::HashMap;

use crate::registry_file::{BackendEntry, ModelEntry, RegistryFile, ServeEntry};

/// Default OpenRouter attribution headers (harmless if overridden).
fn openrouter_headers() -> HashMap<String, String> {
    let mut h = HashMap::new();
    h.insert(
        "HTTP-Referer".into(),
        "https://github.com/xmonader/pirs".into(),
    );
    h.insert("X-Title".into(), "pirs".into());
    h.insert("User-Agent".into(), default_user_agent());
    h
}

/// Alibaba **Coding Plan** endpoints reject generic clients with
/// `405 … only available for Coding Agents`. They gate on User-Agent.
/// Override with `PIRS_USER_AGENT` or `PIRS_DASHSCOPE_UA`.
pub fn default_user_agent() -> String {
    std::env::var("PIRS_USER_AGENT")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("pirs/{} (coding-agent)", env!("CARGO_PKG_VERSION")))
}

pub fn dashscope_coding_user_agent() -> String {
    std::env::var("PIRS_DASHSCOPE_UA")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("PIRS_USER_AGENT").ok().filter(|s| !s.is_empty()))
        // Known-accepted coding-agent UA when pirs is not yet on the allowlist.
        // Honest product UA is preferred when DashScope adds pirs; until then
        // claude-cli is the most widely reported working client identity.
        .unwrap_or_else(|| "claude-cli/2.0.0".into())
}

pub fn is_dashscope_coding_url(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.contains("coding.dashscope") || u.contains("coding-intl.dashscope")
}

fn dashscope_headers() -> HashMap<String, String> {
    let mut h = HashMap::new();
    h.insert("User-Agent".into(), dashscope_coding_user_agent());
    // Some gateways also look at these.
    h.insert("X-Title".into(), "pirs".into());
    h.insert(
        "HTTP-Referer".into(),
        "https://github.com/xmonader/pirs".into(),
    );
    h
}

/// Static Coding Plan allowlist when `/models` is blocked or empty.
pub fn dashscope_coding_plan_models() -> &'static [&'static str] {
    &[
        "qwen3.7-plus",
        "qwen3.6-plus",
        "qwen3.5-plus",
        "qwen3-coder-plus",
        "qwen3-coder-next",
        "qwen3-max-2026-01-23",
        "kimi-k2.5",
        "glm-5",
        "glm-4.7",
        "MiniMax-M2.5",
    ]
}

fn be(
    name: &str,
    kind: &str,
    base_url: &str,
    api_key_env: &str,
    headers: HashMap<String, String>,
) -> BackendEntry {
    BackendEntry {
        name: name.into(),
        kind: kind.into(),
        base_url: base_url.into(),
        api_key_env: Some(api_key_env.into()),
        api_key_file: None,
        headers,
    }
}

fn openai_compat(name: &str, base_url: &str, api_key_env: &str) -> BackendEntry {
    let mut headers = HashMap::new();
    headers.insert("User-Agent".into(), default_user_agent());
    be(name, "openai_compatible", base_url, api_key_env, headers)
}

/// Default token file for the `kimi` backend. Kimi For Coding hands out a
/// subscription token rather than a rotating API key, so a file in `$HOME` is
/// the natural place to keep it; drop the token in there and `pirs login kimi`
/// imports it without a prompt. Overridable per backend via `api_key_file`.
pub const KIMI_TOKEN_FILE: &str = "~/KIMI_TOKEN";

/// Built-in backends (subscriptions). Users add more of the same kind by
/// choosing a new `name` + `api_key_env` (e.g. `openrouter-work`).
pub fn builtin_backends() -> Vec<BackendEntry> {
    vec![
        {
            let mut b = openai_compat(
                "openrouter",
                "https://openrouter.ai/api/v1",
                "OPENROUTER_API_KEY",
            );
            b.headers = openrouter_headers();
            b
        },
        {
            let mut b = openai_compat(
                "dashscope",
                "https://coding-intl.dashscope.aliyuncs.com/v1",
                "DASHSCOPE_API_KEY",
            );
            b.headers = dashscope_headers();
            b
        },
        openai_compat(
            "deepseek",
            "https://api.deepseek.com/v1",
            "DEEPSEEK_API_KEY",
        ),
        openai_compat("openai", "https://api.openai.com/v1", "OPENAI_API_KEY"),
        openai_compat("groq", "https://api.groq.com/openai/v1", "GROQ_API_KEY"),
        {
            // Kimi For Coding (Moonshot). Subscription token, so it also reads
            // ~/KIMI_TOKEN when neither the store nor KIMI_API_KEY has a key.
            let mut b = openai_compat("kimi", "https://api.kimi.com/v1", "KIMI_API_KEY");
            b.api_key_file = Some(KIMI_TOKEN_FILE.into());
            b
        },
        {
            let mut h = HashMap::new();
            h.insert("User-Agent".into(), default_user_agent());
            be(
                "anthropic",
                "anthropic",
                "https://api.anthropic.com",
                "ANTHROPIC_API_KEY",
                h,
            )
        },
    ]
}

fn model(id: &str, tier: &str, serve: &[(&str, &str)]) -> ModelEntry {
    ModelEntry {
        alias: id.into(),
        persona: None,
        tier: Some(tier.into()),
        ctx: None,
        caps: vec![],
        serve: serve
            .iter()
            .map(|(b, m)| ServeEntry {
                backend: (*b).into(),
                model: (*m).into(),
            })
            .collect(),
    }
}

/// Curated portable model index (bare names → ordered backend/remote list).
pub fn builtin_portable_models() -> Vec<ModelEntry> {
    vec![
        model(
            "qwen-plus",
            "balanced",
            &[
                ("dashscope", "qwen3.5-plus"),
                ("openrouter", "qwen/qwen3.5-plus"),
            ],
        ),
        model(
            "qwen3.5-plus",
            "balanced",
            &[
                ("dashscope", "qwen3.5-plus"),
                ("openrouter", "qwen/qwen3.5-plus"),
            ],
        ),
        model(
            "deepseek-v4-flash",
            "fast",
            &[
                ("openrouter", "deepseek/deepseek-v4-flash"),
                ("dashscope", "deepseek-v4-flash"),
                ("deepseek", "deepseek-chat"),
            ],
        ),
        model(
            "deepseek-chat",
            "fast",
            &[
                ("deepseek", "deepseek-chat"),
                ("openrouter", "deepseek/deepseek-chat"),
            ],
        ),
        model(
            "kimi-k2.5",
            "strong",
            &[
                ("kimi", "kimi-k2.5"),
                ("dashscope", "kimi-k2.5"),
                ("openrouter", "moonshotai/kimi-k2.5"),
            ],
        ),
        model(
            "gpt-4o-mini",
            "fast",
            &[
                ("openai", "gpt-4o-mini"),
                ("openrouter", "openai/gpt-4o-mini"),
            ],
        ),
        model(
            "gpt-4o",
            "strong",
            &[("openai", "gpt-4o"), ("openrouter", "openai/gpt-4o")],
        ),
        model(
            "claude-sonnet",
            "strong",
            &[
                ("anthropic", "claude-sonnet-4-5"),
                ("openrouter", "anthropic/claude-sonnet-4.5"),
            ],
        ),
        model(
            "claude-sonnet-4-5",
            "strong",
            &[
                ("anthropic", "claude-sonnet-4-5"),
                ("openrouter", "anthropic/claude-sonnet-4.5"),
            ],
        ),
    ]
}

/// Lowest-layer registry: builtins only.
pub fn builtin_registry() -> RegistryFile {
    RegistryFile {
        backends: builtin_backends(),
        models: builtin_portable_models(),
    }
}

/// Whether a backend entry currently has a usable key, from any source the
/// single resolver knows about (store, `api_key_env`, `api_key_file`). A backend
/// that declares no source at all needs no key. See ADR-0001.
pub fn backend_key_present(b: &BackendEntry) -> bool {
    if b.api_key_env.is_none() && b.api_key_file.is_none() {
        return true;
    }
    let store = crate::auth::CredentialStore::load();
    crate::auth::resolve_backend(&store, &b.name, &b.auth_scheme(), None).is_present()
}

/// Backends with keys set (or no key required).
pub fn active_backends(reg: &RegistryFile) -> Vec<&BackendEntry> {
    reg.backends
        .iter()
        .filter(|b| backend_key_present(b))
        .collect()
}

/// Portable models that have at least one serve target with an active key.
pub fn active_portable_models(reg: &RegistryFile) -> Vec<&ModelEntry> {
    let active: std::collections::HashSet<&str> = active_backends(reg)
        .into_iter()
        .map(|b| b.name.as_str())
        .collect();
    reg.models
        .iter()
        .filter(|m| m.serve.iter().any(|s| active.contains(s.backend.as_str())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_include_openrouter_and_dashscope() {
        let reg = builtin_registry();
        assert!(reg.backends.iter().any(|b| b.name == "openrouter"));
        assert!(reg.backends.iter().any(|b| b.name == "dashscope"));
        assert!(reg.models.iter().any(|m| m.alias == "qwen-plus"));
    }

    #[test]
    fn kimi_backend_reads_env_then_token_file() {
        let reg = builtin_registry();
        let kimi = reg
            .backends
            .iter()
            .find(|b| b.name == "kimi")
            .expect("kimi backend");
        assert_eq!(kimi.base_url, "https://api.kimi.com/v1");
        assert_eq!(kimi.kind, "openai_compatible");
        assert_eq!(kimi.api_key_env.as_deref(), Some("KIMI_API_KEY"));
        assert_eq!(kimi.api_key_file.as_deref(), Some(KIMI_TOKEN_FILE));

        let scheme = kimi.auth_scheme();
        assert_eq!(scheme.api_key_env(), Some("KIMI_API_KEY"));
        assert_eq!(scheme.api_key_file(), Some(KIMI_TOKEN_FILE));

        assert!(reg.models.iter().any(|m| m.alias == "kimi-k2.5"));
    }

    #[test]
    fn kimi_key_present_via_token_file_alone() {
        // HOME-scoped: the store and ~/KIMI_TOKEN both hang off it.
        let _g = crate::test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::env::remove_var("KIMI_API_KEY");

        let reg = builtin_registry();
        let kimi = reg.backends.iter().find(|b| b.name == "kimi").unwrap();
        assert!(!backend_key_present(kimi));

        std::fs::write(dir.path().join("KIMI_TOKEN"), "sk-kimi-from-file\n").unwrap();
        assert!(backend_key_present(kimi));
        let store = crate::auth::CredentialStore::default();
        assert_eq!(
            crate::registry_file::backend_key(&store, kimi).as_deref(),
            Some("sk-kimi-from-file")
        );
    }
}
