# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-03 · branch `claude/amazing-rubin-gt41gd` is restarted from `dev` after every merge · https://boom.up.railway.app (Railway project = TEST environment: DB wipeable, no backward compatibility, test accounts allowed) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- Baselines: bbn `dev` 4d5a827 (PR 145, tree 2653dec); hmmly-auth v0.5.0 (dbeb3ef5); hmmly-keys v0.5.1 (0eacf123); hmmly-verification v0.1.0 (66d706eb, adopted). Rust is formatted (services/rustfmt.toml, CI runs `cargo fmt --check`); gate ratchets it.
- dev has: closed API, admin setup code, live human check (registration needs a pass, headshot always stored, first admin exempt while the app is closed with no admin), three session states (server lock, password-only unlock), api-user must be verified (login + every request; role assignment refuses unverified accounts), open WebSockets re-checked every 10 s, `session-state.js` page module, hmmly-auth v0.5.0, hmmly-keys v0.5.1 vendored. PRs 140-143 merged. PR 143 (app-v22) may not be deployed yet.
- Black-box probe 2026-12-03 (live, no account): scripts without browser headers get 403 WEBSITE_ONLY (header check only); with fake browser headers the gates hold (no token 401, register/finish without pass 403 VERIFICATION_REQUIRED, fake pass 401). Residual: a script with fake headers can get a GUEST cookie in Open mode and use guest routes (location/nearby, verify/session). Owner decision 2026-12-03: guests keep `location/nearby` (map for their 15 minutes); not urgent, see open work 4.

## Open work (priority order)
1. PR 145 (hmmly-verification v0.1.0 adopted, copied code deleted) is merged: owner tests registration with a new user after deploy. UNTESTED until then: MongoStore + `store::conformance::run` (no MongoDB in the sandbox), detector accuracy on real webcams. Follow-ups: `Zeroizing` for `AttestationKeys.signing_key_pkcs8`; `cargo deny` (bbn has no deny.toml); clippy step (add the clippy component in the same request).
2. Menu still renders from Auth hooks, not from `bbn:session-state`.
3. Live end-to-end of the state matrix and the api-user path after deploy (owner has no CLI; I run scripts in the sandbox with their OK).
4. TODO (owner 2026-12-03, not urgent): adaptive rate limiting. When the backend sees unusual traffic on an API route (guest routes first), the limits get stricter, and loosen again when it ends. Today's limits are fixed per IP.
5. Postponed by the owner (do not remind): native review of de/th/vi/yue texts, human crypto review, iOS Safari test, Reddit promotion. Before public testers: privacy policy, Impressum, terms, 18+ notice.
6. Done by the owner 2026-12-04: removed Railway vars `JWT_SECRET`/`SERVICE_SECRET` and the `api-user` tier (api-user is a role only). Older lists (audit areas, black-box pentest brief, architecture-scaling items) are in SESSION-ARCHIVE.md.
7. Model C (owner 2026-12-04): `api-user` is no longer a role. Script access = grant `users.apiAccess` (admin sets it on the website, registered AND verified only, any role) + token claim `ch` = web|api (strict, required). Web tokens: cookie only; api tokens: bearer only, token in the login answer (`channel:"api"`), no cookie. `/api/admin/*` is PERMANENTLY denied to api tokens (edge + every admin guard + tripwires). Step A (5 commits) built, with the gate. API probe 2026-12-04 found the logout gap; fixed (`proxy::logout`).
8. NEXT, each its own gate request: B session limit per channel (web: user 2, venue_manager 2, admin 3, unknown 1; api: 1 for every role; guests exempt; REFUSE at the limit; strict bool `endOldSessions` at login ends that channel's old sessions after the proof; slot docs `session_slots`, unique _id, store error = refuse; api token TTL constant, ask the owner; UI for endOldSessions must ship with B). C WebSocket ticket for api sessions (one-time, ~30 s, hash stored, atomic redeem, counts as the one api session; cookie Origin check stays). D UI: admin checkbox for the grant, tags [regular][venue manager][api access], verified icon, i18n.

## Owner decisions (do not re-litigate)
- 2026-12-03: server-side lock yes; unlock password only; lock checked on every request; first-admin camera exception kept; verification mandatory at registration only; api-user accounts must be verified (admin assigns the role); no mandatory verification for existing accounts.
- Non-unique nicknames intentional. Contact keys never change (pin + hard block). No legacy code. Crypto text says: reviewed by AI agents only. PRs to `dev` only when asked, owner merges, Railway changes only with owner OK, never print secrets.

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: send the diff before every push, wait for ALLOW, `git config gate.cleared <full sha>`, push; no amend/rebase after clearance.
- hmmly-auth `session_012jdduD9V56Lc6J73yy2Mcv`, hmmly-keys `session_012jdduGCLJP6yepuhV55QxH`, hmmly-verification `session_012jdduG3dBQu64b3n46uN7c`: own their libraries; bbn pins tags and cross-checks releases; one message per topic, no thanks.
- Rust: `cd services && cargo test --workspace`. Browser tests: `scripts/browser-tests/README.md`. Mutation-check every guard test (single mutation, compile errors mask failures).
