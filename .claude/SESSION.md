# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-05 · branch `claude/amazing-rubin-gt41gd` · https://boom.up.railway.app (Railway TEST env: DB wipeable, test accounts ok; deploys from `dev`) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- `dev` = 2215e25 (PR 152 merged: favourites needs no LOC_SERVICE_*; before that PR 151 merged: map online+location rule, world view, hand bearing, marker popup with actions, venue text limits, dead code removed, venues that switched messages off refused server-side; gate baseline). No PR open. Branch restarted from dev.
- Model: api access grant `users.apiAccess`; tokens `ch` web|api; web cookie-only, api bearer-only; ONE session per account; script sockets open with a one-time 30 s ticket. Online = active within 5 min (`common::activity`, written only by the authority); the map needs online AND a recent location; venues always online.

## Next
1. Owner gives the NEW test password after deploy (never print it); then live check: venue colour, world view, hand, popup actions, map rule, online status; staging check of the `activity` indexes/upsert on a real MongoDB.
2. Open offers to the owner: rewrite docs/guide (old Node/Jekyll layout, bcrypt mention); `LOC_SERVICE_*` on the live favourites service: the owner deletes them after the deploy. Hide-presence feature only if asked (own gate request).
3. Follow-ups: sex colours in map.js into colours.css; nearby cap before online filter; cargo deny, clippy, Zeroizing for `AttestationKeys.signing_key_pkcs8`, menu from `bbn:session-state`, adaptive rate limiting.
4. Postponed (do not remind): native review de/th/vi/yue, human crypto review, iOS Safari, Reddit. Before public testers: privacy policy, Impressum, terms, 18+.

## Owner decisions (their words)
- No legacy code and no backwards compatibility, ever. One session per account. Venue manager max 10 venues. No password recovery. "No PR before all steps are cleared, finished, committed and pushed."
- 2026-12-05: online means being active, independent of the channel and of a location; one source of truth, no duplicates; later maybe an "idle" state. Map: only online users with a recent location within the tier's vicinity; search and favourites show every account as online or offline. Nominatim stays in the allowed hosts. Remove dead code. Add length limits for venue texts.
- Earlier: PRs to `dev` only when asked, Railway changes only with OK, Bootstrap only (no inline styles).

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: diff text + full sha before every push (<64 KiB), wait for ALLOW, `git config gate.cleared <sha>`, push by sha, push notice; no amend/rebase after clearance.
- Libraries `hmmly-auth` `session_012jdduD9V56Lc6J73yy2Mcv`, `hmmly-keys` `session_012jdduGCLJP6yepuhV55QxH`, `hmmly-verification` `session_012jdduG3dBQu64b3n46uN7c`: own their code; pin tags, cross-check.
- Rust: `cd services && cargo test --workspace --locked -j2` with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0` (disk is small). Mutation-check every guard test.
