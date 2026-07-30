//! Per-backend model catalog: fetch, cache, search, refresh.
//!
//! Cache lives under `~/.pirs/cache/catalogs/<backend>.json`.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context as _};
use serde::{Deserialize, Serialize};

use crate::registry_file::{BackendEntry, RegistryFile};
use crate::routing::BackendKind;

const DEFAULT_TTL_SECS: u64 = 86_400; // 24h

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFile {
    pub backend: String,
    /// Unix seconds when fetched.
    pub fetched_at: u64,
    pub ttl_secs: u64,
    pub models: Vec<CatalogModel>,
}

impl CatalogFile {
    pub fn is_stale(&self) -> bool {
        let now = now_secs();
        now.saturating_sub(self.fetched_at) > self.ttl_secs
    }

    pub fn age_secs(&self) -> u64 {
        now_secs().saturating_sub(self.fetched_at)
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn catalog_cache_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".pirs")
            .join("cache")
            .join("catalogs"),
    )
}

pub fn catalog_path(backend: &str) -> Option<PathBuf> {
    // Sanitize name for filesystem.
    let safe: String = backend
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(catalog_cache_dir()?.join(format!("{safe}.json")))
}

pub fn load_catalog(backend: &str) -> Option<CatalogFile> {
    let path = catalog_path(backend)?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_catalog(cat: &CatalogFile) -> anyhow::Result<PathBuf> {
    let path = catalog_path(&cat.backend).context("HOME unset; cannot write catalog cache")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cat)?;
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

pub fn ttl_secs() -> u64 {
    std::env::var("PIRS_CATALOG_TTL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_TTL_SECS)
}

/// Fetch models from a backend's catalog API (blocking HTTP).
pub fn fetch_catalog(backend: &BackendEntry) -> anyhow::Result<CatalogFile> {
    let kind = BackendKind::parse(&backend.kind)
        .ok_or_else(|| anyhow!("unknown backend kind {:?}", backend.kind))?;
    // Through the single resolver, so a stored credential or a token file works
    // here too, not just api_key_env. See ADR-0001.
    let api_key = crate::registry_file::backend_key(&crate::auth::CredentialStore::load(), backend);

    // One policy for every provider: the endpoint's own model list is the only
    // source of truth. No static allowlists -- if a provider reports nothing,
    // something is wrong (bad key, wrong base URL, gated User-Agent) and the
    // error says so rather than a stale const hiding it.
    let models = match kind {
        BackendKind::OpenaiCompatible => {
            fetch_openai_compatible_models(backend, api_key.as_deref())
        }
        BackendKind::Anthropic => fetch_anthropic_models(backend, api_key.as_deref()),
    }
    .with_context(|| format!("catalog {}", backend.name))?;
    if models.is_empty() {
        bail!(
            "catalog {}: {} reported no models -- check the key, base_url and any \
             required User-Agent",
            backend.name,
            backend.base_url
        );
    }

    Ok(CatalogFile {
        backend: backend.name.clone(),
        fetched_at: now_secs(),
        ttl_secs: ttl_secs(),
        models,
    })
}

fn fetch_openai_compatible_models(
    backend: &BackendEntry,
    api_key: Option<&str>,
) -> anyhow::Result<Vec<CatalogModel>> {
    use crate::backends_builtin::{
        dashscope_coding_user_agent, default_user_agent, is_dashscope_coding_url,
    };

    let base = backend.base_url.trim_end_matches('/');
    let url = format!("{base}/models");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        // Default UA for the HTTP client itself (reqwest overwrites if we only set on request
        // inconsistently); request-level headers still win for User-Agent.
        .user_agent(default_user_agent())
        .build()
        .context("http client")?;
    let mut req = client.get(&url);
    if let Some(key) = api_key {
        req = req.bearer_auth(key);
    }
    for (k, v) in &backend.headers {
        // Apply configured headers first; coding UA is forced last.
        if k.eq_ignore_ascii_case("user-agent") && is_dashscope_coding_url(&backend.base_url) {
            continue;
        }
        req = req.header(k, v);
    }
    // Coding Plan: force coding-agent User-Agent last (wins over client default).
    if is_dashscope_coding_url(&backend.base_url) {
        req = req.header("User-Agent", dashscope_coding_user_agent());
    } else if !backend
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("user-agent"))
    {
        req = req.header("User-Agent", default_user_agent());
    }
    let resp = req.send().with_context(|| format!("GET {url}"))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        // Surfaced as-is. A gated endpoint (the DashScope Coding Plan answers
        // 405/403 for non-agent clients) is a real problem to fix via the
        // backend's User-Agent, not something to paper over with a canned list.
        bail!(
            "HTTP {status}: {}",
            body.chars().take(160).collect::<String>()
        );
    }
    parse_openai_models_json(&body)
}

