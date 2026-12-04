# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-04 · branch `claude/amazing-rubin-gt41gd` · https://boom.up.railway.app (Railway TEST env: DB wipeable, test accounts ok; deploys from `dev`) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- `dev` = cf086e0 (step B deployed). Stack on origin (base 82fa6e3): fd69a49 (steps D, venue cap 10, single account pool, compat cleanup) ← 7e87bc3 (step C authority side, gate ALLOW, pushed). Step C (ii) gateway/server 4a943ae (gate ALLOW, pushed) is the stack head; this docs/state commit is request (iii). No PR open yet (82fa6e3 web-TTL fix is on origin without a PR). PR rule: none before all steps are cleared, finished, committed and pushed; then I open it to `dev` and the owner merges.
- Model: api access grant `users.apiAccess`; tokens `ch` web|api; web cookie-only, api bearer-only; ONE session per account, a new login revokes the old one on either channel; script sockets open with a one-time 30 s ticket (`POST /api/auth/ws-ticket`, no Origin, first frame `{type:'auth',ticket}`).
- Mongo-only paths pinned by text tripwires only, never run: account_sessions, ws_tickets (atomic redeem, TTL), expiry_of, grant write. Step B staging checks 1-5 still open (owner decides).

## Next
1. Gate ALLOW for request (iii) → push → push notice → open the PR to `dev` (the owner merges); PR text (no personal data, no account emails) = residuals: sessions open at deploy live until token expiry (24 h web), drop old `session_slots` later; venue undo-delete failure gap; admin reassign pre-check only; script login ends web session and the reverse; de/th/vi/yue not natively reviewed; Mongo-only paths (parallel redeem, 30 s expiry, new login kills ticket, TTL index); stale `bbn_token`/`bbn_meet` keys not cleaned. Subscribe to PR activity; send the merge sha to the gate.
2. After deploy: live API test with the owner's test account (venue_manager, channel `api`, OPAQUE via `ui/scripts/opaque-client` WASM): add 10 real Munich venues (`POST /api/manager/venues` venueName 2-64, fixedLat, fixedLon, address; `PUT /api/manager/venues/{id}` description, hours only if sourced; OSM coordinates). Report each server response to the owner. NEVER print the password (given in chat). The owner then changes the api access.
3. Queued gate requests: hmmly-verification v0.1.1 (d8ce200c), hmmly-auth v0.6.0 (123ddf65; breaking `authenticate_session`).
4. Follow-ups: cargo deny, clippy, Zeroizing for `AttestationKeys.signing_key_pkcs8`, menu from `bbn:session-state`, adaptive rate limiting.
5. Postponed (do not remind): native review de/th/vi/yue, human crypto review, iOS Safari, Reddit. Before public testers: privacy policy, Impressum, terms, 18+.

## Owner decisions (2026-12-04, their words)
- No legacy code and no backwards compatibility, ever (owner, 2026-12-04). One session per account, new login revokes the old; rate limits unchanged. Venue manager max 10 venues. No password recovery (inactive accounts are deleted, re-register). "No PR before all steps are cleared, finished, committed and pushed."
- Earlier: server lock, password-only unlock, verification at registration only, non-unique nicknames, contact keys never change, PRs to `dev` only when asked, Railway changes only with OK, Bootstrap only (no inline styles).

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: diff text + full sha before every push (<64 KiB per message), wait for ALLOW, `git config gate.cleared <sha>`, push by sha, push notice; no amend/rebase after clearance.
- hmmly-auth `session_012jdduD9V56Lc6J73yy2Mcv`, hmmly-keys `session_012jdduGCLJP6yepuhV55QxH`, hmmly-verification `session_012jdduG3dBQu64b3n46uN7c`: own their libraries; pin tags, cross-check; one message per topic.
- Rust: `cd services && cargo test --workspace`. Mutation-check every guard test (one mutation at a time).
