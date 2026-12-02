# Railway first deployment (Infrastructure as Code)

The whole Railway project is defined in [`.railway/railway.ts`](../../.railway/railway.ts):
**MongoDB** plus 9 Rust services built from `services/Dockerfile.<name>` (repo root as build context).
Only `server` is public; everything else uses the private network (`<name>.railway.internal`).

> Config as Code (`railway.json`/`railway.toml`) is deprecated, so this repo uses IaC instead.
> Docs: <https://docs.railway.com/infrastructure-as-code>

```
Browser ─► server ─► gateway ─► authority / users / location / messages / favourites / blocks
                                   (location, messages, favourites also call each other + authority)
All backends ─► MongoDB (one shared database, `boomboom`)
```

## 1. One-time prerequisites

1. Railway CLI **5.42.1+** (`railway --version`), Node 22+.
2. Create an empty Railway project in the dashboard, then from the repo root:
   ```bash
   railway login
   railway link          # pick the project + environment
   cd .railway && npm install && cd ..
   ```
3. Connect the GitHub repo to Railway (GitHub App installed for `biffjezos/bbn`), otherwise the
   `github()` sources cannot be deployed.

## 2. Create the secrets

`railway.ts` marks these as `preserve()`: it never contains their values and keeps whatever Railway holds.
After the first apply, set each one on every service that needs it (see section 4), e.g.
`echo "$VALUE" | railway variable set JWT_SECRET --stdin --service gateway --skip-deploys`.
(Shared-variable references are not used.) Values:

| Shared variable | Value |
|---|---|
| `JWT_SECRET` | `openssl rand -hex 32` (must be identical everywhere) |
| `SERVICE_SECRET` | `openssl rand -hex 32` |
| `EMAIL_PEPPER` | `openssl rand -hex 32` (hex, >= 32 bytes) |
| `OPAQUE_SERVER_SETUP` | see below |

`OPAQUE_SERVER_SETUP`: generate it once locally. With the variable unset, `authority-service` prints a fresh
`OPAQUE_SERVER_SETUP=<base64>` line and exits before touching the database; use that value for `OPAQUE_SERVER_SETUP` on `authority` and `users`.
(An empty or invalid value makes the service panic instead of generating one.)

```bash
cd services
JWT_SECRET=x SERVICE_SECRET=x MONGO_URI=x EMAIL_PEPPER=x cargo run -p authority-service
```

> Never rotate `EMAIL_PEPPER` or `OPAQUE_SERVER_SETUP` once users exist.

## 3. Plan and apply

```bash
railway config plan     # preview; secret values are redacted
railway config apply    # asks for confirmation
```

Then in the dashboard: `server` → **Settings → Networking → Generate Domain** (or attach `boom.up.railway.app`).
Keep every other service private (no public domain).

Deploy order does not matter much. Indexes and seed data are created by each service at startup.

## 4. What the file sets

All values below come from reading the code; secrets are the only blanks.

| Service | Port | Mandatory vars (besides `PORT`) | Optional vars |
|---|---|---|---|
| authority | 8081 | + `EMAIL_PEPPER` `OPAQUE_SERVER_SETUP` | `ADMIN_BOOTSTRAP_USER_ID` |
| users | 3002 | + `OPAQUE_SERVER_SETUP` | `SELF_PROMOTION_GUARD` (`on` by default; `off` disables) |
| blocks | 8086 | `MONGO_URI` `JWT_SECRET` `SERVICE_SECRET` | `DB_NAME` |
| favourites | 8085 | + `LOC_SERVICE_*` `AUTHORITY_SERVICE_*` | `DB_NAME` |
| location | 8083 | + `FAV_SERVICE_*` `AUTHORITY_SERVICE_*` | `LOCATION_STORE` (`memory`), `LOCATION_SHARD_SIZE_M` (2000.0), `LOCATION_NEARBY_LIMIT` (200), `LOCATION_TTL_SECS` (600), `LOCATION_UPDATE_INTERVAL_SECS` (15), `LOCATION_UPDATE_DISTANCE_M` (100.0), `LOCATION_SWEEP_INTERVAL_SECS` (300) |
| messages | 8084 | + `LOC_SERVICE_*` `AUTHORITY_SERVICE_*` `FAV_SERVICE_*` | `DB_NAME` |
| gateway | 3000 | `JWT_SECRET` `SERVICE_SECRET` `CORS_ORIGINS` + `*_SERVICE_URL`/`*_ALLOWED_HOST` for authority, user, loc, msg, fav, blocks | `RUST_LOG` |
| server | 8080 | `JWT_SECRET` `GATEWAY_URL` `GATEWAY_ALLOWED_HOST` | `CSP_MODE` (`off`/`report`/`enforce`, default `report`, **`enforce` on Railway**: Content-Security-Policy, see `services/server/src/security.rs`), `PASSWORD_MIN_LENGTH` (8–128, default 8: the one password rule for registration and password change), `KEY_FINGERPRINT` (`on`/`off`, default `on`: the optional fingerprint panel in message threads; key pinning and the block after an unexpected key change are always on), `ASSET_VERSION`, `STATIC_DIR`, `TEMPLATES_DIR`, `I18N_DIR` (`/app/i18n`, set by the Dockerfile), `MAP_TILE_URL` (OpenStreetMap), `MAP_TILE_ATTRIBUTION` (OSM credit), `MAP_TILE_MAX_ZOOM` (19), `MAP_TILE_DARK_FILTER` (`0`) |

