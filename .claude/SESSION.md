# Session State

> **Read this file FIRST on every session resume** (the ticket and audit files were deleted on 2026-12-01; this file is the only handoff).
> Updated by Claude at session-start and before every commit.
> This file is the bridge across context compactions. Keep it honest and current.

---

**Branch:** `claude/vigilant-bardeen-bqaly9` (everything below is merged into `dev`; last PR: #117)
**Session date:** 2026-11-30
**Last updated:** 2026-12-01

---

## In Progress

**Auth migration to `hmmly-auth` (owner approved integration).** Lib: `biffjezos/hmmly-auth` `main` @ `1586c13a12545576826f343768e9144502550338` (release tag `v0.1.0` = 1586c13; bbn pins `tag = "v0.1.0"`). Read `API.md`/`CHANGELOG.md` in a clone (`GIT_LFS_SKIP_SMUDGE=1 git clone https://github.com/biffjezos/hmmly-auth`), not the source. Lib session id: `session_012jdduD9V56Lc6J73yy2Mcv` (message it with `mcp__claude-code-remote__send_message`; it answers via send_message to this session).
- **Stage 1 (token layer) — done on branch, PR to dev:** new crate `services/auth-adapter` (package `bbn-auth`, ONLY dependent on hmmly-auth): `BbnExt`, `UserClaims` (old flat shape), `MongoVersions` (revocation), policies `AnyUser`/`Registered`/`Admin`, `AuthContext` (one per service state; `FromRef<AppState> for AuthContext`), old extractor names (`AuthToken`, `RequireRegistered`, `AdminUser`, `ServiceToken`, `AuthedByGateway`, `RegisteredByGateway`, `ProfileFromToken`) with the OLD `{error, code}` JSON bodies, `ServiceTokenCache`, `email_db_hash`, `decode_user_token`. `common/src/auth.rs` + `service_token.rs` deleted. 11 compat tests (tokens signed the old way, wrong alg / alg none, service tokens, gateway headers). Dockerfiles copy `auth-adapter` and now also `Cargo.lock`.
- **Behaviour changes in stage 1:** `AdminUser` now also checks the token version (old one did not); error bodies of extractors always carry `code`.
- **Stage 2 (OPAQUE) — done on branch, same PR chain:** `bbn_auth::BbnOpaque` (facade over `hmmly-auth-opaque`; `MongoCredentials` reads `users.emailHash` + `users.opaqueRecord`; in-memory sessions/attempts, so ONE replica of authority and users). authority-service `auth.rs` register/login and users-service `/users/me/password/{start,finish}` now call it; old OPAQUE code, `DefaultCs`, in-memory login/password state, `opaque-ke` deps removed from both services. `users-service` uses `BbnOpaque::for_existing_accounts` (no pepper needed). Interop tests (`auth-adapter/src/tests_opaque.rs`, copy of the old client/server code vs the lib, both directions): old records log in through the lib, lib records verify with old server code, password change + lockout (5 failed proofs/15 min), state tokens are one-time, export key identical across logins, `email_db_hash` known-answer test. Error texts/codes for the UI are unchanged (`Malformed <field>.` now covers both "Invalid"/"Malformed").
- **Stage 3 (browser client) — done on branch:** `ui/scripts/opaque-client/` now holds the lib's `hmmly-auth-wasm` build (files `hmmly_auth_wasm*`, `VERSION` records tag/commit/wasm-bindgen 0.2.130), built reproducibly by `scripts/build-auth-wasm.sh` (clones the tag, `cargo build --locked`, wasm-bindgen; rebuild gave byte-identical output). `ui/scripts/lib/opaque-client.js` and `ui/service-worker.js` (cache `app-v5`) repointed; `opaque-client-wasm/` and `scripts/build-opaque-wasm.sh` deleted. Same exports, argument types and `"Incorrect password."` error. Verified in headless Chromium (`services/auth-adapter/examples/opaque_harness.rs` = lib server over HTTP): old and new clients register/log in against each other's accounts in all four combinations, identical export key, wrong password throws the same error; the real page loads the new wasm without errors. Keep the tag in `services/auth-adapter/Cargo.toml` and the script's `HMMLY_AUTH_TAG` in step. With lib v0.1.1+ the wasm is 126 KB (old crate: 162 KB): `scripts/build-auth-wasm.sh` now fetches the pinned ref and runs the LIBRARY's `scripts/build-wasm.sh` (name section removed + wasm-opt -Oz; needs wasm-bindgen-cli 0.2.130 and binaryen: `npm i binaryen`).
- **Hardening done so far (bbn-only, same PR as stage 3):** `AuthedByGateway` (adapter) now requires a valid `X-Service-Token` before it trusts `X-Auth-*` headers (every handler also took `ServiceToken`, now enforced by construction; tests spoof headers with no/invalid/user token). nickname/age/sex are no longer in the user JWT (adapter `BbnExt`/`UserTokenParams`/`UserClaims`, `ProfileFromToken` removed; location-service reads the display profile from `users` on each position push; UI keeps sex in sessionStorage `bbn_sex`, falls back to an old token once). Old tokens that still carry the fields decode fine. The `bbn_tok` cookie holds the token too, so this also removes personal data from every page request.
- **Library v0.1.1 + v0.2.0 are built** (lib agent, `main`): v0.1.1 = 940a4dd (smaller wasm), v0.2.0 = baeebd3d1ffe68c99ffd422668e5421a1ec47213 (Signer/Verifier split, Ed25519 + key sets with per-entry algorithm, iss/aud + `accept_unscoped_until`, per-service keys with kid = service name, identity assertions `Asserted`/`AssertionSigner`/`AssertionVerifier`, 30 s cap). Tags exist on GitHub; bbn pins `tag = "v0.2.0"` (released; v0.1.1 = 940a4dd, v0.2.0 = baeebd3) and `HMMLY_AUTH_REF` in `scripts/build-auth-wasm.sh` defaults to v0.2.0. `Error` is `#[non_exhaustive]`; axum extractors read `Arc<Verifier<User/Service>>` (done in `AuthContext`, still HS256 so behaviour is unchanged).
- **Remaining hardening = rollout of v0.2.0 in bbn (NEEDS Railway secrets/IaC, ask the owner before applying):** (1) generate Ed25519 keys (never print private keys; set with `railway variable set --stdin`, `preserve()` in railway.ts); authority = only user-token signer (`Signer<User>` kid k1, issuer `authority`), verifiers get `.with_ed25519(..).with_hs256(old)` for the migration, drop HS256 after the longest token lifetime (admin setting `jwt_user_ttl_secs`, default 24 h); users-service must stop issuing tokens (profile update/password change → authority issues). (2) gateway = assertion signer (kid gw1, iss `gateway`); every service behind it verifies with its own audience (`expect_audience(<service name>)`) using `Asserted` instead of `AuthedByGateway` headers/`AuthToken`; remove `X-Auth-*`. (3) service tokens: per-service Ed25519 keys (kid = service name), `Verifier<Service>` key set on every service, remove shared `SERVICE_SECRET`. (4) then `.expect_issuer/.expect_audience` + `accept_unscoped_until`. Services affected: gateway, authority, users, location, messages, favourites, blocks.
- **Password rule (one source of truth):** passwords never reach the server (OPAQUE), so the server only DEFINES the rule: env `PASSWORD_MIN_LENGTH` (8-128, default 8, server refuses to start otherwise) -> `<meta name="bbn-password-min">` on every page + `minlength`/placeholder in the register template -> `ui/scripts/lib/password-policy.js` (`validateNewPassword`, fail closed when the meta is missing), called inside `OpaqueClient.registerStart` (the choke point for registration AND password change) and early in `Auth.register` / the profile form. Test `password_rules_have_one_source` (services/server/src/i18n.rs) fails if a new-password input has a hand-written minlength, a script builds one without the policy module, something calls `registerStart` outside api.js, or a message hard-codes the number instead of `{min}`. Mutation-checked. New keys `password.too_short.error`, `password.policy_missing.error` (de/th/vi/yue translated by me, not reviewed by a native speaker).
- **No MongoDB in this sandbox** (no docker/mongod, binaries blocked): Mongo-dependent paths cannot run here; verify end-to-end on Railway after merge with the Playwright flow (register, login, wrong password, change password, login after change, revoked token, admin page, guest).
- **Found:** unlocked Docker builds floated `opaque-ke` to 4.1.0-pre.2 while the WASM client and the lib use 4.1.0-pre.1. Diffed: pre.2 only changes the (unused) KEM variant, docs, lints and re-exports, so TripleDH/Ristretto255 wire format is identical. Fixed by copying `Cargo.lock` into the Dockerfiles. Tell the lib session to pin `=4.1.0-pre.1`.

---

## Deployment (Railway) — how it is set up

- **Project** `perfect-unity`, environment `production` (a dev environment, no sensitive data; owner said keys can be revoked).
  Plan: Hobby. Public URL: https://boom.up.railway.app (server service). The `server` service serves the UI + proxies `/api` and `/ws` to the gateway.
- **Services** (built from `services/Dockerfile.<name>`, repo root as context, GitHub source `biffjezos/bbn` branch **`dev`**; every merge to `dev` auto-rebuilds all of them — do NOT also trigger `railway redeploy`, that caused duplicate builds):
  `server` (public), `gateway`, `authority`, `users`, `location`, `messages`, `favourites`, `blocks`, plus `MongoDB` (Railway template, volume resized to 1 GB, region EU West / Amsterdam). `migration-service` was removed: services create their own indexes/seeds at startup.
- **Infrastructure as code:** `.railway/railway.ts` (named partial `bbn-iac`; deleting a service from the file deletes it on apply). Run from `.railway/` (`npm install` there first): `railway config plan`, then `railway config apply --yes [--confirm-destructive]`. Variables are *managed*: a variable that exists in Railway but not in the file is deleted on apply. Secrets are `preserve()`d in the file and were set with `railway variable set --stdin` (never printed); never put secret values in the repo.
- **Railway CLI** is not preinstalled: `npm install @railway/cli` in a scratch dir, run it with `RAILWAY_TOKEN=proxy-injected` (the real project token was saved with the credential form for host `backboard.railway.com`, header `Project-Access-Token`; if requests are unauthorized, ask the owner again with `request_credential`). The connection resets now and then: retry. `railway scale` needs an account/workspace token (project token is refused).
- **Regions:** `config apply` cannot change a service's region (it reports success and nothing changes). The database is pinned to EU West in `railway.ts`. The owner said they would move the 8 app services to Amsterdam by hand and set the workspace *preferred region* to EU West; verify with `railway config plan --json` (`currentGraph` → `multiRegionConfig`). Until then the app services may still run in `iad` (US East).
- **Admin:** an admin exists (promoted with `ADMIN_BOOTSTRAP_USER_ID`, which the owner then removed). Until an admin exists, only ONE account can register (gate in authority). Tier radii edited in Admin now survive restarts (regular tier currently 1000 m nearby / 1000 m messaging, set by the owner for testing).
- Network allowlist of this environment includes `boom.up.railway.app` and the Railway API; CDNs (jsdelivr, unpkg) and tile servers are blocked — for browser tests install bootstrap/leaflet from npm and serve them with Playwright `route.fulfill`.

---

## Completed This Session (all merged to `dev`)

- First Railway deployment: IaC file, secrets, MongoDB, health checks, doc `docs/deploy/railway.md` (Config as Code is deprecated, IaC is used).
- Removed `migration-service`; indexes + default settings now created by authority, users, favourites, blocks, messages, location (db mode).
- Password change: server verifies the CURRENT password with an OPAQUE login proof (one-time state, per-user lockout, login rate limit at the gateway); fixed the credential-identifier mismatch that made logins fail after a change; re-encrypted key blob is saved with the fresh token; logout afterwards is intentional.
- Map tile provider configurable (`MAP_TILE_*` env on server, default OpenStreetMap).
- Messaging UI rewrite (`ui/scripts/lib/messages.js`): thread page, clickable conversation list, encrypted send only (no plain-text fallback), asks for the password when the key is locked.
- Auto-lock timeouts are admin settings (15 min inactivity / 5 min hidden) via public `GET /api/config/client`.
- Meeting tracker: several favourites can be tracked (admin setting `meet_max_targets`, default 5); one = compact pill + arrow, several = list pill sorted by distance (`ui/scripts/lib/meet.js`).
- Service worker: network-first for scripts/styles/i18n (cache-first caused stale scripts after deploys; symptom was an empty "out of range" pill).
- Authority no longer resets admin-edited tier radii on every start.
- One-account-until-admin registration gate.
- **i18n:** `i18n/<lang>/messages.toml` (keys `<page>.<element>.<type>`), languages en, de, th, vi, yue (Cantonese, aliases zh-HK/zh-MO/yue-HK). Server `t(key=…)` in templates, browser `t('…')` / `bbnT('…')`, language from account → cookie `bbn_lang` → Accept-Language → en; dropdown in guest menu + Settings; saved on the account (`language`); ~43 user-facing API errors translated via `ui/scripts/lib/api-errors.js` (internal errors stay English). `cargo test -p server` checks keys/placeholders/HTML tags. See `i18n/README.md`.

---

## Open items / ideas (not done)

- Ideas from the deleted tickets (text in git history, `git log -- .claude/tickets`): profile data encryption (T-24), per-user OPRF key rotation (T-25), encrypted block notes (T-05b), device notifications (T-07b), analytics (T-02), spec for `opaque-client.js` (T-34).
- **Auth split (agreed 2026-12-01 with the hmmly-auth planning session `session_012jdduD9V56Lc6J73yy2Mcv`; nothing changes in bbn until the owner approves its ARCHITECTURE.md):**
  - Lib repo `biffjezos/hmmly-auth` (public, owner creates it): crates hmmly-auth-core / -opaque / -axum / -wasm. `Claims<E>` (flatten; claim names unchanged so old tokens verify), traits CredentialStore, TokenVersionStore, SessionStore, AttemptStore (lockout default 5/15 min), IdentifierDeriver (HMAC pepper helper), Keys (HS256 now, asymmetric later), Policy, typed errors with stable codes (no user text). Store passes the credential identifier into every OPAQUE call. No trusted-header mode in the lib.
  - bbn side: ONE adapter crate `services/auth-adapter` ("bbn-auth") is the only dependent: BbnExt (tier, nickname, age, sex, account_type), BbnPolicy, GatewayIdentity/radii/features, Mongo impls of the 4 traits, email_db_hash/IdentifierDeriver, re-exports of the extractors under the old names. tiers.rs, first-account gate, routes, collections stay in authority-service. WASM crate `opaque-client-wasm/` (repo root) moves to the lib; prehash/PBKDF2/E2EE (`ui/scripts/lib/opaque-client.js`, crypto.js) stay in bbn.
  - Compatibility pins: opaque-ke 4.1.0-pre.1 (ristretto255, argon2, std), Ristretto255 + TripleDh<Ristretto255,Sha512> + Argon2<'static>, ServerLoginParameters::default(), identifier = stored emailHash, ServerSetup from `OPAQUE_SERVER_SETUP`.
  - Order: ARCHITECTURE.md approved by owner → lib built + tagged (the lib session messages us) → bbn writes HTTP characterization tests + old-token fixtures, runs them against old code → adopt lib by git tag (inline, never delegated) → delete old code. Header mode stays unchanged in step 1.
  - Change requests after the move: public GitHub issues in hmmly-auth (no secrets/PII), pin by semver tag, workarounds only in the adapter, never a fork.
  - Post-migration notes list (priority): signed short-lived gateway identity assertion (aud=service, TTL<=30 s) replacing X-Auth-* headers (AuthedByGateway trusts headers alone, defaults role user/tier regular; verify if ServiceToken is enforced elsewhere); asymmetric signing/verify-only services; iss/aud/alg pinning; PII (nickname/age/sex) out of the JWT; shorter access tokens; one replica of authority+gateway until shared stores; opaque-ke stable version; review first-account gate.

- Native-speaker review of de/th/vi/yue (flagged phrases are listed in PR #117).
- The meeting pill shows "out of range" for the first few seconds after the map opens (before the first nearby update): proposed label "locating…" until the first update. Not implemented.
- Move the 8 app services to EU West (owner, dashboard) — see Regions above.
- Services only see users within the regular-tier nearby radius; tracked people outside it show "out of range".
- Gateway rate buckets are in-process: run ONE gateway replica. Known nuisance: the password is asked twice on a cold login → messages flow.
- Reddit promotion postponed by the owner. Before inviting public testers: privacy policy, Impressum, terms, 18+ notice, backups, abuse/reporting.

---

## Test accounts (in the production MongoDB)

- `TestWalker` and `TestMia` are fake test users (also `TestPip`, already deleted). They were kept at the owner's request. Their passwords were only stored in the previous session's scratchpad (`/tmp/.../scratchpad/fake_user*.json`) and are probably LOST. No admin function deletes users. To remove them: delete the two documents (and their favourites/messages) in the Railway MongoDB console, or ask the owner.
- Technique to run fake users again: headless Chromium (Playwright is preinstalled) on `https://boom.up.railway.app/health`, `import('/scripts/lib/opaque-client.js' | 'crypto.js' | 'api.js')`, register with `BBNCrypto.setup(pw)` + `Api.register(...)` + `Api.saveKeys(...)`, then hold a WebSocket to `/ws/location`: send `{type:'auth', token}` then `{type:'position', lat, lon, accuracy:'gps'}` every 10 s (the location disappears when the socket closes). Favourites/tracking need the owner (`Biff`) to add them back from his side. Fake positions used: Johanniskirchen, Munich (48.1692948, 11.6490740).

---

## Working agreements with the owner

- Ask clarifying questions before big answers (user preference). Confirm before destructive or outward actions (Railway applies that delete things, deleting data, posting anywhere).
- PR cycle: the owner merges; then says "merge the base branch into the PR's branch without rewriting history, then create a pull request for the newer work" → `git fetch origin dev && git merge --no-edit FETCH_HEAD`, build/test, push, open PR **to `dev`** with the usual summary/test-plan, subscribe to its activity.
- Orchestrator rules from CLAUDE.md apply: coding/retrieval can go to subagents with self-contained briefs; encryption/auth/privacy-critical work stays inline; review every subagent diff before committing.
- Practical: build with the shared target dir `CARGO_TARGET_DIR=/tmp/claude-0/target-c`; use the Write tool for large files (a safety check blocks some long shell heredocs and `rm` commands); `sleep` loops over 60 s are blocked, use until-loops.
