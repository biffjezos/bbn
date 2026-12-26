# Session state (read first; keep under ~3 KB, history goes to SESSION-ARCHIVE.md)

**Updated:** 2026-12-25 · branch `claude/amazing-rubin-gt41gd` · https://boom.up.railway.app (Railway TEST env: DB wipeable, test accounts ok; deploys from `dev`) · my session `session_012jdduFVvSe3vK2UVgmAHN1`.

## State
- `dev` = d920653 (PR 159: all hmmly code from hmmly-security, merged 2026-12-26). Before it: 5e42ca6 (merged: PR 153 to 156; 155 lint fixes + CI jobs clippy/rustdoc/msrv/deny, 156 `approved` check `gate.yml`). PR 157 permission, 158 CodeQL fetch removed; `dev` is protected, auto-merge on.
- Model: api access grant `users.apiAccess`; tokens `ch` web|api; web cookie-only, api bearer-only; ONE session per account. Online = active within 5 min; the map needs online AND a recent location; venues always online.

## Next (owner's order: CodeQL first, only after their go; then venue managers)
1. CI standard (rg RULES.md + hmmly-ml ci.yml): step 1 merged; step 2 `unsafe_code = "forbid"`; step 3 pedantic + missing_docs crate by crate (auth-adapter last). No cargo audit job (gate).
2. CodeQL alerts: WAITS for the owner's go. The fetch workflow and alerts file are removed (public repo must not publish open alerts); get the alerts from the owner. #80-#89 are test placeholders (gate: dismiss as "used in tests"); the rest one request with fix or argument per alert; say whether `tests_opaque.rs` tests old-suite compatibility.
3. Venue managers show and behave like any user; only tiers decide (location-service uses `is_individual` for `is_registered`: fix).
4. Security code move: bbn (server AND browser clients) takes every hmmly crate from `hmmly-security` rev 3b7e83d (merged; bump Cargo `rev`s and `HMMLY_SECURITY_REF` in scripts/build-*-wasm.sh together). Still in bbn: handlers, DB stores, UI JS, roles/policy. `verify_flow_test.js` fails its profile-page step on dev too (#editNickname not visible), and `keys030_test.js` fails on dev too (DECRYPT_FAILED on W1).
5. Live checks after deploy need a new test password from the owner (never print it).

- Settings save fix (owner asked 2026-12-26: map zoom was never sent to the server): in gate review.

## Owner decisions (their words)
- No legacy code and no backwards compatibility, ever. One session per account. Venue manager max 10 venues. No password recovery. Bootstrap only (no inline styles). Railway changes only with OK.
- "The regression gate is the single source of truth for the workflow. It allows , holds or denies PR. And those are only granted if the build is successful with all CI flags and tools green." (2026-12-25)
- "You may push your work branch, open a PR once the gate allows it, and switch on auto-merge, without asking me each time. Never merge by hand." (2026-12-25)
- 2026-12-05: online means being active; one source of truth; map shows only online users with a recent location in the tier's vicinity.

## Agents and how to work
- Gate `session_012jdduDWB1b9aPiFfoZmQoM`: questions go to it. Commit, check, then request (branch, head, base, PR title/text, checks run/not run, deps/security). The local hook needs `git config gate.cleared <sha>` after its clearance; push by sha; no push while a PR is open. No new work without its word.
- Libraries `hmmly-security` `session_012jdduH6JvvsDcDjkCVsWWD` (merged auth/keys/verification): own their code.
- Rust: `cd services`, `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`, `-j2`; before a request: fmt, clippy `-D warnings`, test, doc, `cargo deny` 0.22.2. Mutation-check every guard test.
