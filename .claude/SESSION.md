# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-05 · branch `claude/amazing-rubin-gt41gd` · https://boom.up.railway.app (Railway TEST env: DB wipeable, test accounts ok; deploys from `dev`) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- `dev` = bf0ad0b (PR 149: steps B, C, D merged and deployed; live test passed, 10 Munich venues exist). On origin, no PR open (owner has not asked): 7ba240e (hmmly-verification v0.1.1), dd1980a (hmmly-auth v0.6.0 + hmmly-verification v0.1.2), 707bf9d (script login answer no longer truncated), 1b0f9a5 (online = active). Gate baseline stays bf0ad0b until the owner merges.
- Model: api access grant `users.apiAccess`; tokens `ch` web|api; web cookie-only, api bearer-only; ONE session per account; script sockets open with a one-time 30 s ticket (`POST /api/auth/ws-ticket`).

## Next
1. Online = active (owner, 2026-12-05) is on origin as 1b0f9a5 (gate ALLOW after the owner confirmed directly that no user action hides presence for now; a hide-presence feature, if wanted later, needs its own gate request and "hidden" must hold in every reader). Design: authority writes `activity` (one doc per registered account, 1 write/min, passive socket re-check never counts); `common::activity` is the only reader rule (5 min window, venues and caller always online). Needs a staging check on a real MongoDB (indexes, upsert).
2. PR to `dev` only when the owner asks. PR text (no personal data): residuals = sessions open at deploy live until token expiry, `session_slots` to drop later, venue undo-delete gap, admin reassign pre-check only, Mongo-only paths (parallel redeem, 30 s expiry, TTL indexes), stale `bbn_token`/`bbn_meet` keys, activity collection starts empty at deploy.
3. Ask the owner (once): rotate the test account password (a masking slip printed part of a token response); remove `nominatim.openstreetmap.org` from the Default environment's allowed hosts?
4. Follow-ups: venue description/openingHours have no length limit, cargo deny, clippy, Zeroizing for `AttestationKeys.signing_key_pkcs8`, menu from `bbn:session-state`, adaptive rate limiting, staging checks step B/C.
5. Postponed (do not remind): native review de/th/vi/yue, human crypto review, iOS Safari, Reddit. Before public testers: privacy policy, Impressum, terms, 18+.

## Owner decisions (their words)
- No legacy code and no backwards compatibility, ever. One session per account. Venue manager max 10 venues. No password recovery. "No PR before all steps are cleared, finished, committed and pushed."
- 2026-12-05: online means being active, independent of the channel and of a location; one source of truth, no duplicates; later maybe an "idle" state.
- Earlier: PRs to `dev` only when asked, Railway changes only with OK, Bootstrap only (no inline styles).

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: diff text + full sha before every push (<64 KiB), wait for ALLOW, `git config gate.cleared <sha>`, push by sha, push notice; no amend/rebase after clearance.
- Libraries `hmmly-auth` `session_012jdduD9V56Lc6J73yy2Mcv`, `hmmly-keys` `session_012jdduGCLJP6yepuhV55QxH`, `hmmly-verification` `session_012jdduG3dBQu64b3n46uN7c`: own their code; pin tags, cross-check.
- Rust: `cd services && cargo test --workspace --locked -j2` with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0` (disk is small). Mutation-check every guard test.
