//! OAuth login engine: authorization-code + PKCE, in both a loopback-capture
//! variant (OpenAI Codex) and a paste-the-code variant (Anthropic Claude Code),
//! plus refresh and the OpenAI api-key token-exchange stage.
//!
//! Synchronous by design (blocking reqwest + a one-shot TCP listener + stdin) so
//! it slots into the sync `pirs login` path. See
//! `docs/adr/0001-multi-provider-login-schemes.md`.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context};
use base64::Engine as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::scheme::{OAuthConfig, OAuthFlow, DEFAULT_LOOPBACK_PORT};
use super::store::{Credential, Token};

/// PKCE verifier + S256 challenge pair.
#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    /// Generate a fresh high-entropy verifier and its S256 challenge.
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).expect("OS RNG");
        let verifier = b64url(&raw);
        Self::from_verifier(verifier)
    }

    fn from_verifier(verifier: String) -> Self {
        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = b64url(&digest);
        Self {
            verifier,
            challenge,
        }
    }
}

/// base64url without padding (RFC 7636).
fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Loopback redirect URI for the `Pkce` flow.
fn loopback_redirect(cfg: &OAuthConfig) -> String {
    if let Some(r) = &cfg.redirect_url {
        return r.clone();
    }
    let port = cfg.loopback_port.unwrap_or(DEFAULT_LOOPBACK_PORT);
    format!("http://localhost:{port}/auth/callback")
}

/// The redirect URI sent in authorize + token requests (must match between them).
fn redirect_uri(cfg: &OAuthConfig) -> String {
    match cfg.flow {
        OAuthFlow::Pkce => loopback_redirect(cfg),
        _ => cfg
            .redirect_url
            .clone()
            .unwrap_or_else(|| loopback_redirect(cfg)),
    }
}

/// Build the authorize URL with PKCE challenge, state, scopes, and extra params.
pub fn authorize_url(cfg: &OAuthConfig, pkce: &Pkce, state: &str) -> String {
    let mut pairs: Vec<(String, String)> = vec![
        ("response_type".into(), "code".into()),
        ("client_id".into(), cfg.client_id.clone()),
        ("redirect_uri".into(), redirect_uri(cfg)),
        ("scope".into(), cfg.scopes.join(" ")),
        ("code_challenge".into(), pkce.challenge.clone()),
        ("code_challenge_method".into(), "S256".into()),
        ("state".into(), state.to_string()),
    ];
    for (k, v) in &cfg.extra_params {
        pairs.push((k.clone(), v.clone()));
    }
    let query = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{}", cfg.authorize_url, query)
}

/// Minimal percent-encoding for query values (RFC 3986 unreserved kept as-is).
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Raw token-endpoint response.
#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    token_type: Option<String>,
}

impl TokenResponse {
    fn into_token(self, scopes: Vec<String>) -> (Token, Option<String>) {
        let expires_at = self.expires_in.map(|s| now_unix().saturating_add(s));
        let id_token = self.id_token.clone();
        (
            Token {
                access: self.access_token,
                refresh: self.refresh_token,
                expires_at,
                scopes,
                token_type: self.token_type,
            },
            id_token,
        )
    }
}

fn http() -> anyhow::Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build http client")
}

fn post_token(cfg: &OAuthConfig, body: serde_json::Value) -> anyhow::Result<TokenResponse> {
    let resp = http()?
        .post(&cfg.token_url)
        .json(&body)
        .send()
        .context("token endpoint request")?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("token endpoint {}: {}", status, text.trim()));
    }
    serde_json::from_str(&text).with_context(|| format!("parse token response: {text}"))
}

/// Exchange an authorization code for tokens. `state` is included when present
/// (some providers verify it at the token step).
fn exchange_code(
    cfg: &OAuthConfig,
    code: &str,
    state: Option<&str>,
    pkce: &Pkce,
) -> anyhow::Result<(Token, Option<String>)> {
    let mut body = serde_json::json!({
        "grant_type": "authorization_code",
        "code": code,
        "client_id": cfg.client_id,
        "redirect_uri": redirect_uri(cfg),
        "code_verifier": pkce.verifier,
    });
    if let Some(s) = state {
        body["state"] = serde_json::Value::String(s.to_string());
    }
    Ok(post_token(cfg, body)?.into_token(cfg.scopes.clone()))
}

