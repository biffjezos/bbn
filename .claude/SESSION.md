# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-05 · branch `claude/amazing-rubin-gt41gd` · https://boom.up.railway.app (Railway TEST env: DB wipeable, test accounts ok; deploys from `dev`) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- `dev` = 62805d1 (PR 150 merged: libraries, login-answer fix, online = active, venue colour; gate baseline). On origin, no PR open (owner has not asked): 04fbaf8 (map shows only online accounts with a recent location), a8bf673 (world view, fly-in), 0f6798d (hand follows the drawn line), 2320553 (marker profile popup). Local (gate requests next): venue text limits, dead pin modal removal, unused code (is-mutual chain, warnings), docs.
- Model: api access grant `users.apiAccess`; tokens `ch` web|api; web cookie-only, api bearer-only; ONE session per account; script sockets open with a one-time 30 s ticket (`POST /api/auth/ws-ticket`). Online = active within 5 min (`common::activity`, written only by the authority); the map needs online AND a recent location; venues always online.

## Next
1. Gate requests for the local commits (limits, dead pin modal, unused code, docs), then push; PR to `dev` only when the owner asks (it would carry everything above). PR residuals (no personal data): `activity` starts empty at deploy, sessions open at deploy live until token expiry, `session_slots` to drop later, venue undo-delete gap, admin reassign pre-check only, Mongo-only paths (activity indexes and upsert, ticket redeem, TTL), stale `bbn_token`/`bbn_meet` keys, `LOC_SERVICE_URL` unused by favourites.
2. Owner will send a new test password (the old one must be rotated); then a live check of venue colour, world view, hand, popup, map rule. Never print it.
3. Open questions to the owner (asked once): actions in the marker popup (message, favourite, profile, block); hide-presence feature (needs its own gate request, hidden must hold in every reader).
4. Follow-ups: docs/guide still describes the old Node/Jekyll layout (structure, env, deployment, local dev): rewrite; sex colours in map.js into colours.css; cargo deny, clippy, Zeroizing for `AttestationKeys.signing_key_pkcs8`, menu from `bbn:session-state`, adaptive rate limiting, staging checks.
5. Postponed (do not remind): native review de/th/vi/yue, human crypto review, iOS Safari, Reddit. Before public testers: privacy policy, Impressum, terms, 18+.

## Owner decisions (their words)
- No legacy code and no backwards compatibility, ever. One session per account. Venue manager max 10 venues. No password recovery. "No PR before all steps are cleared, finished, committed and pushed."
- 2026-12-05: online means being active, independent of the channel and of a location; one source of truth, no duplicates; later maybe an "idle" state. Map: only online users with a recent location within the tier's vicinity; search and favourites show every account as online or offline. Nominatim stays in the allowed hosts. Remove dead code. Add length limits for venue texts.
- Earlier: PRs to `dev` only when asked, Railway changes only with OK, Bootstrap only (no inline styles).

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: diff text + full sha before every push (<64 KiB), wait for ALLOW, `git config gate.cleared <sha>`, push by sha, push notice; no amend/rebase after clearance.
- Libraries `hmmly-auth` `session_012jdduD9V56Lc6J73yy2Mcv`, `hmmly-keys` `session_012jdduGCLJP6yepuhV55QxH`, `hmmly-verification` `session_012jdduG3dBQu64b3n46uN7c`: own their code; pin tags, cross-check.
- Rust: `cd services && cargo test --workspace --locked -j2` with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0` (disk is small). Mutation-check every guard test.
