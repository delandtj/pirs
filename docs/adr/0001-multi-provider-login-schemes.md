# Multi-Provider Login Schemes

**Status**: Proposed
**Date**: 2026-07-23
**Updated**: 2026-07-23 (initial draft)

---

## Context

pirs talks to several model backends (`openrouter`, `dashscope`, `deepseek`,
`openai`, `anthropic`, `groq`, plus user-defined `openai_compatible` backends).
Today every backend authenticates with a **static API key**, and there are
**three separate credential mechanisms that overlap and disagree**:

1. **`~/.pirs/auth.json`** (`crates/pirs/src/auth.rs`)
   - Per-*provider* string map, mode 600, written by `pirs login`.
   - Resolution order in `auth::resolve`: **flag > auth.json > env var**.

2. **Well-known env vars + `~/.pirs/secrets.env`** (`crates/pirs-ai/src/env_auth.rs`)
   - `OPENAI_API_KEY`, `DASHSCOPE_API_KEY`, ... loaded into the process env.
   - Adds **model-aware guessing**: `deepseek-*` -> DeepSeek base, `qwen-*` ->
     DashScope base, `org/model` -> OpenRouter. Precedence is its own ad-hoc
     chain, unrelated to `auth::resolve`.

3. **Registry backend indirection** (`crates/pirs-ai/src/registry_file.rs`)
   - `[[backends]]` in `~/.pirs/config.toml` carry an `api_key_env` **name**.
   - `api_key_for_alias` / `first_available_backend_key` resolve **only** by
     reading that env var (`registry_file.rs:122-128`). A registry backend
     **cannot** read `auth.json`, **cannot** hold an inline token, and
     **cannot** authenticate any way other than an env var.

Pain points:

- **Three precedence models.** flag>auth.json>env (path 1), model-aware guess
  (path 2), env-only (path 3). Which one wins depends on which code path
  resolves the request. This is a correctness and support hazard.
- **No non-key auth.** Subscription / OAuth logins are becoming the norm:
  Claude subscription (Claude Code style), the Alibaba **DashScope Coding
  Plan** (today hacked around with a `claude-cli/2.0.0` User-Agent in
  `backends_builtin.rs`), and generic OAuth device/PKCE flows. None of these
  fit an `api_key_env` string. There is nowhere for an access/refresh token
  pair, an expiry, or a scope set to live.
- **Credentials keyed by provider, not backend.** `auth.json` is keyed by a
  provider string, but the registry supports *multiple accounts of one
  provider* (`openrouter-work` vs `openrouter`). The stored-credential layer
  cannot distinguish them; only the env-var indirection can, which forces every
  extra account back onto a second env var.
- **No token lifecycle.** Nothing refreshes, expires, or re-prompts. An OAuth
  scheme is unbuildable on the current surface.

Related: `docs/MODELS.md` (pin vs portable naming, multiple accounts),
`docs/HERMES-GAPS.md` (multi-provider posture).

---

## Decision

Introduce a **single credential subsystem** in `pirs-ai` that:

1. Defines an **`AuthScheme`** enum so a backend can authenticate by more than a
   static key: `ApiKey`, `OAuth` (device flow / authorization-code + PKCE with
   refresh + expiry), and `HeaderToken` (opaque bearer already in hand). The
   DashScope Coding Plan User-Agent stays a backend *header* concern, orthogonal
   to the scheme.

2. Binds an auth scheme **to each backend by name**, declared in
   `~/.pirs/config.toml`, so multiple accounts of one provider each carry their
   own scheme and credential without inventing new env vars.

3. Stores every credential in **one typed store** (`~/.pirs/credentials.json`,
   mode 600) keyed by **backend name**, holding either a static secret or a
   **token bundle** (`access`, `refresh`, `expires_at`, `scopes`). This
   supersedes `auth.json`, with a one-time migration.

