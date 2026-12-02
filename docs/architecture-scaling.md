# Admin bootstrap, reserved nicknames, admin permissions, and running bbn on more than one instance or region

Assessment of 2026-12-02 (code read, nothing changed). Facts are from the code at `dev` 09d6309; judgements are marked.

## 1. What exists today

**Admin bootstrap and the registration gate** (`authority-service/src/main.rs`, `auth.rs`)
- While no admin exists, only ONE account may register (claimed by inserting a document with fixed `_id` `first_account` into `meta_registration`; atomic). Everyone else gets `REGISTRATION_CLOSED`.
- The owner is promoted by setting `ADMIN_BOOTSTRAP_USER_ID` (a MongoDB ObjectId) and redeploying the authority; the user must log in again; the variable is then removed by hand.
- Admin = `users.role == "admin"` (one boolean-like role). 18 string checks `claims.role == "admin"` in users-service, others in the gateway (`role_guard`), authority, location.

**Deletion** (`users-service` `delete_me`)
- A last-admin guard (`may_delete_account`: admin count > 1), a venue cascade for managers, then four parallel deletes straight in MongoDB: `users`, `locations`, `messages`, `favourites`.

**Settings** (`meta_settings`, users-service): integer values only (`value: i64`), seeded in code, unknown keys refused, validated per key. Read by other services through caches (60 s in authority/gateway/messages, 30 s block cache in location).

**Tiers and features** (authority, `meta_tiers`, `meta_features`): a tier has radii; a feature has `min_tier`; the authority resolves them per request at `/verify` and the gateway passes them on in the signed assertion. This is the model to copy for permissions.

**Nicknames**: validated in three places separately (register, profile update, venue name sync), by BYTE length 2-32 (not characters: Thai/Chinese/emoji names are limited to about 10 characters), no normalisation, no reserved list, not unique (owner decision, stays).

## 2. Problems found in bootstrap and deletion (item 1)
1. Bootstrap needs the user's ObjectId (database access), a redeploy and a manual cleanup. Clumsy and easy to get wrong.
2. **Race on a fresh install:** whoever registers first claims the single slot. A stranger can do it before the owner; the owner is then locked out (closed gate) until an admin exists, and the only way out is promoting the stranger or editing the database.
3. With zero admins the gate stays closed and nothing can be managed; recovery is database-only.
4. **Last-admin rule is not atomic** (check, then delete): two admins deleting at once can leave zero. Role changes have no last-admin rule at all; with `SELF_PROMOTION_GUARD=off` the last admin can demote themselves; two admins can demote each other concurrently.
5. **Deletion is not atomic and not complete:** four independent operations (the user may be gone while messages remain); it does not remove `blocks` (both directions), `notifications`, guest `sessions`, or the `meta_registration` claim; with `LOCATION_STORE=memory` (the default) deleting the `locations` collection does nothing, so the deleted user stays visible on the map until the 10-minute TTL.
6. The cascade writes into collections owned by other services. It only works while every service shares one database.
7. There is no account suspend or ban (only sign-out, role, tier): abuse handling is missing.