/// Refresh an OAuth token. Returns the new token (carrying over the refresh
/// token if the provider omits it from the response).
pub fn refresh(cfg: &OAuthConfig, refresh_token: &str) -> anyhow::Result<Token> {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": cfg.client_id,
    });
    let (mut token, _) = post_token(cfg, body)?.into_token(cfg.scopes.clone());
    if token.refresh.is_none() {
        token.refresh = Some(refresh_token.to_string());
    }
    Ok(token)
}

/// OpenAI stage 2: exchange the `id_token` for a provider API key.
fn exchange_api_key(cfg: &OAuthConfig, id_token: &str) -> anyhow::Result<String> {
    let body = serde_json::json!({
        "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
        "client_id": cfg.client_id,
        "requested_token": "openai-api-key",
        "subject_token": id_token,
        "subject_token_type": "urn:ietf:params:oauth:token-type:id_token",
    });
    Ok(post_token(cfg, body)?.access_token)
}

/// Run the full login flow for `cfg` and return the credential to store.
///
/// - `Pkce`: open the browser, capture the loopback redirect, exchange the code.
/// - `Manual`: print the URL, read a pasted `code#state`, exchange it.
/// - `api_key_exchange`: additionally mint an API key and store *that* (keeping
///   the OAuth refresh token so it can be re-minted).
pub fn login(cfg: &OAuthConfig) -> anyhow::Result<Credential> {
    let pkce = Pkce::generate();
    let state = {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).expect("OS RNG");
        b64url(&raw)
    };
    let url = authorize_url(cfg, &pkce, &state);

    let (token, id_token) = match cfg.flow {
        OAuthFlow::Pkce => {
            let (code, got_state) = loopback_capture(cfg, &url)?;
            if got_state != state {
                return Err(anyhow!("state mismatch (possible CSRF); aborting"));
            }
            exchange_code(cfg, &code, Some(&state), &pkce)?
        }
        OAuthFlow::Manual => {
            let (code, got_state) = manual_capture(&url)?;
            // Manual paste may or may not carry state; verify only if present.
            if let Some(gs) = &got_state {
                if gs != &state {
                    return Err(anyhow!("state mismatch (possible CSRF); aborting"));
                }
            }
            exchange_code(cfg, &code, got_state.as_deref().or(Some(&state)), &pkce)?
        }
        OAuthFlow::Device => {
            return Err(anyhow!("device flow not implemented yet"));
        }
    };

    if cfg.api_key_exchange {
        let id = id_token.ok_or_else(|| anyhow!("provider returned no id_token to exchange"))?;
        let api_key = exchange_api_key(cfg, &id)?;
        // Store the minted API key as the secret. It is not bound to the OAuth
        // token's lifetime, so leave expiry unset; keep the refresh token so a
        // future change can re-mint the key without a full re-login.
        return Ok(Credential::Token(Token {
            access: api_key,
            refresh: token.refresh,
            expires_at: None,
            scopes: token.scopes,
            token_type: Some("api_key".into()),
        }));
    }
    Ok(Credential::Token(token))
}

/// Open a one-shot loopback listener, launch the browser, and capture the
/// `code`/`state` from the redirect. Blocks until the browser hits it.
fn loopback_capture(cfg: &OAuthConfig, url: &str) -> anyhow::Result<(String, String)> {
    let port = cfg.loopback_port.unwrap_or(DEFAULT_LOOPBACK_PORT);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("bind loopback 127.0.0.1:{port} (is another login running?)"))?;

    open_browser(url);
    eprintln!("Waiting for the browser redirect on http://localhost:{port}/ ...");

    let (mut stream, _) = listener.accept().context("accept loopback redirect")?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // "GET /auth/callback?code=...&state=... HTTP/1.1"
    let path = request_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("malformed redirect request: {request_line:?}"))?;
    let (code, state) = parse_callback_query(path)?;

    let body = "<html><body style=\"font-family:sans-serif\">\
        <h3>pirs: login complete</h3><p>You can close this tab and return to the terminal.</p>\
        </body></html>";
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.flush();
    Ok((code, state))
}