- `*_ALLOWED_HOST` is the hostname only (no port) and must equal the host of the matching `*_URL`.
- `ADMIN_BOOTSTRAP_USER_ID` and `ASSET_VERSION` have no default and are **not set** in the file. Set an empty
  `ASSET_VERSION` and the server would use `""` instead of falling back to the git SHA. To use
  `ADMIN_BOOTSTRAP_USER_ID`, add it to the `authority` env in `railway.ts` (and remove it after the first boot).
- `MONGO_URI` is a typed reference to the Railway MongoDB's `MONGO_URL`.
- `CORS_ORIGINS` is `https://boom.up.railway.app`; change `PUBLIC_ORIGIN` in `railway.ts` if the domain differs.

## 5. Verify

1. Each service's *Deployments* tab shows a passing `/health` check.
2. Open the `server` domain; guest login should work.

## Caveats

- **Private networking & IPv4**: services bind `0.0.0.0`. Legacy IPv6-only Railway environments would need `[::]`.
- **Plan limits**: the Railway free plan cannot provision 9 resources (apply fails with "Free plan resource provision limit exceeded"); a paid plan is required.
- **Partial**: `railway.ts` exports `partial = "bbn-iac"`, so it only manages what it declares and will not delete services created by hand.
- **Branch**: services deploy from `dev` (change `BRANCH` in `railway.ts`).
- **IaC beta**: the `railway` SDK's IaC API is marked beta; the file was evaluated locally but has not yet been
  planned against a real project. Read `railway config plan` carefully before applying.
- `LOCATION_STORE=memory` loses live locations on restart; `db` persists them.
- Gateway rate-limit buckets are in-process: run a single gateway replica.
- Older READMEs mention `ALLOWED_ORIGINS`, `AUTH_SERVICE_URL`, `TIERS_SERVICE_*`: stale, unused.

## Changing the map provider