4. Exposes **one resolver** used by every call site (harness, claw, catalog,
   routing, speech), with a **single documented precedence**:

   ```
   explicit flag / inline
     > stored credential for this backend (credentials.json)
       > backend api_key_env (env var named by the backend)
         > backend api_key_files (token files named by the backend, in order)
           > well-known env var for the backend kind
   ```

   `api_key_files` sits **below** `api_key_env` deliberately: a token file is a
   standing default a user drops in `$HOME` once, while the env var is the
   per-invocation override used to aim a single run at a different account.
   Absent, unreadable, blank, or malformed files are *not* errors, they simply
   fall through to the next source.

   Each entry is either a **raw token file** (whole contents, trimmed) or
   `path#entry`, selecting one entry out of a **JSON credential store** -- either
   a bare string value (`{"kimi":"sk-..."}`, pirs' own legacy `auth.json`) or an
   object carrying the secret under `key` / `api_key` / `token` / `access_token`.
   That second form lets pirs read a sibling agent's store in place instead of
   demanding the user re-enter a token they already have: the built-in `kimi`
   backend reads `~/.pi/agent/auth.json#kimi-coding` first, then `~/KIMI_TOKEN`.
   Kimi For Coding hands out a long-lived subscription token, which is why it
   lives in a file rather than a rotating env var.

   Model-aware base/key *guessing* (`env_auth.rs`) is retained **only** as the
   last-resort "no registry, no stored credential" path, and is explicitly the
   bottom of the precedence chain rather than a parallel mechanism.

5. Makes **`pirs login <backend>`** scheme-dispatching: prompt-and-store for
   `ApiKey`, run the browser/device OAuth flow for `OAuth`, paste-token for
   `HeaderToken`. `pirs login <provider>` without a backend keeps working
   against the default built-in backend of that kind. When an `ApiKey` backend
   declares `api_key_files` and one of them holds a token, `pirs login <backend>`
   imports it into the store instead of prompting -- so `pirs login kimi` is a
   no-input command for anyone who already has a Kimi token on the machine.

The subsystem is a **library component in `pirs-ai`** so both the `pirs` harness
(with its project-trust layering on top) and `pirs-claw` (user layer only)
consume the same resolver and store.

---

## Architecture Overview

### Component Breakdown

1. **`AuthScheme`** ([`crates/pirs-ai/src/auth/scheme.rs`](../../crates/pirs-ai/src/auth/scheme.rs))
   - Declarative description of *how* a backend authenticates. Serde-loaded from
     the backend's config block; defaults to `ApiKey` for backward compat.
   - Shape (illustrative):
     ```toml
     # ~/.pirs/config.toml
     [[backends]]
     name = "anthropic-sub"
     kind = "anthropic"
     base_url = "https://api.anthropic.com"
     [backends.auth]
     scheme = "oauth"
     # oauth-specific: authorize_url, token_url, client_id, scopes, flow = "device" | "pkce"

     [[backends]]
     name = "openrouter-work"
     kind = "openai_compatible"
     base_url = "https://openrouter.ai/api/v1"
     [backends.auth]
     scheme = "api_key"
     api_key_env = "OPENROUTER_WORK_API_KEY"   # optional; store may hold it instead
     ```
   - `api_key_env` moves *under* `auth` but stays accepted at the top level of
     `[[backends]]` for one release (deprecation shim) so existing configs load
     unchanged.

2. **`Credential` + `CredentialStore`** ([`crates/pirs-ai/src/auth/store.rs`](../../crates/pirs-ai/src/auth/store.rs))
   - `Credential` = `ApiKey(String)` | `Token { access, refresh, expires_at, scopes }`.
   - `CredentialStore` = typed load/save of `~/.pirs/credentials.json`, keyed by
     **backend name**, mode 600, atomic temp-file rename (same discipline as
     today's `auth::set`). Migrates `~/.pirs/auth.json` provider entries to the
     default backend of each provider on first run, then leaves `auth.json` in
     place (read-only fallback) for one release.

3. **`CredentialResolver`** ([`crates/pirs-ai/src/auth/resolver.rs`](../../crates/pirs-ai/src/auth/resolver.rs))
   - The **only** function call sites use to obtain usable auth for a backend.
     Implements the precedence chain above and returns a resolved
     `AuthMaterial` (a bearer/header set), refreshing OAuth tokens as needed via
     the `OAuthFlow` component.
   - Replaces the scattered `auth::resolve`, `env_auth::resolve_openai_compat`,
     and `registry_file::api_key_for_alias` / `first_available_backend_key`
     entry points (which become thin wrappers or are deleted).

4. **`OAuthFlow`** ([`crates/pirs-ai/src/auth/oauth.rs`](../../crates/pirs-ai/src/auth/oauth.rs))
   - Device-code flow (poll token endpoint) and authorization-code + PKCE flow
     (loopback `127.0.0.1` redirect capture). Handles refresh-token exchange and
     expiry math. No new heavy deps beyond `reqwest` (already present) + a small
     PKCE/base64 helper.
   - Pure async, `dyn`-free; returns a `Token` for the store. Never blocks a
     model request: refresh happens in the resolver before the request is built.

5. **`login` command surface** ([`crates/pirs/src/auth.rs`](../../crates/pirs/src/auth.rs) -> dispatch into `pirs-ai::auth`)
   - `pirs login <backend|provider>` reads the backend's `AuthScheme` and runs
     the matching acquisition path, then persists via `CredentialStore`.
   - `pirs key NAME=value` and `pirs backend add ...` continue to work; `pirs
     backends` / `/setup` gain a per-backend **scheme + credential status**
     column (key set / token valid / token expired / logged out).

### Data Flow

```
model request (backend = "anthropic-sub")
        |
        v
CredentialResolver.resolve(backend)
        |  1. explicit flag / inline?        -> use it
        |  2. CredentialStore[backend]?      -> Token -> refresh if near expiry -> bearer
        |                                        ApiKey -> bearer
        |  3. backend.auth.api_key_env set?  -> env var -> bearer
        |  4. backend.auth.api_key_files?     -> first file/JSON entry that has one
        |  5. well-known env for kind?       -> bearer
        v
AuthMaterial (Authorization header, extra headers e.g. DashScope User-Agent)
        |
        v
OpenAiCompat / AnthropicClient builds the HTTP request
```

`env_auth`'s model-aware base/key guess is invoked **only** when no registry
backend matches the request at all (the current "empty registry" path), and
sits below step 5.

---

## Alternatives Considered

| Alternative | Pros | Cons | Why Not |
|-------------|------|------|---------|
| **Keep 3 mechanisms, bolt OAuth onto `auth.json`** | Smallest diff | Precedence stays ambiguous; registry still can't hold tokens; provider-keyed store can't do multi-account OAuth | Entrenches the exact fragmentation this ADR exists to remove |
| **Env-var-only (OAuth writes a token into an env var)** | No store changes; registry works unchanged | Tokens can't refresh in-process; secrets leak into env/process listings; no expiry | Breaks token lifecycle; a security regression |
| **External secret manager (keyring / OS keychain)** | OS-grade secret storage | New heavy dep; poor headless/server/CI story (claw runs as a daemon); cross-platform variance | Overkill for alpha; revisit as an optional `CredentialStore` backend later |
| **Unified store + per-backend scheme (chosen)** | One precedence; multi-account; token lifecycle; OAuth-ready; single resolver | Migration + touches every call site | Accepted: it is the only option that makes subscription/OAuth buildable without a fourth mechanism |

---

## Consequences

### Positive
- One precedence model, one resolver, documented once. Support/debugging stops
  depending on which code path resolved the request.
- Subscription / OAuth (Claude sub, DashScope Coding Plan, generic OAuth) become
  first-class, with refresh and expiry.
- Credentials keyed by backend name -> multiple accounts of one provider each
  get their own login without inventing env vars.
- `pirs-ai` owns the subsystem, so `pirs` and `pirs-claw` share behavior.

### Negative
- Migration work: `auth.json` -> `credentials.json`, and every credential call
  site rerouted through `CredentialResolver`.
- `config.toml` grows an `[backends.auth]` block; docs (`MODELS.md`) must be
  updated. A deprecation shim carries old configs for one release.

### Cross-backend key isolation (non-negotiable)

"Credentials keyed by backend name" is a **security** property, not just
ergonomics. A resolved serve target carries its own backend's key or **no key at
all**; it never inherits an ambient session key.

This was violated in practice. `first_available_backend_key` seeded the router's
default key from whichever backend happened to be logged in, and the router only
*overrode* that key when a target had one of its own. A user logged in only to
`kimi`, running the default model `gpt-4o-mini`, therefore sent their Kimi
subscription token to `api.openai.com`, which helpfully echoed it back in the
error. Both halves are now closed:

- `options_for` assigns the target's key unconditionally, `None` included, so a
  keyless target goes out keyless instead of borrowing.
- `first_available_backend_key` is deleted, in `pirs` and in `pirs-claw`. There is
  no "any key will do" fallback to reintroduce.
- A target whose backend declares a credential source but resolved without one is
  flagged `unauthenticated`; when every target for a model is in that state the
  router reports which backends need `pirs login` **without sending a request**.
  Backends declaring no credential source (local endpoints) are unaffected and
  are still called keyless.

Regression tests live in `crates/pirs-ai/src/routing.rs`.

### Risks
- **Token storage on disk.** Mitigation: mode 600, atomic writes, never logged;
  keychain-backed store left as a future `CredentialStore` impl behind the same
  trait.
- **`api_key_files` are user-owned, so pirs cannot vouch for their permissions**
  (unlike `credentials.json`, which pirs writes 600). A `~/KIMI_TOKEN` left
  world-readable is exactly as exposed as the user made it. Mitigation:
  `pirs login <backend>` copies the token into the 600 store, after which the
  store entry wins and the loose file is only a fallback; `pirs backends`
  surfaces the file path so it is never an invisible credential source.
- **OAuth loopback capture / device flow** varies per provider. Mitigation:
  scheme config carries endpoints/flow per backend; ship `ApiKey` +
  `HeaderToken` first, land one real `OAuth` provider (Anthropic sub or
  DashScope Coding Plan) as the reference implementation before generalizing.
- **Silent behavior change in precedence.** Mitigation: the new chain is a
  strict superset ordering of today's dominant path (flag > stored > env); add
  regression tests mirroring the existing `auth.rs` / `env_auth.rs` tests so any
  divergence is caught.

---

## Component Specs (build order by dependency, not phases)

Each is an independently reviewable unit; later specs depend on earlier ones.

1. **`auth::store`** - `Credential`, `CredentialStore`, `~/.pirs/credentials.json`
   with `auth.json` read-migration. Self-contained; unit-tested with a temp HOME
   (mirror `auth.rs::set_get_roundtrip`).
2. **`auth::scheme`** - serde `AuthScheme` under `[[backends]]`, with the
   top-level `api_key_env` deprecation shim. Self-contained parse tests.
3. **`auth::resolver`** - the single precedence resolver over store + scheme +
   env. Absorbs `auth::resolve`, `env_auth::resolve_openai_compat`,
   `registry_file::api_key_for_alias`. Tests port the existing precedence tests.
4. **`auth::oauth`** - device + PKCE flows, refresh/expiry, one real provider.
   Depends on `store` + `scheme`.
5. **`login` dispatch + status UI** - `pirs login <backend>`, `pirs backends` /
   `/setup` scheme+status column. Depends on all above.

---

## Open Questions

- [ ] First real OAuth target: Anthropic subscription vs DashScope Coding Plan?
      (Coding Plan is currently the more painful hack, but its OAuth surface is
      less documented.)
- [ ] Keep `~/.pirs/auth.json` as a read-only fallback indefinitely, or hard-cut
      after the one-release migration window?
- [ ] Should `secrets.env` remain a supported source, or be folded into the
      store (`pirs key` writes the store instead of `secrets.env`)?
- [ ] Do we need per-*project* (trust-layered) credentials in the harness, or is
      credential resolution always a user-level concern?
- [ ] Optional keychain-backed `CredentialStore` - in scope now or deferred?
