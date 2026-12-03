# Session states: one model for all libraries (design proposal, 2026-12-03)

> **Status:** DECIDED by the owner (2026-12-03: A server-side lock yes, B password-only unlock, C live Railway project is the test environment). Nothing here is implemented yet; library requests sent to hmmly-auth and hmmly-keys. Written, like the code, by AI agents only; no human review.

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
