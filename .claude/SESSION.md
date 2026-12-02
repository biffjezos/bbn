# Session state (read first; keep under ~5 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-02 (end of session) · **Branch:** `claude/vigilant-bardeen-bqaly9` (restarted from `dev`; it carries only small unmerged commits: key-script retry fix, SESSION.md notes). https://boom.up.railway.app shows `v09d6309` in the app menu.

## State
- **PR #130 is MERGED and DEPLOYED** (dev head 09d6309, all 8 services SUCCESS, guest/session smoke test passed). It contains hardening steps 1-10 and round 2: pinned non-root images, Ed25519 service/user/assertion keys (NO legacy: no JWT_SECRET/SERVICE_SECRET/HS256/X-Auth headers; keys mandatory per `Role`), signed per-service gateway identity, one token issuer (authority), library throttle, no inline styles (CSP `style-src 'self'`), admin self-promotion guard, `Retry-After` on 429, HttpOnly cookie-only session (`GET /api/session`, CSRF = SameSite=Strict + `X-Requested-With: bbn` + Origin/Sec-Fetch-Site), token revocation (jti deny list, logout revokes, "sign out on all devices", admin "sign out user"), `/csp-report` key.
- Railway keys were set with `scripts/generate-railway-keys.sh` (run in the agent sandbox with the owner's OK); old JWT_SECRET/SERVICE_SECRET deleted. NEVER re-run the script without the owner's consent (`--force`): new keys sign everybody out.
- A new PR is needed for the two small unmerged commits (only when the owner asks; PRs go to `dev`).

## NEXT (owner request 2026-12-02, BEFORE the security items below): assessment is in `docs/architecture-scaling.md` (read it). Owner wants: (1) stabler admin bootstrap + deletion, (2) admin-managed reserved nicknames + granular admin permissions (scoped, like tiers) + same settings on all instances, (3) a path to several instances/regions. Decisions pending (see the doc, section 3 and 5); no code written yet.

## OPEN / UNTOUCHED (prepare the next session from this list)
1. **Owner live tests (not done by me):** register, login, unlock (re-wrap at 128 MiB), reload keeps session, logout, message both ways (WebSocket), password change then login, "sign out on all devices" (settings), admin "sign out user", Security key panel, `KEY_FINGERPRINT=off`, admin/profile/favourites pages (JS-built markup), admin settings (IP fallback). I can run `TestWalker` (`scripts/browser-tests/live-fake-user.js`) if asked.
2. **Audit areas never examined (code issues only):** network exposure (are internal services and MongoDB unreachable from outside Railway? needs Railway CLI read-only, owner OK), location trilateration/precision of "nearby" results, per-account login throttling (limits are per IP only), NoSQL/regex injection in user searches, innerHTML escaping in admin/profile/favourites, account-delete cleanup, venue ownership checks, registration abuse (no email check), CORS, PII in logs, `cargo audit`, CodeQL alerts (`.claude/codeql-alerts.md`, 2026-11-25), rate-limit values, 10 MB unauthenticated body buffering in the server proxy, runtime image `debian:bookworm-slim` not pinned by digest.
3. **Black-box pentest by a separate agent (owner's idea, not started, my answer was cut off):** yes, authorised testing of one's own app is allowed. Plan: the owner starts a NEW session without repo access; the orchestrator gives it a written brief: owner authorisation statement (owner is Biff, owns boom.up.railway.app and the Railway project), scope = https://boom.up.railway.app only, own test accounts only (not real users), no DoS/flooding, no attacks on Railway, third-party tile/IP services or other users, no data destruction, stop and report on any serious find, report to the orchestrator. The agent may still refuse; then the owner confirms ownership in that session. Findings come back to this session for fixing.
4. **Accepted/documented gaps:** page guards in the public server decode only (revoked token can open a page shell, never data); assertions valid 30 s after a revoke; service tokens have no audience (hmmly-auth can add one on request); no forward secrecy, no signatures, key swap before first contact invisible without safety number comparison; metadata visible to the server.
5. **Postponed by the owner:** human crypto review (during public beta), iOS Safari test (128 MiB Argon2: UNTESTED, say so), Reddit promotion.
6. **Before public testers:** privacy policy, Impressum, terms, 18+ notice, abuse/reporting; native-speaker review of de/th/vi/yue texts (incl. new `app.rate_limit.wait`, `settings.signout_all.*`, `admin.signout_user.*`).
7. **Library follow-ups:** hmmly-auth will add optional revocation AFTER this merge (owner agreed); once it ships, send it the measured per-request cost of the revocation lookup. hmmly-keys works ONLY on its own repo and will not review bbn code (owner rule); its priority is security.

## Owner decisions (do not re-litigate)
- Non-unique nicknames are intentional. Fix code issues, not usage/design choices.
- A contact's key never changes: pin + hard block, no "accept"; fingerprint panel optional (`KEY_FINGERPRINT`, default on). No recovery, no `OPAQUE_SERVER_SETUP` backup. All crypto text must say: reviewed by AI agents only.
- No legacy code or old keys anywhere (2026-12-02). Safari reload needing sign-in accepted. IP location fallback is an admin setting, default on.
- Work item by item, commit+push each; owner may postpone/reject; Railway changes only with the owner's OK; owner merges; PRs only when asked. Confirm before destructive/outward actions. Never print secrets.

## Agents (same owner, same team)
- hmmly-auth agent `session_012jdduD9V56Lc6J73yy2Mcv` (bbn pins v0.3.3); hmmly-keys agent `session_012jdduGCLJP6yepuhV55QxH` (vendored v0.3.0). Never edit a library from bbn; request via `send_message` (one self-contained message per topic, no thanks/received). My session: `session_012jdduFreNKaW1vv7Te5tXX`.

## How to work here
- Rust: `cd services && CARGO_TARGET_DIR=/tmp/claude-0/target-c cargo test --workspace`. Browser tests + local server: `scripts/browser-tests/README.md` (`run-local-server.sh`, `cookie_session_test.js`, `retry_after_test.js`, `csp_sweep.js`).
- Railway CLI: `npm install @railway/cli` in a scratch dir, `RAILWAY_TOKEN=proxy-injected` (connection resets: retry). Details: SESSION-ARCHIVE "Deployment (Railway)", `docs/deploy/railway.md` ("Keys"), `docs/hardening-next-steps.md`.
- Mutation-check every guard test (copy before restore, never `git checkout` a file with real changes). If a push is rejected after a merge: merge the remote tip, no force-push.
