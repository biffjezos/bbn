# Hardening walk-through: status, rollout plan, and the two big steps left (9 and 10)

Handoff document: everything needed to continue without the conversation. Owner rules for this walk-through: one step at a time,
commit after each step, ONE PR for a group of steps, the owner may postpone or reject any step, **production (Railway) changes only with the
owner's OK, one at a time**, code issues are fixed, design/usage choices (for example non-unique nicknames) are not changed.
Review status wording stays everywhere: the crypto code was reviewed by AI agents only.

## 1. Status

| # | Step | State |
|---|---|---|
| 1 | Containers: pinned builder (`rust:1.97.0-bookworm@sha256`), `rust-toolchain.toml` 1.97.0, run as uid 10001 | code in PR #130 |
| 2 | Per-service Ed25519 service-token keys (`SERVICE_PUBLIC_KEYS`, `SERVICE_TOKEN_SIGNING_KEY`, `SERVICE_TOKEN_LEGACY_HS256`) | code in PR #130, **Railway rollout not started** |
| 3 | Signed 30 s gateway identity per service (`GATEWAY_ASSERTION_*`, `GATEWAY_IDENTITY_HEADERS`) | code in PR #130, **Railway rollout not started** |
| 4 | Only the authority issues tokens (users service no longer does); Ed25519 user tokens (`USER_TOKEN_*`) | code in PR #130, **Railway rollout not started** |
| 5 | Gateway limits on the library throttle (`bbn_auth::IpLimiter`), fix: settings refresh reset all counts each minute | code in PR #130 |
| 6 | HttpOnly `bbn_tok` | done in step 10 |
| 7 | No inline styles (`style-src 'self'`, `ui/styles/utilities.css`) | code in PR #130 |
| 8 | `SELF_PROMOTION_GUARD` on by default, strict parsing, last admin cannot delete the account | code in PR #130 |
| 9 | `Retry-After` on the gateway's 429 answers | code in PR #130 |
| 10 | Cookie-only session (token only in an HttpOnly cookie) | code in PR #130 (design: owner 2026-12-02, section 4) |

## 2. Railway rollout of steps 2-4 (after PR #130 is merged AND deployed; owner said: rollout when steps 1-8 are done)

Details and exact order: `docs/deploy/railway.md` (sections "Service-token keys", "Gateway identity assertions", "User-token keys"). The decision taken:
**gradual** (old and new accepted side by side, then the old switched off), never a one-shot cut-over. Summary:
- Generate keys here, never print a private key: `cargo run -p bbn-auth --example keygen -- <dir> <kid>` (prints only the public `kid:base64` line, writes `<kid>.private.b64` mode 0600), set with `railway variable set NAME --stdin --service X < file`, delete the file.
- Step 2 keys: ids `gateway`, `location`, `messages`, `favourites` (key id = service name). Public list on the receivers first, then each signer's own private key, then (after checking) `SERVICE_TOKEN_LEGACY_HS256=off` on the receivers.
- Step 3 key: id `gw1`. Public key on the six receivers AND the gateway FIRST, then the private key on the gateway only, then `GATEWAY_IDENTITY_HEADERS=off` on the receivers. A service without the public key refuses assertions (no fallback to headers).
- Step 4 keys: id `k1`; public keys on ALL services, signing key on the authority only, after 24 h `USER_TOKEN_LEGACY_HS256=off`, then `JWT_SECRET` is only a legacy leftover.
- Between every step: log in, register, send a message both ways, location, favourites, admin pages, password change (then log in again).
- Keep `.railway/railway.ts` in step: `config apply` DELETES variables it does not list. Add each new variable there when it is set (public keys can be literals, private keys `preserve()`d).
- How to use the Railway CLI and the IaC: `.claude/SESSION-ARCHIVE.md`, section "Deployment (Railway)" (CLI via `npm install @railway/cli`, `RAILWAY_TOKEN=proxy-injected`; the project token is in the credential store for host `backboard.railway.com`).
- `SERVICE_SECRET` stays required to start even after the legacy switch-off; making it optional is a small code change for later.

