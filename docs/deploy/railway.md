# Railway first deployment

Ten Railway resources in one project: **MongoDB** plus 9 Rust services built from the `services/` workspace.
Only `server` is public. Everything else talks over Railway's private network (`<name>.railway.internal`).

```
Browser ─► server ─► gateway ─► authority / users / location / messages / favourites / blocks / migration
                                   (location, messages, favourites also call each other + authority)
All backends ─► MongoDB (one shared database)
```

## 1. Create the services

1. New project → add **MongoDB** (Railway template). Keep the service name `MongoDB`.
2. For each of the 9 services below: *New → GitHub Repo → this repo*, then in **Settings**:
   - **Service name**: exactly as in the table (the env templates reference these names).
   - **Root Directory**: leave empty (repo root — the Dockerfiles `COPY` from the root).
   - **Config as code → Config file path**: the value in the table (sets Dockerfile path + health check).
   - Only `server`: **Networking → Generate Domain** (or attach `boom.up.railway.app` if you own it).

| Service name | Config file path | `PORT` |
|---|---|---|
| migration | `/services/railway/migration.json` | 3099 |
| authority | `/services/railway/authority.json` | 8081 |
| users | `/services/railway/users.json` | 3002 |
| location | `/services/railway/location.json` | 8083 |
| messages | `/services/railway/messages.json` | 8084 |
| favourites | `/services/railway/favourites.json` | 8085 |
| blocks | `/services/railway/blocks.json` | 8086 |
| gateway | `/services/railway/gateway.json` | 3000 |
| server | `/services/railway/server.json` | 8080 |

