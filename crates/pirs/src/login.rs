//! Parse `pirs login` pseudo-subcommand from flattened prompt args.

/// What a `pirs login ...` invocation asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginRequest {
    /// `pirs login` -- print the first-run guide instead of blindly prompting
    /// for one provider's key.
    Guide,
    /// `pirs login <backend>` -- store an API key for that backend.
    Backend(String),
    /// `pirs login oauth <provider>` -- browser/paste OAuth flow. `None` when
    /// the provider token was omitted, so the caller can print usage.
    OAuth(Option<String>),
}

/// Detect the `login` pseudo-subcommand and resolve what it asked for,
/// returning `None` when this is not a login invocation.
///
/// `prompt` is the *flattened* one-shot prompt (all trailing argv joined by
/// single spaces by the time this is called), `mode` is `--mode`, and
/// `provider` is the already-resolved `--provider`/config value.
///
/// We split the flattened prompt back into tokens because after flattening
/// `cli.prompt.first()` is the whole `"login openai"` string, not `"login"` --
/// the original bug where `pirs login openai` silently ran the agent with
/// "login openai" as a prompt instead of logging in.
///
/// Only these exact shapes are treated as a login: `login`, `login <backend>`,
/// and `login oauth <provider>`. Anything longer is a genuine prompt that
/// merely starts with the word "login" (e.g. `pirs "login and restart the
/// box"`) and is left alone. Unlike the single-provider version this accepts
/// any backend name, since a multi-provider registry can serve `kimi`,
/// `deepseek`, `openrouter` and friends -- an unknown name is reported by the
/// login path itself rather than silently falling through to the agent.
pub fn parse_login_request(
    prompt: Option<&str>,
    mode: &str,
    provider: &str,
) -> Option<LoginRequest> {
    let tokens: Vec<&str> = prompt
        .map(|s| s.split_whitespace().collect())
        .unwrap_or_default();
    match tokens.as_slice() {
        // `--mode login` with no prompt: the user already named a provider.
        [] if mode == "login" => Some(LoginRequest::Backend(provider.to_string())),
        [] => None,
        ["login"] => Some(LoginRequest::Guide),
        ["login", "oauth"] => Some(LoginRequest::OAuth(None)),
        ["login", "oauth", p] => Some(LoginRequest::OAuth(Some((*p).to_string()))),
        ["login", backend] => Some(LoginRequest::Backend((*backend).to_string())),
        // Longer than any login form: a real prompt, not a login.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_login_shows_the_guide() {
        assert_eq!(
            parse_login_request(Some("login"), "repl", "openai"),
            Some(LoginRequest::Guide)
        );
    }

    #[test]
    fn login_with_backend_token_wins_over_ambient() {
        assert_eq!(
            parse_login_request(Some("login openai"), "repl", "anthropic"),
            Some(LoginRequest::Backend("openai".into()))
        );
        assert_eq!(
            parse_login_request(Some("login anthropic"), "repl", "openai"),
            Some(LoginRequest::Backend("anthropic".into()))
        );
    }

    #[test]
    fn login_accepts_any_registry_backend() {
        // The single-provider parser only matched openai/anthropic; a
        // multi-provider registry has to reach kimi and friends too.
        assert_eq!(
            parse_login_request(Some("login kimi"), "repl", "openai"),
            Some(LoginRequest::Backend("kimi".into()))
        );
    }

    #[test]
    fn mode_login_uses_ambient_provider() {
        assert_eq!(
            parse_login_request(None, "login", "openai"),
            Some(LoginRequest::Backend("openai".into()))
        );
        assert_eq!(
            parse_login_request(None, "login", "anthropic"),
            Some(LoginRequest::Backend("anthropic".into()))
        );
    }

    #[test]
    fn oauth_forms_are_recognized() {
        assert_eq!(
            parse_login_request(Some("login oauth anthropic"), "repl", "openai"),
            Some(LoginRequest::OAuth(Some("anthropic".into())))
        );
        // Missing provider is still a login -- the caller prints usage rather
        // than treating "oauth" as a backend name.
        assert_eq!(
            parse_login_request(Some("login oauth"), "repl", "openai"),
            Some(LoginRequest::OAuth(None))
        );
    }

    #[test]
    fn genuine_prompt_starting_with_login_is_not_intercepted() {
        assert_eq!(
            parse_login_request(Some("login and restart the box"), "repl", "openai"),
            None
        );
        assert_eq!(parse_login_request(None, "repl", "openai"), None);
    }
}