## 3. Step 9: `Retry-After` on 429 answers (medium, mechanical, about 60 call sites)

Goal: when the gateway refuses a request for rate-limit reasons it says how long to wait (HTTP `Retry-After` in whole seconds, at least 1), and the app uses it.

Where things are today:
- `services/auth-adapter/src/limiter.rs`: `IpLimiter::admit(ip) -> bool`. The library's `Throttle::admit` already returns `Decision::Limited { retry_after }`; the wrapper throws it away. Store full / store error = refuse (fails closed).
- `services/gateway/src/rate.rs`: `check_lim(lim, ip) -> bool` (async), `retune`, `live_lim`; WS per-user send buckets `ws_check_send` (separate, in-process).
- `services/gateway/src/proxy.rs`: `rate_limited()` returns `429 {"error":"Too many requests."}` with no header.
- `services/gateway/src/handlers.rs`: 58 call sites of the form `if !check_lim(&s.lim_xxx, real_ip(&headers)).await { return rate_limited(); }` (`msg_send` has two limiters).
- `services/server/src/proxy.rs` forwards all non-hop-by-hop response headers, so `Retry-After` reaches the browser unchanged (the browser only talks to the server).
- App: `ui/scripts/lib/api.js` `apiFetch` builds the error (`err.status`, `err.data`); `ui/scripts/lib/auth.js` `initGuest` retries once after a fixed 2000 ms on 429 and else calls `Auth.onRateLimited` (`showRateLimitBanner` in `ui/scripts/boomboom.js`). Translated texts: `i18n/*/messages.toml` (`errors.too_many_attempts.error` and the banner key; five languages: en, de, th, vi, yue; the agent writes de/th/vi/yue, they need native review).

Plan (one commit):
1. Adapter: `IpLimiter::admit` returns `Result<(), Duration>` (or an enum): `Limited` carries the library's `retry_after` (rounded up to whole seconds, min 1); store full/error => a fixed short wait (document the value). Update `tests_limiter.rs` (wait is within the window and decreases, >= 1 second).
2. Gateway: `check_lim` returns `Result<(), u64>`; `rate_limited(wait_secs)` sets `Retry-After` and body `{"error":"Too many requests.","code":"RATE_LIMITED","retryAfter":n}`. Mechanical edit of the 58 sites (the compiler finds every one). WS send limit may mention the seconds in its `send:error` text (optional).
3. App: `apiFetch` reads `Retry-After` on 429 into `err.retryAfter` (clamp 1..120); `initGuest` waits `min(retryAfter, 10)` s instead of 2 s (once); the banner shows the wait if it fits the existing text (add a `{seconds}` placeholder in all five languages, keep the key-coverage and markup tests green).
4. Tests: HTTP-level test that a limited response carries a numeric `Retry-After >= 1`; unit tests above; a Playwright test (`scripts/browser-tests/`) that stubs a 429 with `Retry-After: 3` for the guest call and checks the retry waits about 3 s (and 2 s default without the header).
Pitfalls: refused requests must stay uncounted (library behaviour, do not change); keep the fail-closed rule; do not add `style=` attributes (guard test) and use `d-none`/`classList` for show/hide; JS-built HTML needs defined `u-*` classes.

## 4. Step 10: cookie-only session (large redesign; owner gave the go on 2026-12-02 by planning to merge after steps 9-10; settle the open design points with the owner first)

Why: making `bbn_tok` HttpOnly alone gains nothing, because the same token sits in `sessionStorage` and in JavaScript. Real protection against a script injected into the page needs the token to exist only in an HttpOnly cookie. The CSP (enforced, no inline script/style) is the current mitigation.

