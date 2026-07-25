//! Unified credential subsystem: per-backend auth schemes, a typed credential
//! store, and a single resolver used by every call site.
//!
//! See `docs/adr/0001-multi-provider-login-schemes.md`. This module supersedes
//! the three overlapping mechanisms it grew out of: the provider-keyed
//! `~/.pirs/auth.json` map, the well-known-env guessing in [`crate::env_auth`],
//! and the env-only backend key indirection in [`crate::registry_file`].

pub mod oauth;
pub mod oauth_builtin;
pub mod resolver;
pub mod scheme;
pub mod store;

pub use oauth_builtin::{builtin_oauth_config, oauth_providers};
pub use resolver::{
    refresh_if_expired, resolve_backend, status as credential_status, AuthMaterial, AuthSource,
    CredentialStatus, EXPIRY_SKEW_SECS,
};
pub use scheme::{
    expand_tilde, read_key_source, split_source, AuthScheme, OAuthConfig, OAuthFlow,
};
pub use store::{Credential, CredentialStore, Token};
