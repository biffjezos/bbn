# Session state (read first; keep this file under ~5 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-02 · **Branch:** `claude/vigilant-bardeen-bqaly9` · `dev` has everything up to PR #129. **PR #130 (hardening steps 1-8) is OPEN, waiting for the owner to merge**; the owner deploys (Railway builds `dev` automatically). https://boom.up.railway.app

**Steps 9 and 10 are CODED (9 = ae86474; 10 = cookie session, one commit, see git log). Remaining: update the PR #130 description (add steps 9-10, behaviour changes: after the deploy everybody is signed out once; open tabs need a reload; old `Authorization` still accepted by the gateway), then tell the owner. Post-deploy check list gains: login/logout/reload keeps the session, WebSocket messages arrive, admin/profile/favourites pages.** Earlier note: step 9 done (commit ae86474, pushed). Step 10 design decided by the owner 2026-12-02: CSRF = SameSite=Strict + `X-Requested-With: bbn` header + Origin/Sec-Fetch-Site check; claims via `GET /api/session`; server rewrites the first WS `{type:'auth'}` message with the cookie token.**

**Round 2 (owner 2026-12-02, work item by item, commit+push each, ONE new PR at the end; owner merges all PRs the same afternoon; live tests after merge/deploy are the owner's):** (a) csp-report key: DONE. (b) REMOVE ALL LEGACY: HS256 service tokens, HS256 user tokens, plain X-Auth headers, JWT_SECRET/SERVICE_SECRET; Ed25519 keys mandatory (owner accepted a short 401 window at deploy; keys must be set on Railway BEFORE merge, with owner OK, one group at a time; update railway.ts + docs). (c) Revocation: logout revokes that token (jti in BbnExt + deny list in authority with TTL) AND admin 'sign out user' + user 'sign out all devices' (tv bump) + UI button. Human crypto review postponed. Then the unexamined audit areas (network exposure incl. Mongo, location trilateration, account-delete cleanup, venue ownership, registration abuse, CORS, PII in logs, cargo audit, CodeQL, rate-limit values), same item-by-item way.

**Owner (2026-12-02): "I'll merge after steps 9-10 are committed, pushed and PR has been created."** So steps 9 AND 10 are to be done now, one commit each (step 10 in sub-steps, commit per sub-step), pushed to this branch; they join the already open PR #130, whose description I update at the end (add steps 9-10, the cookie-session behaviour changes, the test plan). Step 10 has open design points (CSRF approach, WebSocket auth rewrite, `/api/session`): settle them with the owner at the start of step 10. Context was ~815k of 1M tokens when this was written: the owner is asked to `/compact` first; after the compaction read the doc, `git status`, `git log -5`, then start step 9.

## Next work (read `docs/hardening-next-steps.md` FIRST: status table, rollout plan, full briefs for steps 9 and 10)
1. After PR #130 is merged AND deployed: Railway rollout of steps 2, 3, 4 (new key variables), gradual, ONE step at a time with the owner's OK, `railway.ts` kept in step. Order and commands: that doc section 2 and `docs/deploy/railway.md`.
2. Step 9: `Retry-After` on the gateway's 429 answers (brief and file list in the doc, section 3). Owner said: do it after step 8, no objection yet to start.
3. Step 10: cookie-only session with an HttpOnly cookie (doc section 4): large redesign; owner's go given 2026-12-02 (see above), after step 9.
4. Audit leftovers (code issues only): `cargo audit`, location-service privacy rules, venue ownership checks, account-delete cleanup, CORS settings, rate-limit values, PII in logs, CodeQL alerts (`.claude/codeql-alerts.md` is from 2026-11-25). Whether services are unreachable from outside Railway is unverified.
5. Before public testers: privacy policy, Impressum, terms, 18+ notice, abuse/reporting. Reddit promotion is postponed. Auth library: `hmmly-auth` two-key support for seamless service-key rotation was NOT requested (a rotation causes a short 401 window).

## Waiting on the owner / not verified live
- After the deploy, with fresh accounts: register, login, unlock (first unlock re-wraps the key at 128 MiB), message both ways (messages from before the message-binding deploy show "decryption failed"), password change then login again, Security key panel, `KEY_FINGERPRINT=off`, admin settings (IP fallback), admin/profile/favourites pages (JS-built markup after the inline-style removal was checked in the source only), docker images start (first build with the pinned compiler and uid 10001; the server image is the likeliest to fail).
- iOS Safari with 128 MiB Argon2: UNTESTED, postponed by the owner (a Redmi 25028RN03L, 4 GB, was fine). Say "iOS Safari untested", never "passed". Fallback: 96 MiB or t=4 at 64 MiB via the hmmly-keys agent.
- Native-speaker review of de/th/vi/yue texts (password.*, lock.needs_login, thread.key*, messages.key_blocked).

## Owner decisions (do not re-litigate)
- Non-unique nicknames are intentional. Fix code issues, not usage/design choices.
- A contact's key never changes: pin + hard block, no "accept"; fingerprint panel optional (`KEY_FINGERPRINT=on|off`, default on). No recovery, no `OPAQUE_SERVER_SETUP` backup. hw1/hk1 formats provisional; crypto reviewed by AI only and every doc/UI text must say so.
- Safari reload needing a new sign-in is accepted until users complain. IP location fallback is an admin setting, default on.
- Hardening: one step at a time, commit after each, one PR per group, owner may postpone/reject any step; Railway rollout only with OK; gradual rollouts, never cut-overs. An admin who edits their own tier/role is signed out (no token from the users service).
- Owner merges; PRs go to `dev` and only when asked. Confirm before destructive/outward actions (Railway deletes, DB data, posting).
- Test user `TestWalker` (fake, in the prod DB) is mine to run (`scripts/browser-tests/live-fake-user.js`, credentials file in the scratchpad `fake_user_new.json`, 0600, never print). Biff = the owner (admin).

## Our libraries and their agents (same owner, same team; one developer agent per library)
- `hmmly-auth` (tokens, OPAQUE, throttle, browser WASM): **hmmly-auth agent** `session_012jdduD9V56Lc6J73yy2Mcv`; bbn pins v0.3.3 (`services/auth-adapter/Cargo.toml`, `scripts/build-auth-wasm.sh --verify`).
- `hmmly-keys` (key wrapping, fingerprints, pins, browser WASM): **hmmly-keys agent** `session_012jdduGCLJP6yepuhV55QxH`; bbn vendors v0.3.0 (`scripts/build-keys-wasm.sh --verify`).
- Never edit/fork/patch a library from bbn: request via `send_message` (what, why, acceptance); the agent builds, the owner tags the release, I rebuild from the tag, compare hashes, re-derive test vectors myself and vendor/pin. Answers arrive as notifications (`ReadNotifications`). Agent unreachable: ask the owner.
- Team protocol (sent 2026-12-02; my session `session_012jdduFreNKaW1vv7Te5tXX`): talk directly to the owner of the thing, never relay via the owner; one self-contained message per topic (to both agents when it affects both); no "thanks/received"; the owner hears each thing once, each question is asked once.

## How to work here
- Rust: `cd services && CARGO_TARGET_DIR=/tmp/claude-0/target-c cargo test --workspace` (or `-p <crate>`). Browser tests and the local server: `scripts/browser-tests/README.md`.
- Check every guard test by a mutation (put the bad thing back, see it fail, restore from a COPY, not `git checkout`). Use Write for big files; no `sleep` over 60 s. Disk: delete `/tmp/claude-0/target-c/debug/incremental` if the linker says "Bus error".
- Railway CLI + IaC how-to: `SESSION-ARCHIVE.md` section "Deployment (Railway)". Key design: `docs/key-protection.md`; env vars: `docs/deploy/railway.md`; README is current.
- `ui/CLAUDE.md` still says "never modify crypto.js/crypto-worker.js": the owner allowed it for the key work (2026-12-01); ask before further crypto edits.