Inventory of what reads or holds the token today (all must change):
- `ui/scripts/lib/auth.js`: `_token`, `sessionStorage` key `bbn_token`, JS-set cookie `bbn_tok` (`setBbnCookie`/`clearBbnCookie`), `getToken()`, `parseJwt`, `getTier()`, `refreshToken()`, `handOverSession(exportKey, token)` (takes the account id from the token for the crypto worker), login/register/guest flows.
- Callers of `Auth.getToken()` that parse claims (`sub`, `tier`, `role`, `account_type`): `ui/scripts/boomboom.js`, `admin.js` (lines ~13, 20), `lib/settings.js`, `lib/profile.js`, `lib/favourites.js` (lines ~27, 42), `lib/messages.js` (`getMyId`), `lib/api.js` (`changePassword`, and the `Authorization` header in `apiFetch`), `lib/geo.js` and `lib/messages.js` (WebSocket first message `{type:'auth', token}`). Known latent bug to fix on the way: `admin.js` and `favourites.js` decode the token payload with plain `atob`, which fails for base64url characters (`messages.js` was fixed); `/api/session` removes the need.
- Server (`services/server`): `guards.rs` reads the cookie for the page guards (already fine with HttpOnly); `proxy.rs` `proxy_api` (forwards every header) and `proxy_ws`/`tunnel_ws` (tunnels frames unchanged).
- Gateway WebSocket handlers (`services/gateway/src/ws.rs`) expect the FIRST client message `{type:'auth', token}`.

Design sketch (decide the open points with the owner first):
1. Login/register: the server's proxy adds `Set-Cookie: bbn_tok=...; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=<exp>` for `/api/auth/login/finish`, `/api/auth/register/finish` (and the guest token), and strips `token` from the JSON body (non-secret fields stay: nickname, sex, tier, role, accountType, plus `userId`). Logout: new server endpoint `POST /api/auth/logout` clears the cookie (JS cannot clear an HttpOnly cookie).
2. API calls: the browser sends the cookie; the server's `proxy_api` turns it into `Authorization: Bearer` for the gateway when the request has none. CSRF: SameSite=Strict plus a required custom header (for example `X-Requested-With: bbn`) and an `Origin`/`Sec-Fetch-Site` check on non-GET requests; add tests (cross-origin POST refused).
3. WebSockets: the browser cannot add headers; the server's `tunnel_ws` rewrites the client's first `{type:'auth'}` message to include the token from the cookie (the JS sends no token).
4. Claims for the UI: new `GET /api/session` (served by the server from the cookie token, non-secret claims only: sub, role, tier, accountType, exp) loaded at boot into `Auth`; `getTier()`, `getMyId()` and the other claim readers use it; `handOverSession` takes the account id from the login/register response body or `/api/session`.
5. Remove `sessionStorage` token, `refreshToken`, the JS cookie code; password change and admin self-edit already return no token; `TOKEN_REVOKED` handling stays (401 -> logout).
6. Tests: `document.cookie` and storages contain no token after login (Playwright); API/WS/admin/profile/messages/favourites/geo flows still work; CSRF test; service worker still fine; every `getToken` caller gone (guard test).
Effort: large (about 15 files, server + gateway + app), do it in sub-steps with a commit each and a local-server browser test per sub-step. The owner may reject it.

## 5. Facts worth remembering (learned the hard way)
- Disk allowance ran out once (linker "Bus error"): `rm -rf /tmp/claude-0/target-c/debug/incremental` frees ~16 GB; delete old scratch target dirs.
- Do not run `git checkout <file>` to "undo" a test mutation while the file has uncommitted real changes (it reverted a Dockerfile once): copy the file to `/tmp/claude-0/` first and restore from the copy.
- Every guard test was checked by a mutation (put the bad thing back, see it fail, restore). Keep doing that.
- A `ServiceTokenCache` keeps one token per service name; one cache per service.
- Docker is not available in the sandbox: image builds are only verified by the first Railway deploy.
- Local pages/CSP checks: `scripts/browser-tests/README.md` (local server script, screenshot comparison, CSP positive control).