## 3. Proposal for items 1 and 2 (decisions needed from the owner)
**Bootstrap:** replace the ObjectId mechanism by a one-time setup code. `ADMIN_SETUP_CODE` (random, set on Railway) is entered in the registration form (fresh install) or in "claim admin" for an existing logged-in account (recovery). Only while zero admins exist. No stranger race (needs the code), no ObjectId lookup, no redeploy. The old variable is removed (no legacy).
**Admin invariants:** one guard document with the admin set; demote/delete use a conditional atomic update ("at least one admin remains"); applies to role change, deletion and the self-guard off case.
**Deletion:** soft first (disable the account, bump the token version, drop it from the location store), then purge through each owning service (`DELETE /internal/accounts/{id}`, idempotent, retried via a `deletion_jobs` document). Covers blocks, notifications, sessions, location memory. Add an admin "suspend account" action.
**Reserved nicknames:** a typed admin setting (list, not integer) stored in its own collection and edited in the admin settings. ONE shared `validate_nickname()` used by register, profile update, venue name and admin edits; matching on a normalised skeleton (NFKC, case fold, zero-width and bidi characters removed, spaces and punctuation ignored, common look-alike letters mapped), with exact, prefix and contains rules (for example `admin*`, `support`, `helpdesk`, `claude*`). Exempt: accounts holding a `nickname.reserved` permission (admins, AI help-desk accounts). Checked against the database at write time, so it is consistent on every instance with no cache. Existing holders of a newly reserved name are listed for the admin to rename (not silently changed). Also fix bytes versus characters. Because names are not unique (owner decision), a server-set staff badge on the profile is the real defence against impersonation; the reserved list only stops the obvious ones.
**Granular admin rights:** `permissions: [..]` (and an optional `scope`) on the user document: `users.manage`, `users.suspend`, `settings.edit`, `tiers.manage`, `nicknames.manage`, `admins.manage`, and so on. The `admin` role stays as superuser (all permissions, global scope); new roles such as `moderator` carry a list. The authority resolves permissions at `/verify` like features, the gateway puts them into the assertion, and handlers ask `require_permission("...")` instead of comparing the role string (about 25 call sites). Anti-escalation: nobody can grant a permission they do not hold; only superusers grant `admins.manage`; the self-change guard covers permissions. Add an audit log (`admin_audit`: who, what, target, when); none exists today. Scope per region or instance: see section 5.
**Same settings on all instances:** the source of truth is one database. Security-relevant reads (permissions, reserved names) go to the database at the moment of the decision. Tunables are polled (today up to 60 s stale); add a `settingsVersion` counter so instances can refresh immediately and report the version they run.

## 4. Can it run as several instances, in several places? (item 3)
**Several instances of one service behind a load balancer (same Railway project, replicas):** mostly yes. Stateless against MongoDB: authority, users, blocks, messages, favourites, server. Revocation list, token versions, registration claim, settings are all in MongoDB. Instances share one signing key per service (correct for Ed25519 service tokens). WebSockets in the gateway poll the services every 2-5 s per connection, so any gateway instance can serve any user (the load balancer must allow long-lived WebSockets). What breaks:
- **location with `LOCATION_STORE=memory` (the default):** each instance holds a different subset of users, so "nearby" is wrong. Needs the `db` store, or routing by map cell to one instance.
- **gateway rate limits are per instance** (in memory): with N instances the effective limit is N times higher and a restart resets it.
- `/csp-report` key is random per start: a report to another instance is refused (harmless, noted).
- Every instance creates indexes, seeds and runs sweeps at start (idempotent, only duplicate work). `TRUSTED_PROXY_HOPS` must be re-measured if anything (CDN, load balancer) is put in front.

**Moving one service to another Railway project:** the URLs are configuration (`*_SERVICE_URL`, host allowlist, http or https) so it is technically possible, but it is a bad idea today: (a) all services share one MongoDB and read each other's collections (location, messages and favourites read `users` and `blocks`; users writes `locations`, `messages`, `favourites`, `blocks`; favourites reads `locations`), so a remote service needs the database exposed over the internet; (b) the internal endpoints would become public, leaving only the service token as protection (no IP allowlist or mutual TLS); (c) latency: many queries per request would cross regions. Move a whole cell (below), not a single service.

**Geo persistence and "sharding":** the existing "shards" are a spatial grid (cell key, default 2 km) used as an in-memory index and an indexed field in MongoDB. They do NOT spread data over databases, but cells are the right unit for it: a nearby query only needs the cells around the user. Positions are short-lived (10 minutes) and messages 4 hours, so regional copies are acceptable; users, favourites and blocks are long-lived and shared.

**Verdict (judgement):** one region with replicas is a small, safe step (use the db location store, move rate limits to a shared store or accept the multiplication). Several regions is feasible but needs a deliberate redesign, not just more instances, because identity, favourites and blocks are global while positions and messages are local.

