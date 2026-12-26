# Browser tests (Playwright, headless Chromium)

Not part of CI: they need Chromium (`require('playwright')` works in the Claude sandbox) and, for some, the local server. Run from anywhere:
`node scripts/browser-tests/<name>.js`; each prints PASS/FAIL lines and exits non-zero on failure.

| Script | What it checks | Needs |
|---|---|---|
| `worker_b1.js` | crypto worker against the real hmmly-keys wasm: wrap/unlock, wrong password/account/key, NFC, rewrap, message binding (reflect, relabel, downgrade, tamper) | nothing (serves `ui/` itself) |
| `pins_test.js` | `key-pins.js`: first/same/changed/invalid keys, verified pins, fingerprint, `KEY_FINGERPRINT` meta switch | nothing |
| `pins_wiring_test.js` | `messages.js` goes through the pin check (fetch stubbed) | nothing |
| `geo_fallback_test.js` | IP location fallback only when the admin setting allows it | nothing |
| `retry_after_test.js` | `Retry-After` on 429: parsing, guest retry wait (3 s, default 2 s, max 10 s) | nothing |
| `app_gate_test.js` | the four app states in the browser: admin-code field, closed notice, forced logout on APP_CLOSED | `cargo build -p server` |
| `profile_test.js` | own and other users' profile pages render, spinner centred on laptop and phone | `cargo build -p server` |
| `crypto_persist_test.js` | the unlocked key survives a page change (a browser ends the shared worker with its page) and is gone after lock, logout, a new sign-in and the 2 hour limit; what is stored is a non-extractable key and never the export key or password. Real `crypto.js`, shared worker, IndexedDB, navigations | nothing |
| `headshot_worker_test.js` | the headshot sealing in the crypto worker with the real wasm: key derived from the account key (never stored), only the owner opens it, bound to the account, apart from the account key, gone after lock / failed unlock / logout | nothing |
| `verify_proof_test.js` | the key proof check in `verify-channel.js` against REAL attestation tokens (made by `cargo run -p bbn-auth --example attest_fixture`, regenerated each run): the valid proof opens the channel, every other session/challenge/key/audience/signer/tamper/expiry is refused, no pinned key means no channel | `cargo` (builds the example) |
| `lock_flow_test.js` | the three states on the page: `Api.reauth` (no email, no password sent, wrong password never reaches the worker), lock tells the server, unlock = reauth then worker then key, `SESSION_LOCKED` opens the dialog | nothing |
| `verify_channel_test.js` | `verify-channel.js` with the real hmmly-keys v0.5.1 wasm: frames sealed like the page does, opened like the service does, bindings to session/count/position, no channel without a verified key proof. `FIXTURE_OUT=<file>` writes a fixture sealed by the page code; copy it over `core/tests/fixtures/js_sealed_frames.json` in a checkout of the pinned hmmly-verification tag and run its channel test (agreed for v0.1.0). | nothing |
| `verify_flow_test.js` | live camera flow of the Verify identity modal with a fake camera and a stubbed service and crypto module: countdown, 22 JPEG frames (size, dimensions), camera off before the upload, pass and every failure reason, 429/503/SESSION_GONE, abort on close or hidden page, no CSP violations | `cargo build -p server` |
| `favourites_first_paint_test.js` | the favourites page shows the loading circle first, never the login prompt before sign-in is known (source checks) | nothing |
| `settings_prefs_test.js` | the settings page saves map zoom and favourite pins on the account and shows the account's values; a failed save says so (real server binary + stub gateway) | `cargo build -p server` |
| `meet_test.js` | tracked people (compass) stored per account, survive logout/login, never shown to another account | nothing |
| `cookie_session_test.js` | Step 10 and the closed API (health open, website-only, api-channel bearer, admin API web-only): token only in an HttpOnly cookie, `/api/session`, CSRF refusals, logout (real server binary + stub gateway) | `cargo build -p server` |
| `keys030_test.js` | hmmly-keys v0.3.0 vectors W1/W7, re-wrap flags, timing | a clone of hmmly-keys: `HMMLY_KEYS_DESIGN_B1=<clone>/docs/design-b1.md` |
| `reg_key_test.js` | `register_finish_with_key` export key equals the login export key | `HARNESS=<path of the built bbn-auth example opaque_harness>` |
| `style_shots.js` | screenshots of every page and modal (before/after comparison) and `style-src` violations; `OUT=dir node style_shots.js` | the local server (below) |
| `csp_control.js` | positive control: the browser refuses an injected style attribute and `<style>` element | the local server |
| `csp_sweep.js` | every page loads under the enforced CSP without violations | the local server |
| `live-fake-user.js` | **production tool**: registers/logs in the fake test user `TestWalker` on the live site, holds the location socket and answers messages. Needs `CREDS_FILE` (0600, never printed or committed), `LOGIN_ONLY=1` to reuse an account, `DURATION_MIN`. Do not run without the owner's OK. | the live site |

Local server for the page checks: `cargo build -p server` (in `services/`, e.g. `CARGO_TARGET_DIR=/tmp/claude-0/target-c`), then `scripts/browser-tests/run-local-server.sh` (port 8099, CSP enforce, fake token secret `x`).
Before/after pixel comparison: run `style_shots.js` twice with different `OUT`, compare with Pillow/numpy (threshold: channel sum > 24).