/// Parse `code` and `state` from a callback path like `/cb?code=X&state=Y`.
fn parse_callback_query(path: &str) -> anyhow::Result<(String, String)> {
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "code" => code = Some(percent_decode(v)),
            "state" => state = Some(percent_decode(v)),
            "error" => return Err(anyhow!("authorization error: {}", percent_decode(v))),
            _ => {}
        }
    }
    Ok((
        code.ok_or_else(|| anyhow!("redirect missing ?code"))?,
        state.unwrap_or_default(),
    ))
}

/// Print the URL and read a pasted `code` or `code#state` from stdin.
fn manual_capture(url: &str) -> anyhow::Result<(String, Option<String>)> {
    eprintln!("\nOpen this URL in your browser and authorize:\n\n  {url}\n");
    open_browser(url);
    eprint!("Paste the code shown after authorizing (code or code#state): ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let pasted = line.trim();
    if pasted.is_empty() {
        return Err(anyhow!("empty code"));
    }
    match pasted.split_once('#') {
        Some((code, state)) => Ok((code.to_string(), Some(state.to_string()))),
        None => Ok((pasted.to_string(), None)),
    }
}

/// Best-effort browser launch; always safe to ignore (URL is also printed).
fn open_browser(url: &str) {
    let (cmd, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("cmd", vec!["/C", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    let _ = std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg() -> OAuthConfig {
        OAuthConfig {
            flow: OAuthFlow::Pkce,
            client_id: "cid".into(),
            authorize_url: "https://auth.example/oauth/authorize".into(),
            token_url: "https://auth.example/oauth/token".into(),
            scopes: vec!["openid".into(), "profile".into()],
            redirect_url: None,
            loopback_port: Some(1455),
            extra_params: HashMap::new(),
            api_key_exchange: false,
        }
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let p = Pkce::from_verifier("test-verifier".into());
        // S256(base64url) of the exact string, computed independently.
        let expect = b64url(&Sha256::digest(b"test-verifier"));
        assert_eq!(p.challenge, expect);
        // verifier length within RFC 7636 bounds.
        let g = Pkce::generate();
        assert!(g.verifier.len() >= 43 && g.verifier.len() <= 128);
    }

    #[test]
    fn authorize_url_has_pkce_and_scopes() {
        let p = Pkce::from_verifier("v".into());
        let url = authorize_url(&cfg(), &p, "st8");
        assert!(url.starts_with("https://auth.example/oauth/authorize?"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("code_challenge={}", p.challenge)));
        assert!(url.contains("scope=openid%20profile"));
        assert!(url.contains("state=st8"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback"));
    }

    #[test]
    fn authorize_url_appends_extra_params() {
        let mut c = cfg();
        c.extra_params
            .insert("id_token_add_organizations".into(), "true".into());
        let url = authorize_url(&c, &Pkce::from_verifier("v".into()), "s");
        assert!(url.contains("id_token_add_organizations=true"));
    }

    #[test]
    fn parses_callback_code_and_state() {
        let (c, s) = parse_callback_query("/auth/callback?code=abc123&state=xyz").unwrap();
        assert_eq!(c, "abc123");
        assert_eq!(s, "xyz");
    }

    #[test]
    fn callback_reports_provider_error() {
        let e = parse_callback_query("/cb?error=access_denied").unwrap_err();
        assert!(e.to_string().contains("access_denied"));
    }

    #[test]
    fn percent_decode_roundtrip() {
        assert_eq!(percent_decode("a%20b%2Bc"), "a b+c");
        assert_eq!(percent_decode("plain"), "plain");
    }

    #[test]
    fn token_response_computes_expiry() {
        let tr = TokenResponse {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            id_token: Some("idt".into()),
            expires_in: Some(3600),
            token_type: Some("Bearer".into()),
        };
        let (tok, id) = tr.into_token(vec!["s".into()]);
        assert_eq!(tok.access, "at");
        assert_eq!(id.as_deref(), Some("idt"));
        let exp = tok.expires_at.unwrap();
        assert!(exp > now_unix() && exp <= now_unix() + 3600);
    }
}