## 5. Suggested target: one control plane, several regional cells
- **Control plane (one, global):** authority, users (profiles, admin, settings, permissions), tiers and features, blocks, favourites, registration, token issuing, revocation list, admin UI. One primary MongoDB (replica set, read replicas elsewhere). Only here do admins exist: remote cells need no admin, they only verify tokens (public keys, already the case).
- **Cell (per region):** gateway, location, messages, its own MongoDB with short-lived data only. Cells ask the control plane for identity (`/verify`, favourites check, blocks), with a short cache (the 30 s assertion lag is already accepted; revocation lag becomes that cache lag).
- **Routing:** a `region` on each user (or cell-to-region table for positions); messaging needs mutual favourites within range, so sender and recipient are normally in the same region; border cases go through the control plane.
- **Admin scope:** permissions carry an optional region scope; regional moderators act only on users or settings of their region.
- **Prerequisites (in order):** (1) one atomic, owner-service deletion and an event/API contract instead of direct cross-collection writes; (2) permissions model; (3) shared `validate_nickname`; (4) location `db` store as default and cell routing; (5) shared rate-limit store; (6) mutual TLS or an IP allowlist for any cross-project call; (7) IaC (`.railway/railway.ts` is TypeScript, so a cell can be a function called once per region).
- **Security of distribution:** service keys per service name still work for N instances; cross-project calls need TLS plus the Ed25519 service token plus an allowlist; clocks must be synchronised (assertions live 30 s); a key rotation with N instances needs the receivers to list old and new public keys first (already supported).

## 6. Services on other machines: how they authenticate and what stays closed (owner question 2026-12-02; not urgent)
**Today:** each calling service signs a 60-second Ed25519 service token with its own private key; receivers check it against configured public keys and each internal endpoint names the services allowed to call it (`require_caller`); the user's identity travels in a signed 30-second per-service assertion from the gateway. Nobody "requests" a token; trust boundary = Railway's private network.
**For a service on another machine:**
1. TLS everywhere; mutual TLS (a client certificate per service, from a private CA) where TLS is terminated under our control. Railway ends TLS at its edge for public domains, so a client certificate never reaches the service there: do not rely on mTLS on Railway public domains.
2. Best: do NOT expose internal services at all. Join machines over a private overlay network (WireGuard or Tailscale); the existing token check is then the second layer.
3. One key per INSTANCE (`location-eu1`), not per service name, so one machine can be revoked by removing its public key; endpoint rules then allow a role (`location`), not an exact name. Needs a small mapping in `bbn-auth` (the library enforces sub == key id).
4. Audience in service tokens (a token meant for messages must not work at users): a hmmly-auth library change, requested from its agent (2026-12-02, "future plan").
5. Enrolment by script (like `scripts/generate-railway-keys.sh`): create the instance key pair, add its public key to the receivers, print nothing secret.
6. Replay: short lifetime, TLS, a token id.
**Not recommended:** a central token issuer (a service logs in to the authority to get a token): a new dependency, remote regions fail when the authority is far or down, and it still needs a first secret.
**Does this stop people using an internal API directly if it has a public URL?** Without the private key nobody gets past the token check (stronger than the website rule: no browser to imitate, only a key). They can still reach the endpoint (flooding, probing code before the token check), which mutual TLS or no public exposure removes. The USER-facing API cannot be made unusable for a determined script (see the closed API in README): only discouraged and rate limited.

**Answer of the hmmly-auth agent (2026-12-02, positions only, nothing committed, no release planned):**
(1) `aud` on service tokens: worth building, no store needed, default off and additive; a receiver that calls `expect_audience` refuses any other or a missing value; the gateway's token cache then holds one token per target. (2) Several instances with their own key ids already work today (each kid with sub == kid). Map kid to role with an EXACT table in the adapter (`location-eu1 -> location`, `location-eu2 -> location`), NOT a prefix match (a prefix rule would let a future `location-evil` pass as `location`); only kids in the receiver's own config are trusted, so the table is the whole policy. No role claim (the signer would choose its own role). (3) No jti store for service tokens (60 s lifetime plus TLS, and `aud` makes a stolen token useless elsewhere); revisit only for a hop over an untrusted network, and then prefer mutual TLS or a shorter lifetime first. This replaces the "prefix" wording and item 6 above.
