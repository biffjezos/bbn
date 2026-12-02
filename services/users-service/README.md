# users-service

Profile CRUD, crypto key storage and retrieval, password changes (including re-keying the encrypted private key blob), account deletion, admin user management (tier and role changes with `tokenVersion` bump).

## Required Environment Variables

`JWT_SECRET`, `SERVICE_SECRET`, `MONGO_URI`. Optional: `DB_NAME` (default `boomboom`), `PORT` (default 3002), `SELF_PROMOTION_GUARD` (`on` by default; `off` or `0` switches it off; any other value stops the service)

## Behaviour Settings

| Setting | Default | Effect |
|---|---|---|
| `SELF_PROMOTION_GUARD` | on (`on`/`1`; `off`/`0` to disable) | Prevents an admin from patching their own tier or role via the API, so nobody promotes themselves and an admin cannot demote themselves into leaving the app without one. A last admin also cannot delete their own account (409 `LAST_ADMIN`): make another account admin first. |