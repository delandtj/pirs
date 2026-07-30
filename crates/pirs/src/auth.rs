//! Thin adapter over the shared credential subsystem in `pirs-ai`
//! (`~/.pirs/credentials.json`). Keyed by **backend/provider name**. Supersedes
//! the old provider-keyed `~/.pirs/auth.json`, which is migrated on first use.
//! See `docs/adr/0001-multi-provider-login-schemes.md`.

use pirs_ai::auth::{AuthScheme, Credential, CredentialStore};

/// Store a static API key for a backend (mode 600, atomic).
pub fn set(backend: &str, key: &str) -> anyhow::Result<()> {
    CredentialStore::update(|s| {
        s.set(
            backend,
            Credential::ApiKey {
                key: key.to_string(),
            },
        )
    })
}

/// Resolve a credential through the single resolver:
/// flag > stored credential for `backend` > `env_var` > the backend's token file.
pub fn resolve(flag: Option<&str>, backend: &str, env_var: &str) -> Option<String> {
    // Refresh an expired OAuth token for this backend before resolving (no-op
    // for API keys / non-OAuth backends).
    pirs_ai::auth::refresh_if_expired(backend);
    let store = CredentialStore::load_or_migrate();
    // Start from the registry entry (so a declared api_key_file counts), and
    // fall back to the caller's env var for backends we do not know.
    let scheme = backend_entry(backend)
        .map(|b| b.auth_scheme())
        .unwrap_or_else(|| AuthScheme::api_key_env_only(env_var));
    pirs_ai::auth::resolve_backend(&store, backend, &scheme, flag).secret
}

/// The registry entry for `backend` (builtins + `~/.pirs/config.toml`), if any.
fn backend_entry(backend: &str) -> Option<pirs_ai::BackendEntry> {
    let reg = pirs_ai::merge_registry(pirs_ai::builtin_registry(), pirs_ai::load_user_registry());
    reg.backends.into_iter().find(|b| b.name == backend)
}

/// `pirs login <backend>`: store a static key. When the backend declares token
/// files (e.g. `kimi` -> the pi agent store, then `~/KIMI_TOKEN`) and one of them
/// holds a token, import it instead of prompting. OAuth-scheme backends get their
/// flow via `pirs login oauth <provider>`.
pub fn login(backend: &str) -> anyhow::Result<()> {
    let entry = backend_entry(backend);
    let files = entry
        .as_ref()
        .map(|b| b.api_key_files.clone())
        .unwrap_or_default();
    if let Some((file, key)) = files
        .iter()
        .find_map(|f| pirs_ai::auth::read_key_source(f).map(|k| (f, k)))
    {
        set(backend, &key)?;
        println!("imported {backend} token from {file}");
        println!("stored in ~/.pirs/credentials.json (mode 600)");
        return Ok(());
    }
    if !files.is_empty() {
        eprintln!(
            "no token in {} - falling back to a prompt",
            files.join(" or ")
        );
    }
    let key = read_key_from_tty(backend)?;
    if key.trim().is_empty() {
        anyhow::bail!("empty key");
    }
    set(backend, key.trim())?;
    println!("stored {backend} key in ~/.pirs/credentials.json (mode 600)");
    Ok(())
}

/// `pirs login oauth <provider>`: run the browser/paste OAuth flow for a
/// provider with a built-in reference config and store the resulting credential
/// under that provider's backend name.
pub fn oauth_login(provider: &str) -> anyhow::Result<()> {
    let Some(cfg) = pirs_ai::auth::builtin_oauth_config(provider) else {
        anyhow::bail!(
            "no built-in OAuth config for {provider:?}; known: {}",
            pirs_ai::auth::oauth_providers().join(", ")
        );
    };
    eprintln!("Starting OAuth login for {provider}...");
    let cred = pirs_ai::auth::oauth::login(&cfg)?;
    CredentialStore::update(|s| s.set(provider, cred))?;
    println!("stored {provider} OAuth credential in ~/.pirs/credentials.json (mode 600)");
    Ok(())
}

fn read_key_from_tty(backend: &str) -> anyhow::Result<String> {
    eprint!("{backend} API key (input hidden after Enter): ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_roundtrip_via_resolve() {
        let _guard = crate::test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::env::remove_var("PIRS_UNSET_ENV");
        set("anthropic", "sk-test-123").unwrap();
        assert_eq!(
            resolve(None, "anthropic", "PIRS_UNSET_ENV").as_deref(),
            Some("sk-test-123")
        );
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
    fn resolve_order() {
        let _guard = crate::test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::env::remove_var("PIRS_TEST_KEY");
        set("openai", "stored").unwrap();
        // stored beats env
        assert_eq!(
            resolve(None, "openai", "PIRS_TEST_KEY").as_deref(),
            Some("stored")
        );
        std::env::set_var("PIRS_TEST_KEY", "env");
        assert_eq!(
            resolve(None, "openai", "PIRS_TEST_KEY").as_deref(),
            Some("stored")
        );
        // flag beats everything
        assert_eq!(
            resolve(Some("flag"), "openai", "PIRS_TEST_KEY").as_deref(),
            Some("flag")
        );
        std::env::remove_var("PIRS_TEST_KEY");
    }

    #[test]
    fn migrates_legacy_auth_json() {
        let _guard = crate::test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", dir.path());
        std::fs::create_dir_all(dir.path().join(".pirs")).unwrap();
        std::fs::write(
            dir.path().join(".pirs/auth.json"),
            r#"{"openrouter":"sk-legacy"}"#,
        )
        .unwrap();
        std::env::remove_var("PIRS_TEST_KEY");
        assert_eq!(
            resolve(None, "openrouter", "PIRS_TEST_KEY").as_deref(),
            Some("sk-legacy")
        );
    }
}
