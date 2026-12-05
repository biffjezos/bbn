# Session states: one model for all libraries (design proposal, 2026-12-03)

> **Status:** DECIDED by the owner (2026-12-03: A server-side lock yes, B password-only unlock, C live Railway project is the test environment). IMPLEMENTED (2026-12-03) on branch claude/amazing-rubin-gt41gd with hmmly-auth v0.5.0 and hmmly-keys v0.5.0; see "Implementation status" at the end. Written, like the code, by AI agents only; no human review.

## The three states

A person is in exactly one of three states. The state is **derived from two facts that can be checked**, never kept as a flag that can drift:

- **F1 session**: a valid session cookie (signature, expiry, token version and revocation are checked by the server).
- **F2 key**: the account's private key is available in the browser and has not expired.

| State | F1 | F2 | What works |
|---|---|---|---|
| **logged out** | no | no | public pages, guest |
| **locked** | yes | no | nothing that needs the key: no reading or sending of messages. Everything else the server allows to a session |
| **logged in** | yes | yes | everything |

## Transitions

| From | Event | To | How |
|---|---|---|---|
| logged out | login (email + password) | logged in | OPAQUE login; its login secret opens the wrapped key |
| logged in | inactivity, tab hidden, explicit lock, key expiry, browser restart | locked | F2 destroyed everywhere (memory and storage) |
| locked | **unlock (password only)** | logged in | password re-authentication against the server **on the existing session** (OPAQUE re-login for the session's own account: the person does not type the email); the fresh login secret opens the key |
| any | logout | logged out | server revokes the token; F1 and F2 destroyed |
| any | session expiry or revocation by the server | logged out | detected at the next request or page load |

## Rules

1. **One owner of the state.** One module computes the state at every page load and owns every transition; it emits one event. The menu, the lock dialog, messages and the profile only *render* it. (Today each part decides alone: the menu said "logged out" while the app kept working.)
2. **F2 never outlives inactivity.** Its expiry is stored with it and checked when it is read; timers only make the page react sooner. A tab the browser froze or closed cannot keep the key alive.
3. **Nothing secret is stored except the unlocked key, as a non-extractable key with its expiry.** The login secret (OPAQUE export key), the password and derived keys exist only during a login or unlock.
4. **Locked is always recoverable with the password alone**, after a reload, in a new tab, after a browser restart. There is no state in which a password cannot help.
5. **The server knows about the lock** (decision A below): a locked session is marked on the server, and the endpoints that deliver or accept message content refuse a locked session.
6. **Every transition has an end-to-end test on a real database**, from every starting state, including reload, new tab, closed browser and frozen tab. A change to any of these flows does not merge without it.

## Who provides what

- **hmmly-auth**: re-authentication on an existing session (OPAQUE login bound to the session's account), an authentication time (`auth_time`) with a maximum age, and the session lock mark.
- **hmmly-keys**: one unlock call (password + login secret to key), explicit wipe, no state beyond the call.
- **bbn services**: the authority gets `/auth/reauth/start|finish` and `/auth/lock`; the services that handle message content refuse a locked session.
- **The page**: a single `session-state` module; the crypto worker only holds the key.

## What is wrong today (why the recent reports happened)

1. Unlock needs the login secret, which lives only in the shared worker's memory. A browser ends that worker at every page change or reload (verified in Chromium), so a person was sent to "sign in again" at every page. The kept key added in PR 138 is a **patch** on this, not the design; with this model it shrinks to the expiring key copy in rule 2.
2. No single owner of the state: `lock.js`, `auth.js`, `boomboom.js` and `crypto.js` each keep their own idea of it.
3. The lock is only a client-side screen; the server cannot tell a locked session from an active one.
4. None of these flows can be tested end to end in the development sandbox (no database), so regressions reach production.

## Order of work

0. A real end-to-end test environment (a database I may run locally, or a separate staging project).
1. The owner decides this document.
2. Requests to the library agents (hmmly-auth, hmmly-keys).
3. Implementation behind the tests; the 2-hour/idle patch is replaced by the model above.
4. The full transition matrix passes before any merge.

## Decisions taken (owner, 2026-12-03)

- **A. Server-side lock: YES.**
- **B. Unlock: password only**, by re-authentication on the existing session (confirmed by the owner). Alternatives (passkey, PIN, no unlock) are not planned.
- **C. Test environment:** the current Railway project IS the testing environment. The database may be wiped at any time, no backward compatibility is needed (no migrations, no legacy paths), and test accounts may be created and deleted on it.

## Decisions for the owner (history of the question)

- **A. Server-side lock (rule 5):** yes (recommended) or client-only lock.
- **B. Unlock by password re-authentication on the existing session (rule 4):** yes (recommended). It replaces "sign in again" and needs the library work above.
- **C. The test environment (order of work, step 0):** which option.

## Implementation status (2026-12-03)

- **hmmly-auth v0.5.0** pinned. `session_states` collection (one document per token id, `revoked` | `locked`, TTL index): ONE lookup per request answers both. Only the authority writes it (`SessionStates` in `services/auth-adapter`).
- **Authority** (gateway only): `POST /auth/lock`, `POST /auth/reauth/start`, `POST /auth/reauth/finish` (password proven again for the session's own account; fresh token with the same id and a new `auth_time`; the unlock write comes after the proof and after the token was issued). Logout is allowed for a locked session. `/authority/verify` (the gateway's check) answers 403 `SESSION_LOCKED` for a locked session, so everything behind the gateway is refused. Only two policies opt in to locked sessions (guard test).
- **Session state lifetime**: a state is remembered for `MAX_USER_TOKEN_TTL_SECS` (30 days, the cap every issued token lifetime is clamped to), counted from when the state is written, NOT from the presenting token's expiry: a re-authentication keeps the token id with a fresh lifetime, so an older token's expiry would let a revoked or locked session come back.
- **Gateway / server**: `/api/auth/lock`, `/api/auth/reauth/start|finish` (the finish answer's token goes into the cookie like a login).
- **Page**: `lock()` also locks on the server; unlock = `Api.reauth(password)` (OPAQUE login without the email) then the worker opens the key with the fresh login secret; a 403 `SESSION_LOCKED` opens the password dialog (`bbn:session-locked`). Test: `scripts/browser-tests/lock_flow_test.js`.
- **Known limits**: an already open WebSocket is closed within about 10 s of a server-side lock (see below; new connections are refused at once). Services behind the gateway see a lock only when the gateway authenticates again (assertions live up to 30 s). Nothing locks the server session when a tab is closed or frozen (the kept key still expires by itself, and message content is ciphertext only). The full end-to-end matrix against the live test environment can only run after the owner merges and Railway deploys; until then the browser tests use stubs. Rule 1: `ui/scripts/lib/session-state.js` now owns the page state (`out` derived from Auth, `locked`, `in`) and fires one `bbn:session-state` event per change; `lock.js` keeps the timers and the dialog and goes through it, and asking for the password for a merely closed key (`requireUnlocked`) no longer counts as a locked session. The menu still renders from the Auth hooks, not from the event yet.

Open WebSockets (2026-12-03): the gateway re-asks the authority every 10 s for each open socket; a lock closes it with 4003, a logout or revocation with 4001, and nothing sent after that is processed. A script (api channel) session needs the API grant (`users.apiAccess`) AND a verified account (`users.verifiedAt`, set only from a consumed camera pass): checked at login and on every request (403 `API_ACCESS_REQUIRED` / `ACCOUNT_NOT_VERIFIED`), so clearing either ends the account's script sessions at their next request and leaves its website sessions alone. An admin sets the grant only on a verified, registered account (409 otherwise). The rule and the code live once in `bbn_auth::verified`. No other role is asked to verify after registration.

**Known limit of the socket check:** while the authority cannot be reached the check answers "unavailable" and the socket stays open (nobody is cut off for an outage), so a lock or revocation cannot close a socket during an outage. In normal operation a lock closes an open socket within about 10 s, and the services behind the gateway can lag another 30 s (assertions).

## First-admin camera exception (owner, 2026-12-03)

The live-human camera check is waived in exactly one case: the app is closed with no admin (gate state SetupOpen) and
the correct `ADMIN_SETUP_CODE` was given. A closed app issues no guest tokens, so nobody could start a check, and the
setup code is the proof. Every other registration follows the verification mode. A guard test in
`authority-service/src/auth.rs` pins that the exemption flag is set in that one place only.

Tokens issued before the 30-day lifetime clamp are not covered by it (test environment only).

## One session per account (step B, owner 2026-12-04)

An account holds ONE session at a time, whatever its role and channel (`roles::max_sessions`): a website session or a
script (api) session, never both. Two sessions would mean two locations (GPS, HTML5 and IP positions differ). Guests
are exempt. A new login replaces the old session, on either channel; there is no box to tick and no request field.

- **Where it lives:** collection `account_sessions`, written only by the authority. One document per held session,
  `_id` = `<account>:<k>`, with the channel (`web`/`api`), token id, token version, issue time and `expiresAt` (TTL
  index). (The first design used `session_slots`, one pool per channel; its leftovers expire with their tokens.)
- **Opening a session:** the login claims the slot (pending for 60 s), signs the token for it, then extends the slot
  to the token's expiry. If the account already holds a live session, that session is revoked first (its token
  answers `401 TOKEN_REVOKED` from then on); any error while ending it refuses the login. Two parallel logins are
  decided by the database (insert of a free slot, conditional replace of a dead one), not by a read: the loser gets
  `403 SESSION_LIMIT` ("try again"), and the one that won is never ended by it. A store error refuses the login
  (`503 SESSION_STORE`); losing the race repeatedly gives `503 SESSION_BUSY`.
- **A slot is dead (reusable)** when its token expired, the account's token version moved on, its token id was
  revoked (logout, replaced), or (script session) the account has no API grant now or it was issued before the
  current grant.
- **Rate limits** on the login are unchanged; a replaced session is not a new kind of request.
- **Script token lifetime:** admin setting `jwt_api_ttl_secs` (default 3600, minimum 60, cut to the library maximum;
  a bad stored value means the default). The website keeps `jwt_user_ttl_secs`.
- **Logout** revokes the token and gives the slot back; reauth only moves the slot's expiry forward.

## WebSocket for a script session (step C, owner 2026-12-04)
A script has no browser cookie and no Origin, so it opens a socket with a one-time ticket:
1. `POST /api/auth/ws-ticket` with the bearer token (api channel only; a website token gets `403 API_CHANNEL_REQUIRED`).
   Answer `{ticket, expiresIn: 30}`. At most 3 live tickets per account (`429 TICKET_LIMIT`).
2. Open `wss://…/ws/location` or `/ws/messages` **without an Origin header** and send `{type:'auth', ticket}` as the
   first frame (3 s timeout as before). The ticket is never put in a URL.
3. The gateway redeems the ticket at the authority: one atomic delete by hash (the ticket is stored only as a SHA-256
   hash, TTL 30 s, expiry also in the delete's filter), then the same live-session verification as every request
   (revoked token id, token version, API grant, verified) and the slot must still exist. Every failure answers the
   same `4001`. A ticket has no slot of its own: the account's one session covers the socket.

Rules:
- A socket **with** an Origin is a website socket: the Origin must be ours, the token comes from the session cookie
  (put into the first frame by the public server) and a `ticket` frame is refused. A socket **without** an Origin
  takes the ticket way only: a `token` frame is refused and the public server reads no cookie for it.
  Sockets without an Origin now reach the gateway and wait for their first frame under the same 3 s first-frame
  timeout as every socket (no new exposure: a non-browser client could always forge an Origin; a browser always sends
  one, so a cross-site page cannot reach the ticket way).
- The socket token is minted by the authority only, carries identical claims to the session's token, expires no later
  than the ticket's session slot, stays inside the gateway's socket task and is never sent to the client or logged.
  Revocation by token id, token version or grant applies to it, and the 10 s watcher re-check covers it like any socket.
- A script login ends the website session of the account and a website login ends the script session (one session
  per account); the open socket closes with `4001` at the next re-check.
- Paths only a real MongoDB proves (never run in tests, pinned by source tripwires): two parallel redeems of one ticket
  (exactly one wins), an expired ticket after 30 s, a new login after ticket creation makes the redeem fail, the
  `ws_tickets` collection and its TTL index exist after start.

## Online status

"Online" means active, not located. The authority-service marks a registered account active on every verified request (any channel), at most once a minute per account, into one MongoDB collection (`activity`, one document per account, TTL index). The gateway's background re-check of an open socket is passive and does not count. An account is online for 5 minutes after its last activity (`common::activity::ACTIVE_WINDOW_SECS`); venues are always online. users-service and favourites-service read the collection through `common::activity`: there is no other source and no second copy of the rule. A location is a separate thing (nearby and message range only).