Deploy order: MongoDB → migration → authority/users/blocks → favourites/location/messages → gateway → server.
(The gateway calls `migration` on boot; if it is unreachable the gateway logs and continues, but indexes won't exist.)

## 2. Generate secrets (once)

```bash
openssl rand -hex 32   # JWT_SECRET
openssl rand -hex 32   # SERVICE_SECRET
openssl rand -hex 32   # EMAIL_PEPPER  (hex, >= 32 bytes)
```

`OPAQUE_SERVER_SETUP`: leave it unset on `authority` for the first boot. The service prints a freshly
generated `OPAQUE_SERVER_SETUP=<base64>` to its logs and exits. Copy that value into the shared variables.

> Never rotate `EMAIL_PEPPER` or `OPAQUE_SERVER_SETUP` after users exist — they would no longer be able to log in.
> `JWT_SECRET` must be **identical** in every service (AUDIT INFRA-1.4).

## 3. Shared variables (Project → Settings → Shared Variables)

Create these once, then each service imports them with `${{shared.NAME}}`.

```
JWT_SECRET=
SERVICE_SECRET=
OPAQUE_SERVER_SETUP=
EMAIL_PEPPER=
DB_NAME=boomboom
```

## 4. Per-service variables (paste into each service's *Variables → Raw Editor*)

`${{...}}` are Railway reference variables; leave them as written. Blank values are secrets/owner input.
`*_ALLOWED_HOST` is the hostname only (no port) and must equal the host of the matching `*_URL`.

### migration
```
PORT=3099
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
```

### authority
```
PORT=8081
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
EMAIL_PEPPER=${{shared.EMAIL_PEPPER}}
OPAQUE_SERVER_SETUP=${{shared.OPAQUE_SERVER_SETUP}}
# optional: ObjectId of the user to promote to admin on startup
ADMIN_BOOTSTRAP_USER_ID=
```

### users
```
PORT=3002
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
OPAQUE_SERVER_SETUP=${{shared.OPAQUE_SERVER_SETUP}}
# optional: set to 1 to stop admins changing their own tier/role (production uses 1)
SELF_PROMOTION_GUARD=1
```

### blocks
```
PORT=8086
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
```

### favourites
```
PORT=8085
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
LOC_SERVICE_URL=http://location.railway.internal:${{location.PORT}}
LOC_SERVICE_ALLOWED_HOST=location.railway.internal
AUTHORITY_SERVICE_URL=http://authority.railway.internal:${{authority.PORT}}
AUTHORITY_SERVICE_ALLOWED_HOST=authority.railway.internal
```

### location
```
PORT=8083
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
FAV_SERVICE_URL=http://favourites.railway.internal:${{favourites.PORT}}
FAV_SERVICE_ALLOWED_HOST=favourites.railway.internal
AUTHORITY_SERVICE_URL=http://authority.railway.internal:${{authority.PORT}}
AUTHORITY_SERVICE_ALLOWED_HOST=authority.railway.internal
# optional tuning (values shown are the code defaults)
LOCATION_STORE=memory
LOCATION_SHARD_SIZE_M=2000.0
LOCATION_NEARBY_LIMIT=200
LOCATION_TTL_SECS=600
LOCATION_UPDATE_INTERVAL_SECS=15
LOCATION_UPDATE_DISTANCE_M=100.0
LOCATION_SWEEP_INTERVAL_SECS=300
```

### messages
```
PORT=8084
MONGO_URI=${{MongoDB.MONGO_URL}}
DB_NAME=${{shared.DB_NAME}}
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
LOC_SERVICE_URL=http://location.railway.internal:${{location.PORT}}
LOC_SERVICE_ALLOWED_HOST=location.railway.internal
AUTHORITY_SERVICE_URL=http://authority.railway.internal:${{authority.PORT}}
AUTHORITY_SERVICE_ALLOWED_HOST=authority.railway.internal
FAV_SERVICE_URL=http://favourites.railway.internal:${{favourites.PORT}}
FAV_SERVICE_ALLOWED_HOST=favourites.railway.internal
```

### gateway
```
PORT=3000
JWT_SECRET=${{shared.JWT_SECRET}}
SERVICE_SECRET=${{shared.SERVICE_SECRET}}
# public origin(s), comma separated (INFRA-1.3). Gateway exits if missing.
CORS_ORIGINS=https://boom.up.railway.app
AUTHORITY_SERVICE_URL=http://authority.railway.internal:${{authority.PORT}}
AUTHORITY_SERVICE_ALLOWED_HOST=authority.railway.internal
USER_SERVICE_URL=http://users.railway.internal:${{users.PORT}}
USER_SERVICE_ALLOWED_HOST=users.railway.internal
LOC_SERVICE_URL=http://location.railway.internal:${{location.PORT}}
LOC_SERVICE_ALLOWED_HOST=location.railway.internal
MSG_SERVICE_URL=http://messages.railway.internal:${{messages.PORT}}
MSG_SERVICE_ALLOWED_HOST=messages.railway.internal
FAV_SERVICE_URL=http://favourites.railway.internal:${{favourites.PORT}}
FAV_SERVICE_ALLOWED_HOST=favourites.railway.internal
BLOCKS_SERVICE_URL=http://blocks.railway.internal:${{blocks.PORT}}
BLOCKS_SERVICE_ALLOWED_HOST=blocks.railway.internal
MIGRATION_SERVICE_URL=http://migration.railway.internal:${{migration.PORT}}
MIGRATION_SERVICE_ALLOWED_HOST=migration.railway.internal
# optional
RUST_LOG=info
```

### server (public)
```
PORT=8080
JWT_SECRET=${{shared.JWT_SECRET}}
GATEWAY_URL=http://gateway.railway.internal:${{gateway.PORT}}
GATEWAY_ALLOWED_HOST=gateway.railway.internal
# optional (Dockerfile already sets STATIC_DIR=/app/static)
ASSET_VERSION=
```
`ASSET_VERSION` empty → falls back to the git commit SHA Railway provides.

## 5. Verify

1. Every service's *Deployments* tab shows a passing `/health` check.
2. `migration` logs show the migrations applied; the `_migrations` collection exists in MongoDB.
3. Open the public domain of `server`; guest login should work.

## Caveats to check on first deploy

- **Private networking & IPv4**: services bind `0.0.0.0`. New Railway environments support IPv4 on the private
  network; very old (legacy) environments are IPv6-only and would need the services to bind `[::]`.
- **Mongo variable name**: the Railway MongoDB template exposes `MONGO_URL` (with credentials). If your template
  names it differently, adjust `MONGO_URI=${{MongoDB.<VAR>}}`.
- **`CORS_ORIGINS`** must match the exact public origin (scheme + host). If you use the Railway-generated domain
  instead of `boom.up.railway.app`, update it. `ui/_config.yml` (GitHub Pages build) hardcodes `boom.up.railway.app`.
- **`LOCATION_STORE=memory`** loses live locations on restart; `db` persists them.
- `migration` exposes `/migrate/reset` (clears collections) — keep it private (no public domain).
- Gateway rate-limit buckets are in-process: run a single gateway replica (AUDIT PERF-4.1).
- `ALLOWED_ORIGINS`, `AUTH_SERVICE_URL`, `TIERS_SERVICE_*`, `MIGRATE_PORT` in older READMEs are stale and unused.