The map tile source is configured on the `server` service (https only; `{z}/{x}/{y}` and Leaflet's `{s}`/`{r}` are supported):

```
MAP_TILE_URL=https://tile.openstreetmap.org/{z}/{x}/{y}.png
MAP_TILE_ATTRIBUTION=&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors
MAP_TILE_MAX_ZOOM=19
MAP_TILE_DARK_FILTER=0
```

Set `MAP_TILE_DARK_FILTER=1` to darken light tiles. For a provider that needs an API key, put the key in the URL
(it is visible to the browser anyway) and set the provider's required attribution. OpenStreetMap's public tile server
is for light use only; switch providers for heavy production traffic. Redeploy `server` after changing a variable.

## First admin and the registration gate

While no admin account exists, **only one account can be registered**; further registrations are rejected
("Registration is closed until an administrator has been set up.") until an admin exists. Guests are unaffected.

To create the first admin:
1. Register the first account on the public URL.
2. Copy its user id (the `sub` claim of its token, also returned by `GET /api/users/me`).
3. Set `ADMIN_BOOTSTRAP_USER_ID=<id>` on the `authority` service and redeploy it. At startup, if no admin exists,
   that user is promoted to admin. Log in again afterwards.
4. Remove `ADMIN_BOOTSTRAP_USER_ID`. Registration is open again as soon as the admin exists.

If the first account is deleted before an admin exists, the slot is freed after a short delay.

## Region (EU)

- **Database:** MongoDB is pinned to EU West, Amsterdam (`europe-west4-drams3a`) in `railway.ts`.
- **Services:** their region cannot be set via `railway.ts` (`config apply` does not change it). New services are created in the
  workspace's **preferred region**, so before a fresh install set it to *EU West (Amsterdam)* in the Railway workspace settings.
  To move an existing service: Service → Settings → Deploy → Region.
- Keep the database and all services in the same region; cross-region calls add latency.

## Languages

The server reads the language files from `i18n/<lang>/*.toml` (copied into the image; `I18N_DIR` points to them). Adding a
language is adding a folder with a `messages.toml`; it then appears in the language menu (guests) and in Settings (users).
See [`i18n/README.md`](../../i18n/README.md) for the key convention and how to translate.


## User-token keys (Ed25519 rollout)

User tokens were signed with one shared secret (`JWT_SECRET`) that every service held, so any compromised service could mint an admin token. They move to Ed25519: only the **authority** holds a private key; every other service only has public keys. Variables (all optional; nothing set = the old behaviour):

| Variable | Where | Meaning |
|---|---|---|
| `USER_TOKEN_PUBLIC_KEYS` | every service that checks tokens (gateway, server, authority, users, location, messages, favourites, blocks) | `kid:base64,...` public keys (32 bytes) that are accepted |
| `USER_TOKEN_SIGNING_KEY` | **authority only** (secret) | base64 PKCS#8 Ed25519 private key; its public key must be listed in `USER_TOKEN_PUBLIC_KEYS` (checked at start) |
| `USER_TOKEN_KEY_ID` | authority | key id of the signing key (default `k1`) |
| `USER_TOKEN_LEGACY_HS256` | all | `off` stops accepting HS256 tokens (set after the longest token lifetime, 24 h by default) |

Generate a pair without printing the private key: `cargo run -p bbn-auth --example keygen -- <dir> k1`, then `railway variable set USER_TOKEN_SIGNING_KEY --stdin --service authority < <dir>/k1.private.b64`, delete the file. Order: (1) public keys on **all** services, (2) signing key on the authority, (3) after 24 h `USER_TOKEN_LEGACY_HS256=off`, then `JWT_SECRET` can be removed from every service except where still needed.

Only the authority issues tokens (guest, register, login). The users service used to issue one in two places and no longer does, so the authority is the single holder of the signing key (a test fails if another service calls `issue_user_token` or `issue_guest_token`): a password change returns `{ "ok": true }` without a token (the app signs the user out anyway), and an admin who changes their OWN tier or role is signed out by the token-version bump and logs in again (the admin page already shows "token invalidated" for that case). Until `USER_TOKEN_LEGACY_HS256=off`, a service that still holds `JWT_SECRET` could in principle mint HS256 tokens: that is the weakness the switch-off closes.


## Service-token keys (per-service Ed25519)

Service-to-service calls carry `X-Service-Token`. With one shared secret (`SERVICE_SECRET`) every service could sign a token naming ANY service, so a compromised service could pass as the gateway. Each service that calls others now signs with its OWN Ed25519 key; the key id is the service name and a token signed with one service's key can only name that service. The receiving services hold public keys only, and each internal endpoint names the services that may call it (for example only `location` may post range syncs). The code is in `services/auth-adapter` (`config.rs` header).

| Variable | Where | Meaning |
|---|---|---|
| `SERVICE_PUBLIC_KEYS` | every service that receives calls (authority, users, location, messages, favourites, blocks; harmless elsewhere) | `name:base64,...` public keys (32 bytes), one per signing service: `gateway`, `location`, `messages`, `favourites`. The same value everywhere. |
| `SERVICE_TOKEN_SIGNING_KEY` | **only** gateway, location, messages, favourites (each its OWN, secret) | base64 PKCS#8 Ed25519 private key. Without it the service signs with `SERVICE_SECRET` as before. |
| `SERVICE_TOKEN_LEGACY_HS256` | the receiving services | `off` stops accepting `SERVICE_SECRET` tokens |

Rollout (each step is a production change; verify login, messaging, location and favourites between steps, and keep `railway.ts` in step because `config apply` deletes variables it does not list):
1. Deploy the code (nothing set: behaviour unchanged).
2. Generate 4 pairs without printing the private keys: `cargo run -p bbn-auth --example keygen -- <dir> gateway` (also `location`, `messages`, `favourites`); it prints only the public `name:base64` line.
3. Set `SERVICE_PUBLIC_KEYS` (all four public lines, comma separated) on the receiving services.
4. Set each signing service's `SERVICE_TOKEN_SIGNING_KEY` from its file (`railway variable set SERVICE_TOKEN_SIGNING_KEY --stdin --service <name> < <dir>/<name>.private.b64`), delete the files. The services now sign with their own keys and still accept the old secret.
5. After checking the logs, set `SERVICE_TOKEN_LEGACY_HS256=off` on the receiving services.
6. `SERVICE_SECRET` is then unused but still required to start; removing it needs a small code change.

## Gateway identity assertions (signed identity instead of plain headers)

The gateway verifies the user's token and tells the services who the user is. It used to do that with plain `X-Auth-*` headers, which a service believed whenever the request carried a valid service token: anyone who could make a service call (a compromised service, a trick that made the gateway call another path) could name any user, an admin included. Now the gateway can send a **signed assertion** instead (`x-hmmly-assertion`): an Ed25519 signature by the gateway over the identity, valid 30 seconds and for exactly ONE service (its audience: `authority`, `users`, `location`, `messages`, `favourites`, `blocks`). A request with an assertion is judged by the assertion alone; a bad, expired or misaddressed one is refused and the plain headers are never used instead. Calls the gateway makes from its WebSocket handlers carry the user's own token and are unchanged.

| Variable | Where | Meaning |
|---|---|---|
| `GATEWAY_ASSERTION_PUBLIC_KEYS` | every service that receives identities (authority, users, location, messages, favourites, blocks) AND the gateway (it checks its own key at start) | `kid:base64` public key of the gateway (32 bytes) |
| `GATEWAY_ASSERTION_SIGNING_KEY` | **gateway only** (secret) | base64 PKCS#8 Ed25519 private key |
| `GATEWAY_ASSERTION_KEY_ID` | gateway | key id of the signing key (default `gw1`) |
| `GATEWAY_IDENTITY_HEADERS` | the receiving services | `off` stops believing the plain `X-Auth-*` headers |

Rollout (production changes, one at a time, with the owner's OK; keep `railway.ts` in step). **The order matters:** a service that has no public key refuses assertions, so the keys come first.
1. Deploy the code (nothing set: behaviour unchanged).
2. `cargo run -p bbn-auth --example keygen -- <dir> gw1` (prints only the public `gw1:base64` line).
3. Set `GATEWAY_ASSERTION_PUBLIC_KEYS` on the six receiving services and on the gateway.
4. Set `GATEWAY_ASSERTION_SIGNING_KEY` on the gateway only (`railway variable set GATEWAY_ASSERTION_SIGNING_KEY --stdin --service gateway < <dir>/gw1.private.b64`), delete the file. The gateway now sends assertions next to the headers; check login, messaging, location, favourites, the admin pages.
5. Set `GATEWAY_IDENTITY_HEADERS=off` on the receiving services.

## Client address for rate limits (`TRUSTED_PROXY_HOPS`)

The gateway limits logins, registrations, guest tokens and API calls per client address. The address comes from `X-Forwarded-For`, and only entries written by OUR proxies are believed. `CF-Connecting-IP` and `X-Real-IP` are ignored. **Measured on Railway (2026-12-01):** the edge delivers exactly two entries, `[client, edge node]`, and drops whatever entries a client sends; so the client is the second entry from the right and `TRUSTED_PROXY_HOPS=2` (the default and the value in `railway.ts`). Counting only 1 would pick the edge node, a handful of values shared by all users (one user could exhaust the login limit for everybody); a larger value than the real chain would pick something the client controls.

History: before 2026-12-01 `CF-Connecting-IP` and the first `X-Forwarded-For` entry were believed. A constant forged `CF-Connecting-IP` was limited after 10 attempts, a different forged one per request was never limited (live test), so the login, register, guest and API limits could be dodged by anyone. After the fix a live test with 90 login attempts, each with a different forged `CF-Connecting-IP` and `X-Forwarded-For`, was limited exactly per real client address as seen by the edge (21 addresses, the only address with 11 requests got exactly one refusal, zero mismatches).

To re-check the value after a platform change: set `LOG_XFF_SHAPE=2` on the gateway (counts entries and logs a 4-hex fingerprint per entry made with a random per-process key: never an address), send requests, and compare the fingerprints' equality pattern with Railway's HTTP log (`railway logs --service server --http --json`, field `srcIp`). The entry whose fingerprint follows `srcIp` is the client. Unset the variable and redeploy afterwards (`railway deployment redeploy --service gateway`; deleting a variable alone did not restart the service).