fn parse_openai_models_json(body: &str) -> anyhow::Result<Vec<CatalogModel>> {
    let v: serde_json::Value = serde_json::from_str(body).context("catalog JSON")?;
    let data = v
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| v.as_array())
        .ok_or_else(|| anyhow!("catalog JSON missing data[]"))?;
    let mut models = Vec::with_capacity(data.len());
    for item in data {
        let id = item
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = item
            .get("name")
            .or_else(|| item.get("display_name"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let ctx = item
            .get("context_length")
            .or_else(|| item.get("context_window"))
            .and_then(|x| x.as_u64())
            .or_else(|| {
                item.get("top_provider")
                    .and_then(|t| t.get("context_length"))
                    .and_then(|x| x.as_u64())
            });
        models.push(CatalogModel { id, name, ctx });
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// Fetch models from an Anthropic-protocol backend's `GET /v1/models`.
///
/// Anthropic publishes a real model list, and Anthropic-speaking third parties do
/// too (Kimi For Coding under `/coding` returns its ids with display names and
/// context windows), so ask rather than assume.
fn fetch_anthropic_models(
    backend: &BackendEntry,
    api_key: Option<&str>,
) -> anyhow::Result<Vec<CatalogModel>> {
    use crate::anthropic::{is_oauth_token, oauth_beta, oauth_user_agent, ANTHROPIC_VERSION};
    use crate::backends_builtin::default_user_agent;

    let base = backend.base_url.trim_end_matches('/');
    // `limit` is Anthropic's page size (max 1000); harmless to others.
    let url = format!("{base}/v1/models?limit=1000");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(default_user_agent())
        .build()
        .context("http client")?;
    let mut req = client
        .get(&url)
        .header("anthropic-version", ANTHROPIC_VERSION);
    let mut oauth_bearer = false;
    if let Some(key) = api_key {
        if is_oauth_token(key) {
            // Subscription OAuth: bearer + beta + Claude Code UA, no x-api-key
            // (mirrors AnthropicClient::stream).
            req = req
                .header("authorization", format!("Bearer {key}"))
                .header("anthropic-beta", oauth_beta())
                .header("user-agent", oauth_user_agent());
            oauth_bearer = true;
        } else {
            req = req.header("x-api-key", key);
        }
    }
    for (k, v) in &backend.headers {
        // An OAuth request needs its Claude Code UA kept; otherwise the backend's
        // own UA wins (Kimi For Coding gates on KimiCLI/*).
        if oauth_bearer && k.eq_ignore_ascii_case("user-agent") {
            continue;
        }
        req = req.header(k, v);
    }
    let resp = req.send().with_context(|| format!("GET {url}"))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        bail!(
            "HTTP {status}: {}",
            body.chars().take(160).collect::<String>()
        );
    }
    // Anthropic returns {"data":[{"id","display_name",...}]} -- the same shape the
    // OpenAI parser already reads.
    parse_openai_models_json(&body)
}

/// Refresh one backend by name; returns catalog + path written.
pub fn refresh_backend(reg: &RegistryFile, name: &str) -> anyhow::Result<(CatalogFile, PathBuf)> {
    let backend = reg
        .backends
        .iter()
        .find(|b| b.name == name)
        .ok_or_else(|| {
            anyhow!(
                "unknown backend {name:?}; known: {}",
                reg.backends
                    .iter()
                    .map(|b| b.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    if !crate::backend_key_present(backend) {
        let mut sources = vec![format!("pirs login {name}")];
        if let Some(env) = &backend.api_key_env {
            sources.push(format!("{env} (env or ~/.pirs/secrets.env)"));
        }
        sources.extend(backend.api_key_files.iter().cloned());
        bail!(
            "backend {name:?} has no credential; set one of: {}",
            sources.join(", ")
        );
    }
    let cat = fetch_catalog(backend)?;
    let path = save_catalog(&cat)?;
    Ok((cat, path))
}

/// Refresh all backends that currently have keys.
pub fn refresh_active(reg: &RegistryFile) -> Vec<(String, Result<CatalogFile, String>)> {
    let mut out = Vec::new();
    for b in &reg.backends {
        if !crate::backend_key_present(b) {
            continue;
        }
        match fetch_catalog(b).and_then(|c| {
            save_catalog(&c)?;
            Ok(c)
        }) {
            Ok(c) => out.push((b.name.clone(), Ok(c))),
            Err(e) => out.push((b.name.clone(), Err(e.to_string()))),
        }
    }
    out
}

/// Search cached catalogs (and optional live if missing) for a substring.
pub fn search_catalogs(reg: &RegistryFile, query: &str) -> Vec<(String, CatalogModel)> {
    let q = query.to_ascii_lowercase();
    let mut hits = Vec::new();
    for b in &reg.backends {
        let Some(cat) = load_catalog(&b.name) else {
            continue;
        };
        for m in cat.models {
            if m.id.to_ascii_lowercase().contains(&q)
                || m.name
                    .as_ref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
            {
                hits.push((b.name.clone(), m));
            }
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    hits
}

/// Load cache or empty; used by status printers.
pub fn catalog_status(backend: &str) -> Option<(usize, u64, bool)> {
    let cat = load_catalog(backend)?;
    Some((cat.models.len(), cat.age_secs(), cat.is_stale()))
}

/// Ensure cache dir exists (tests / setup).
pub fn ensure_cache_dir() -> anyhow::Result<PathBuf> {
    let dir = catalog_cache_dir().context("HOME unset")?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_openai_style_catalog() {
        let body = r#"{"data":[{"id":"a/b","name":"AB","context_length":100},{"id":"c"}]}"#;
        let m = parse_openai_models_json(body).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].id, "a/b");
        assert_eq!(m[0].ctx, Some(100));
    }
}
