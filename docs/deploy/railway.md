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
`echo "$VALUE" | railway variable set EMAIL_PEPPER --stdin --service authority --skip-deploys`.
(Shared-variable references are not used.) Values:

| Shared variable | Value |
|---|---|
| `EMAIL_PEPPER` | `openssl rand -hex 32` (hex, >= 32 bytes) |
| `OPAQUE_SERVER_SETUP` | see below |

`OPAQUE_SERVER_SETUP`: generate it once locally. With the variable unset, `authority-service` prints a fresh
`OPAQUE_SERVER_SETUP=<base64>` line and exits before touching the database; use that value for `OPAQUE_SERVER_SETUP` on `authority` and `users`.
(An empty or invalid value makes the service panic instead of generating one.)

```bash
cd services
MONGO_URI=x EMAIL_PEPPER=x cargo run -p authority-service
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
| authority | 8081 | + `EMAIL_PEPPER` `OPAQUE_SERVER_SETUP` | `ADMIN_SETUP_CODE` (only while setting up) |
| users | 3002 | + `OPAQUE_SERVER_SETUP` | `SELF_PROMOTION_GUARD` (`on` by default; `off` disables) |
| blocks | 8086 | `MONGO_URI` + the verify keys (section "Keys") | `DB_NAME` |
| verification | 8087 | the verify keys (section "Keys"; public keys only), `ATTESTATION_SIGNING_KEY` + `ATTESTATION_PUBLIC_KEYS`, `VERIFICATION_MONGO_URI` | `VERIFICATION_MODE` (`required` = default when unset, `later`, `off`; anything else stops the service), `VERIFICATION_DB_NAME` (`verification`), `RUST_LOG`. The camera footage lives in memory for the seconds of one check and is never stored; the only stored data is each account's sealed headshot (ciphertext only the owner can open) in its OWN database: today the same MongoDB, but another database name and variable, so it can move to a better protected database by changing `VERIFICATION_MONGO_URI`. **Adding it to a running project:** `scripts/copy-railway-public-keys.sh blocks verification` copies the three public key variables, then `scripts/create-attestation-key.sh` makes the attestation key pair (never `generate-railway-keys.sh --force`: that signs everybody out). Without `ATTESTATION_SIGNING_KEY` the service refuses to start, naming the variable. The gateway needs `VERIFY_SERVICE_URL` and `VERIFY_SERVICE_ALLOWED_HOST` (set in `.railway/railway.ts`) or it stops at start. |
| favourites | 8085 | + `LOC_SERVICE_*` `AUTHORITY_SERVICE_*` | `DB_NAME` |
| location | 8083 | + `FAV_SERVICE_*` `AUTHORITY_SERVICE_*` | `LOCATION_STORE` (`memory`), `LOCATION_SHARD_SIZE_M` (2000.0), `LOCATION_NEARBY_LIMIT` (200), `LOCATION_TTL_SECS` (600), `LOCATION_UPDATE_INTERVAL_SECS` (15), `LOCATION_UPDATE_DISTANCE_M` (100.0), `LOCATION_SWEEP_INTERVAL_SECS` (300) |
| messages | 8084 | + `LOC_SERVICE_*` `AUTHORITY_SERVICE_*` `FAV_SERVICE_*` | `DB_NAME` |
| gateway | 3000 | the gateway keys (section "Keys") `CORS_ORIGINS` + `*_SERVICE_URL`/`*_ALLOWED_HOST` for authority, user, loc, msg, fav, blocks, verify | `RUST_LOG` |
| server | 8080 | `USER_TOKEN_PUBLIC_KEYS` `GATEWAY_URL` `GATEWAY_ALLOWED_HOST` | `CSP_MODE` (`off`/`report`/`enforce`, default `report`, **`enforce` on Railway**: Content-Security-Policy, see `services/server/src/security.rs`), `PASSWORD_MIN_LENGTH` (8–128, default 8: the one password rule for registration and password change), `KEY_FINGERPRINT` (`on`/`off`, default `on`: the optional fingerprint panel in message threads; key pinning and the block after an unexpected key change are always on), `ASSET_VERSION`, `STATIC_DIR`, `TEMPLATES_DIR`, `I18N_DIR` (`/app/i18n`, set by the Dockerfile), `MAP_TILE_URL` (OpenStreetMap), `MAP_TILE_ATTRIBUTION` (OSM credit), `MAP_TILE_MAX_ZOOM` (19), `MAP_TILE_DARK_FILTER` (`0`) |

- `*_ALLOWED_HOST` is the hostname only (no port) and must equal the host of the matching `*_URL`.
- `ADMIN_SETUP_CODE` and `ASSET_VERSION` have no default and are **not set** in the file. Set an empty
  `ASSET_VERSION` and the server would use `""` instead of falling back to the git SHA. `ADMIN_SETUP_CODE` is a secret:
  set it with `railway variable set ADMIN_SETUP_CODE --stdin --service authority`, never in the file.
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

## First admin and who may use the app (four states)

The authority decides from two facts: does an admin exist, and is `ADMIN_SETUP_CODE` set (at least 16 characters)?

| Admin | Setup code | State | Guests | Registration | Login | Tokens already issued |
|---|---|---|---|---|---|---|
| no | no | closed | no | no | no | none valid |
| no | yes | setup | no | only with the code; the account becomes admin | no | none valid |
| yes | yes | lockdown | no | no | admin only | admin only |
| yes | no | open | yes | yes | yes | all |

First admin: (1) set `ADMIN_SETUP_CODE` on the `authority` service (random, 16+ characters; it redeploys), (2) open the app: the register form shows the extra field "Admin setup code"; register with it, that account is the admin, (3) the app is now in lockdown for everybody else: **remove `ADMIN_SETUP_CODE`** (the authority redeploys) and registration and login open for everyone. Wrong codes are limited (20 per 15 minutes in total), and the code is compared in constant time.

Whenever the app has no admin (the last admin gone by whatever means), every session issued before is revoked once: all accounts get a new token version and a "not before" marker voids older tokens (guests included), so nothing issued earlier works again after a new admin opens the app. Signed-in browsers are signed out at once when the app answers `APP_CLOSED` or `TOKEN_REVOKED`. There is no database fallback and no "claim admin" in the settings: with users but no admin (which the last-admin rule prevents), the owner registers a NEW admin account with the code, which is a new identity.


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


## Keys (Ed25519 only: no shared secret, no legacy mode)

Every credential between services and every login token is an Ed25519 signature. There is no `JWT_SECRET`, no `SERVICE_SECRET`, no HS256 and no switch to an old mode: a service that lacks a key it needs, or holds a signing key it must not hold, refuses to start with a message naming the variable (`services/auth-adapter/src/config.rs`, `Role`). A compromised service can therefore not mint tokens for anybody else: the only private key that makes login tokens lives on the authority.

| Variable | Where | Value |
|---|---|---|
| `USER_TOKEN_PUBLIC_KEYS` | **every** service (authority, users, blocks, verification, favourites, location, messages, gateway, server) | `k1:<base64 public key>` |
| `USER_TOKEN_SIGNING_KEY` | **authority only** (secret) | base64 PKCS#8 private key of `k1`; `USER_TOKEN_KEY_ID` defaults to `k1` |
| `SERVICE_PUBLIC_KEYS` | authority, users, blocks, verification, favourites, location, messages | `gateway:<pub>,location:<pub>,messages:<pub>,favourites:<pub>` (key id = service name) |
| `SERVICE_TOKEN_SIGNING_KEY` | gateway, location, messages, favourites, **each its OWN** (secret) | that service's private key |
| `GATEWAY_ASSERTION_PUBLIC_KEYS` | authority, users, blocks, verification, favourites, location, messages, gateway | `gw1:<pub>` |
| `GATEWAY_ASSERTION_SIGNING_KEY` | **gateway only** (secret) | private key of `gw1` (`GATEWAY_ASSERTION_KEY_ID` defaults to `gw1`) |
| `ATTESTATION_SIGNING_KEY` | **verification only** (secret) | private key of the live human check, key id `verification`; one purpose only |
| `ATTESTATION_PUBLIC_KEYS` | verification (required: start-up self-check), server (optional: the page pins it; without it the check cannot start) and authority (optional: accepts a pass once; without it `POST /auth/verification` answers `NOT_CONFIGURED`) | `verification:<pub>` |

- **Login tokens** carry no personal data; the browser never sees them (HttpOnly cookie set by the `server` service). Only the authority issues tokens (a test fails if another service calls `issue_user_token` or `issue_guest_token`).
- **Service tokens** (`X-Service-Token`): a token signed with one service's key can only name that service, and each internal endpoint names the services that may call it (for example only `location` may post range syncs).
- **Gateway identity:** the gateway tells a service who the user is with a signed assertion (header `x-hmmly-assertion`, valid 30 s, for exactly that one service). Plain `X-Auth-*` headers are neither sent nor believed. A bad, expired or misaddressed assertion is refused.
- **Set all keys at once:** run `scripts/generate-railway-keys.sh` on your own computer (Railway CLI logged in and linked, Rust installed): it generates every pair in a private temp directory, sets the variables with `--skip-deploys` and deletes the directory; `--dry-run` only lists what it would set. Keys cannot be generated inside the Docker build or the containers (every image would get a different key, and a container would need a project-wide Railway token to publish it).
- **The attestation key alone:** `scripts/create-attestation-key.sh` (Railway CLI + Rust, the verification service must exist) creates just that pair and sets its three variables; it refuses to replace an existing one without `--force` and touches no other key. Passes it already issued (at most 15 minutes) stop working when it is replaced.
- **One pair by hand** without printing the private key: `cargo run -p bbn-auth --example keygen -- <dir> <kid>` (writes `<kid>.private.b64` with mode 0600 and prints the public `kid:base64` line). Set a private key with `railway variable set NAME --stdin --service X < <dir>/<kid>.private.b64`, then delete the file. Public keys are not secret but are `preserve()`d in `.railway/railway.ts` like the private ones (the script sets them).
- **Rotation:** a key can be replaced at any time by setting the new public key (listed next to the old one under a new key id) on the receivers, then the new private key on the signer. A service has one signing key, so replacing it makes calls fail for the few seconds the services restart.
- **First deploy of this scheme:** set ALL the variables first (the previous code ignores them), then merge: everything restarts with the new keys. During the restart window requests may answer 401/502 for a short moment. Everybody is signed out once.

## Client address for rate limits (`TRUSTED_PROXY_HOPS`)

The gateway limits logins, registrations, guest tokens and API calls per client address. The address comes from `X-Forwarded-For`, and only entries written by OUR proxies are believed. `CF-Connecting-IP` and `X-Real-IP` are ignored. **Measured on Railway (2026-12-01):** the edge delivers exactly two entries, `[client, edge node]`, and drops whatever entries a client sends; so the client is the second entry from the right and `TRUSTED_PROXY_HOPS=2` (the default and the value in `railway.ts`). Counting only 1 would pick the edge node, a handful of values shared by all users (one user could exhaust the login limit for everybody); a larger value than the real chain would pick something the client controls.

History: before 2026-12-01 `CF-Connecting-IP` and the first `X-Forwarded-For` entry were believed. A constant forged `CF-Connecting-IP` was limited after 10 attempts, a different forged one per request was never limited (live test), so the login, register, guest and API limits could be dodged by anyone. After the fix a live test with 90 login attempts, each with a different forged `CF-Connecting-IP` and `X-Forwarded-For`, was limited exactly per real client address as seen by the edge (21 addresses, the only address with 11 requests got exactly one refusal, zero mismatches).

To re-check the value after a platform change: set `LOG_XFF_SHAPE=2` on the gateway (counts entries and logs a 4-hex fingerprint per entry made with a random per-process key: never an address), send requests, and compare the fingerprints' equality pattern with Railway's HTTP log (`railway logs --service server --http --json`, field `srcIp`). The entry whose fingerprint follows `srcIp` is the client. Unset the variable and redeploy afterwards (`railway deployment redeploy --service gateway`; deleting a variable alone did not restart the service).
