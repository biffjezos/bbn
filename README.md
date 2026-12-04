# bOOmbOOm.NOW!

Privacy-by-design location-based instant messaging.

> **Review status of the security code.** The authentication library [`hmmly-auth`](https://github.com/biffjezos/hmmly-auth), the key library [`hmmly-keys`](https://github.com/biffjezos/hmmly-keys) and their use in this repository were designed, written and reviewed by AI agents only, with independent re-implementations of the test vectors. There has been **no independent human cryptographic review.** Do not rely on this app for anything where that matters.

---

## Features

- **End-to-end encrypted messaging** — messages are encrypted in the browser (ECDH P-256 shared key + AES-GCM) before they reach the server. The server stores ciphertext only and cannot read message content. Each message is bound to its sender and recipient ids, so the server cannot relabel or reflect it. Messages carry no signatures and there is no forward secrecy (see the threat model in [`docs/key-protection.md`](docs/key-protection.md)).
- **Passwords the server never sees** — registration, login and password change use the OPAQUE protocol (`hmmly-auth`): only protocol messages cross the network, never the password or a hash of it. A new password must meet `PASSWORD_MIN_LENGTH` (8–128, default 8), enforced in the browser and again by the library.
- **Private key stored wrapped** — the user's ECDH private key is stored on the server only as one opaque `hw1:` blob (`hmmly-keys`): Argon2id of the password combined with the OPAQUE export key, AES-256-GCM, bound to the account id. A stolen database alone does not allow offline guessing. There is no recovery: a forgotten password means the old messages cannot be read again. Details: [`docs/key-protection.md`](docs/key-protection.md).
- **Contacts' keys are pinned** — each contact's public key is remembered on the device. If the key of a contact ever changes, sending to and reading from that contact is blocked (a key never changes legitimately in this app; the server also refuses to change an account's public key once set). An optional safety number (fingerprint) lets two people compare their keys over another channel; the server setting `KEY_FINGERPRINT=on|off` (default on) controls that panel.
- **Session lock** — the private key lives only in browser memory (in a worker). It is wiped after a period of inactivity or when the tab stays hidden; both timeouts are admin settings (defaults 15 min and 5 min). Entering the password again unlocks it.
- **Short-lived data** — messages auto-delete after 4 hours (admin setting); location data expires after 10 minutes of inactivity (`LOCATION_TTL_SECS`). Expiry is enforced in application queries; MongoDB TTL indexes provide background cleanup.
- **Guest sessions** — any visitor gets an anonymous 15-minute token (no account) that allows seeing the map and nearby users.
- **Registered sessions** — email and password required (the email is stored only as a hash). Unlocks messaging, favourites and blocking. The token lifetime is an admin setting (default 24 h).
- **Tier-based access control** — `guest`, `regular`, `premium`, `developer`. Tiers define nearby and messaging radii and are managed in the admin UI without redeployment.
- **Block and report** — any user can block another with a mandatory reason. Blocked users are filtered from nearby results, cannot send messages and cannot view the blocker's profile.
- **Favourites** — one-directional links. Messaging needs a mutual favourite pair who are within messaging range; the favourites service keeps a `withinRange` flag that the messages service checks before delivery.
- **In-app notifications** — a notification when someone adds you as a favourite, polled by the browser every 2 minutes.
- **Admin UI** — user search, tier and role changes, tier and feature CRUD, runtime settings (rate limits, lock timeouts, message lifetime, and more). Accessible to `admin` accounts only.
- **First admin and the four states of the app** — with no admin and no `ADMIN_SETUP_CODE` the app is closed (no guests, no registration, no login). With `ADMIN_SETUP_CODE` set the register form shows an "admin setup code" field and the one account registered with the right code becomes the admin; everybody else stays out. Once an admin exists and the code is still set, the app stays closed for everybody but the admin until the variable is removed; then registration and login are open. Whenever the app has no admin, every session issued before is revoked once. An admin cannot change their own tier or role (`SELF_PROMOTION_GUARD`, on by default), and the last admin cannot delete their own account.
- **IP geolocation fallback (admin setting, default on)** — if the browser gives no position, a third-party IP lookup (`ipwho.org`, `iplocate.io` or `api.ipapi.is`, one at a time in random order) can supply an approximate position. With the setting off, no third-party service is called and such users send no position.
- **Five languages** — English, German, Thai, Vietnamese and Cantonese. The translations are TOML files in [`i18n/`](i18n/README.md); the German, Thai, Vietnamese and Cantonese texts need native-speaker review.
- **Installable web app** — service worker with an offline shell; no third-party scripts or fonts (Bootstrap, icons and Leaflet are vendored in `ui/vendor`).

---

## Security & Encryption

### Passwords (OPAQUE)

`hmmly-auth` implements OPAQUE (Ristretto255, 3DH, Argon2 key stretching). The browser runs the client side as WASM (`ui/scripts/opaque-client/`), the services run the server side. The server stores an OPAQUE record, not a password hash, and an attacker who steals it cannot test passwords offline without the server's secret (`OPAQUE_SERVER_SETUP`). Passwords are normalized to Unicode NFC once before they are used.

### Message keys

On registration the browser generates an ECDH P-256 key pair. The public key is stored in plain (senders need it). The private key is wrapped as described under Features and never leaves the browser unwrapped. The OPAQUE export key and the account id are kept in the crypto worker's memory for the session only. A password change re-wraps the key in the browser for the new password and stores it in the same request as the new OPAQUE record, so either both change or neither.

Both parties derive the same AES-GCM key from their own private key and the other's public key, so one stored ciphertext is readable by both. The server stores the envelope `{ cipher }` as a JSON string and checks only its shape.

### Tokens and services

- **User and guest tokens** — signed JWTs carrying `sub`, `role`, `tier`, `tv` (token version) and `account_type`. They are signed with Ed25519: only the authority holds the private key, every other service has public keys only. There is no shared secret and no legacy mode (see [`docs/deploy/railway.md`](docs/deploy/railway.md), "Keys").
- **Session cookie** — the login token never reaches JavaScript: the `server` service puts it into the `bbn_tok` cookie (HttpOnly, Secure, SameSite=Strict) and removes it from the login/register/guest answers. The page learns only the non-secret claims (`GET /api/session`); API calls carry the cookie, which the proxy turns into the gateway's bearer header, and the proxy fills the token into the first WebSocket message. Requests that change something must carry `X-Requested-With: bbn` and a same-site `Origin`, otherwise 403 (CSRF). A script injected into the page can therefore use the session while the page is open but cannot steal the token. `POST /api/auth/logout` ends the session.
- **Revocation** — every token has an id. Logging out puts that token's id on a deny list in the authority (a TTL index removes it when the token would have expired anyway), so a copied token stops working at once. "Sign out on all devices" (settings) and "Sign out user" (admin page) bump the token version, which ends every token of that account.
- **Token version** — `tv` is a counter on the user document, bumped on password change and on role or tier changes, which invalidates every older token of that user without a deny list.
- **Service tokens** — short-lived Ed25519 tokens, each service signing with its own key and naming only itself. The gateway adds one to every call it forwards, together with a signed 30-second assertion saying who the user is (no plain identity headers). Internal endpoints name the services that may call them (for example only `location` may post range syncs), and only `server` has a public address; the other services sit on Railway's private network.
- **Closed API** — only `/api/health` is open. Every other `/api` request must either come from the website's own pages (browser-set `Sec-Fetch-Site`, `Origin` or `Referer` of this site; a script can fake these, so they keep out casual use, not a determined imitator) or carry a bearer token of an account with the **API grant** (`users.apiAccess`, set by an admin on the website; independent of role and tier; only for registered and verified accounts). A token has a channel: a script logs in with `channel: "api"` and gets its token in the answer (no cookie); the website's tokens live only in the HttpOnly cookie and never work as a bearer, and a script token never works from a cookie. A script session may use every route except `/api/admin/*` (admin work is done on the admin pages). A bearer token of a website session is refused (`API_ACCESS_REQUIRED`). WebSocket handshakes need this site's `Origin`.
- **Gateway** — verifies the user token with the authority service, injects the verified identity as headers, validates every path parameter (24-hex ids and plain names only, so nothing can be redirected to another internal path), and rate-limits per client IP (`TRUSTED_PROXY_HOPS` says how many proxy entries to trust).
- **Browser hardening** — Content-Security-Policy in enforce mode (no inline scripts, handlers or styles: styles are classes in `ui/styles/utilities.css`), security headers, vendored assets. Violations are reported to `/csp-report` (directive and origin only).

---

## Technology

### Frontend

Vanilla JavaScript (ES modules), HTML and CSS served by the `server` service; no build step and no framework. Pages are rendered with Tera templates (`services/server/templates`) in the visitor's language. Web Crypto does the message encryption inside a module SharedWorker (a plain worker where shared workers do not exist). Two WASM clients from the libraries are committed in `ui/scripts/opaque-client/` and `ui/scripts/keys-client/`, built reproducibly from pinned release tags (`scripts/build-auth-wasm.sh` and `scripts/build-keys-wasm.sh`, each with `--verify`).

### Backend

Rust (Axum 0.8, Tokio, MongoDB driver 3), a Cargo workspace in `services/`. Each service is a separate Railway service built from `services/Dockerfile.<name>`.

| Service | Role |
|---|---|
| `server` | The only public service. Renders pages, serves assets and translations, sets the security headers, proxies `/api/*` and `/ws/*` to the gateway. |
| `gateway` | Entry point for API and WebSocket traffic: identity check, path validation, rate limits, routing to the services below. |
| `authority-service` | Guest and user token issuing, OPAQUE register and login, token verification for the gateway, tier and feature definitions (with an admin CRUD), registration gate and admin bootstrap. |
| `users-service` | Profiles, key storage (the public key is fixed once set), password change (new OPAQUE record and re-wrapped key in one update), account deletion, preferences, venue management, admin user management and runtime settings. |
| `location-service` | Stores and expires positions, serves nearby queries filtered by tier radius and block list, tells the favourites service about position changes. |
| `messages-service` | Stores and returns message ciphertext, enforces the lifetime, mutual-favourite and range rules and the block list. |
| `favourites-service` | Favourite links, the `withinRange` flag, notifications. |
| `blocks-service` | Block and unblock with a reason; the block list is read by the other services. |

Shared code: `services/common` and `services/auth-adapter` (`bbn-auth`, the only crate that depends on `hmmly-auth`; it keeps the extractors and error bodies the services use).

### Persistence

MongoDB. Collections include `users`, `locations`, `messages`, `favourites`, `blocks`, `notifications`, `meta_settings`, plus the tier and feature collections.

---

## Deployment and configuration

The whole Railway project (MongoDB and all services, variables included) is defined in [`.railway/railway.ts`](.railway/railway.ts) and described in [`docs/deploy/railway.md`](docs/deploy/railway.md), which also lists every environment variable. The `dev` branch deploys automatically; pull requests target `dev`. Checks run in `.github/workflows/checks.yml`.

Variables worth knowing: `CSP_MODE` (`off`/`report`/`enforce`), `PASSWORD_MIN_LENGTH`, `KEY_FINGERPRINT`, `TRUSTED_PROXY_HOPS`, `ADMIN_SETUP_CODE` (only while setting up), the Ed25519 key variables (`USER_TOKEN_*`, `SERVICE_*`, `GATEWAY_ASSERTION_*`), and the secrets `OPAQUE_SERVER_SETUP`, `EMAIL_PEPPER`. Keep an offline copy of `OPAQUE_SERVER_SETUP` if you care about existing accounts: it is part of every wrapped key, and losing it makes them unreadable.

More documentation: [`docs/guide`](docs/guide/README.md) (user guide and technical reference), [`docs/key-protection.md`](docs/key-protection.md), [`i18n/README.md`](i18n/README.md).

---

## Live Demo

The app runs at [https://boom.up.railway.app](https://boom.up.railway.app). The services may not be running at the time of your visit — Railway hosting costs money.

## Donate

Donate at [https://boom.up.railway.app/donate/](https://boom.up.railway.app/donate/) via Apple Pay, credit/debit card, or Revolut. Add a note if you want to be listed as a donor.

### Current monthly expenditure: **25,75€**

- 21,42€ — Claude Code
- $ 5,00 — Railway (~4,33€ microservices + MongoDB)

### Total amount spent (since February 2026)

- 25,75€
