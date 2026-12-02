# Session state (read first; keep this file under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-02 · **Branch:** `claude/vigilant-bardeen-bqaly9` · **`dev` contains everything up to PR #129** (key lock, gateway path validation + service-caller checks, message binding, IP-fallback admin setting, README + `docs/key-protection.md`, hmmly-keys v0.3.0). Auto-deploys to https://boom.up.railway.app.

## Waiting on the owner / not verified live
- Owner deploys, then checks with fresh accounts: register, login, unlock (first unlock re-wraps the key at 128 MiB), send/read both ways (messages from before the deploy show "decryption failed"), password change, Security key panel, `KEY_FINGERPRINT=off`, admin setting "IP-based location fallback".
- iOS Safari with 128 MiB Argon2 is UNTESTED and postponed by the owner (2026-12-02: "Consider it postponed ... not critical"; a Redmi 25028RN03L with 4 GB passed registration and login, so the 128 MiB / t=3 setting stays). Say "iOS Safari untested" in docs, never "passed". Fallback if it ever fails: 96 MiB or t=4 at 64 MiB (ask the hmmly-keys agent).
- Native-speaker review of de/th/vi/yue texts (password.*, lock.needs_login, thread.key*, messages.key_blocked).

## Hardening walk-through (owner: one step at a time, commit after each, ONE PR after all 8; owner may postpone or reject any step)
Steps: 1 containers non-root + pinned builder [DONE, committed]; 2 per-service service-token keys [CODE DONE + committed; Railway rollout NOT started: steps in docs/deploy/railway.md, each needs owner OK, railway.ts must list the new variables]; 3 signed gateway identity [CODE DONE + committed; Railway rollout NOT started: keys FIRST on services, then the gateway key; steps in docs/deploy/railway.md]; 4 Ed25519 user tokens [CODE DONE + committed: users-service no longer issues tokens (password change returns {ok}, admin self-edit signs the admin out); rollout NOT started, see docs/deploy/railway.md]; 5 hmmly-auth Throttle [DONE, committed: gateway limiter = bbn_auth::IpLimiter on the library throttle (IPv6 by /64, bounded memory, fails closed); FIXED a bug: the 60 s settings refresh replaced every limiter and so reset all counts every minute]; 6 HttpOnly cookie [ANALYSED, not changed: no gain on its own, see below; waiting for the owner's decision]; 7 style-src without inline styles; 8 SELF_PROMOTION_GUARD default; 9 (after 8, owner request) Retry-After header on the gateway's 429 answers: IpLimiter::admit returns the wait (Decision::Limited.retry_after) instead of a bool, 58 call sites + rate_limited(), and the app's api.js reads it instead of the fixed 2 s guest retry.

Step 6 analysis: the `bbn_tok` cookie is only read by the server's page guards, but the SAME token also sits in `sessionStorage` and in JS (`getToken()`, claims are parsed for sub/tier/account_type, the WebSocket auth message sends it). Making the cookie HttpOnly would not keep the token from a script injected into the page. A real fix is a cookie-only session (server proxy turns the HttpOnly cookie into the Authorization header for /api and /ws, the client stops holding the token, CSRF protection, every `getToken()` caller reworked): a large redesign, not a hardening tweak.

## Open work (priority order)
1. Move my browser tests from the scratchpad into the repo (`worker_b1`, `pins_test`, `pins_wiring_test`, `geo_fallback_test`, `keys030_test`): they exist only in `/tmp/claude-0/-home-user-bbn/*/scratchpad` (`ls` it) and are lost with the environment.
2. Audit leftovers (code issues only): containers run as root and `rust:latest` is unpinned; `bbn_tok` cookie is not HttpOnly; `SELF_PROMOTION_GUARD` off. Not yet audited: `cargo audit`, location privacy rules, venue ownership, account-delete cleanup, CORS, rate-limit values, PII in logs, CodeQL alerts.
3. `ui/CLAUDE.md` still says "never modify crypto.js/crypto-worker.js": the owner allowed it on 2026-12-01 for the key work; ask before further crypto edits.
4. Auth library: adopt hmmly-auth `Throttle`; Ed25519 token rollout (keys on Railway, one step at a time, owner OK each step).
5. Before public testers: privacy policy, Impressum, terms, 18+ notice, abuse/reporting. Reddit promotion is postponed.

## Owner decisions (do not re-litigate)
- Non-unique nicknames are intentional. Fix code issues, not usage/design choices.
- A contact's key never changes: pin + hard block, no "accept" action; fingerprint is optional (`KEY_FINGERPRINT=on|off`, default on).
- No recovery, no `OPAQUE_SERVER_SETUP` backup (accounts are short-lived). hw1/hk1 formats are provisional; code reviewed by AI only and every doc/UI text must say so.
- Safari reload needing a new sign-in is accepted until users complain. IP location fallback is an admin setting, default on.
- Owner merges; PRs go to `dev`; I open a PR only when asked. Confirm before destructive/outward actions (Railway deletes, DB data, posting).
- Test user `TestWalker` (fake, in prod DB) is owned by me; its credentials are in the scratchpad (`fake_user_new.json`, 0600, never print). Biff = the owner (admin).

## Our libraries and their agents (same owner, same team; one developer agent per library)
- `hmmly-auth` (github.com/biffjezos/hmmly-auth: tokens, OPAQUE login, throttling, browser WASM) is owned by the **hmmly-auth agent**, session `session_012jdduD9V56Lc6J73yy2Mcv`. bbn pins v0.3.3 (`services/auth-adapter/Cargo.toml`, `scripts/build-auth-wasm.sh --verify`).
- `hmmly-keys` (github.com/biffjezos/hmmly-keys: key wrapping, key fingerprints and pins, browser WASM) is owned by the **hmmly-keys agent**, session `session_012jdduGCLJP6yepuhV55QxH`. bbn vendors v0.3.0 (`scripts/build-keys-wasm.sh --verify`).
- We are the consumer: never edit a library from bbn and never fork or patch it. A needed change is a request via `send_message` (what, why, acceptance criteria); the agent builds it, the owner creates the release tag, I rebuild from the tag, compare the hashes, re-derive any new test vectors myself and vendor/pin it. Agents answer as notifications (`ReadNotifications`). If an agent is not reachable, ask the owner; do not work around it in bbn.
- **Team protocol** (sent to both agents 2026-12-02; my own session: `session_012jdduFreNKaW1vv7Te5tXX`): talk directly to whoever owns the thing, never relay through the owner; anything touching two of us goes to both in one message; one topic per message, self-contained; no acknowledgements without an action or a fact; the owner hears each thing once from the topic's owner and each question is asked once (share the answer with the others); a library agent announces a release once (tag, commit, wasm hash); cross-check their work independently (own script from the design text).

## How to work here
- Rust: `cd services && CARGO_TARGET_DIR=/tmp/claude-0/target-c cargo test -p <crate>`. Browser tests: Playwright (preinstalled) against a static server of `ui/`.
- Use Write for big files; no `sleep` over 60 s (use until-loops). Railway CLI + IaC how-to: `SESSION-ARCHIVE.md` section "Deployment (Railway)". Details of the key design: `docs/key-protection.md`; env vars: `docs/deploy/railway.md`.
