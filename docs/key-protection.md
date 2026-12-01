# How the private messaging key is protected

> **Review status:** the libraries below (`hmmly-auth`, `hmmly-keys`) and their use in bbn were designed, written
> and reviewed only by AI agents, with independent re-implementations of the test vectors. There has been **no
> independent human cryptographic review**. Do not describe this to users as audited.

Each user has a P-256 key pair for messages. The public key is stored in the clear; the private key is stored on
the server only as one opaque string (`hw1:` blob, built by `hmmly-keys`, vendored in `ui/scripts/keys-client/`):

- wrap key = HKDF( Argon2id(password) , OPAQUE export key of the current record ), AES-256-GCM, bound to the
  account id (the token's `sub`). Argon2id: 64 MiB, 3 passes (accepted range in v0.2.0: 32-128 MiB, 2-4 passes).
- A stolen database alone does not allow offline guessing: the OPAQUE export key needs the server's OPAQUE secret.
  With the database and that secret an attacker still pays Argon2id per guess. A weak password stays weak.
- The export key and the account id are kept in the crypto worker's memory for the session (`setSession` /
  `endSession`), never stored. After a page reload in a browser without shared workers (older Safari) they are gone;
  unlocking then asks the user to sign in again (`lock.needs_login.error`). Owner decision: keep it that way until
  users complain.
- Password change: the blob is re-wrapped in the browser for the new password and the new record's export key and
  is stored in the SAME request as the new OPAQUE record (`/users/me/password/finish`), so both change or neither.
- Passwords are normalized to NFC once (`ui/scripts/lib/password-normalize.js`) before OPAQUE and the wrap. Accounts
  from before that also accept the raw form (tried second).
- Old PBKDF2 blobs (JSON) still open with the password alone. When a session exists they are wrapped as `hw1:`,
  opened again and compared, then stored (unlock step); otherwise nothing changes.
- No recovery key and no server escrow: a reset password means the old messages cannot be read again.
- `OPAQUE_SERVER_SETUP` is part of every wrap key. Losing or regenerating it makes all `hw1:` blobs unreadable. The
  owner accepted this (accounts are short-lived; no backups wanted).

Rebuild check: `scripts/build-keys-wasm.sh --verify` (client from tag `v0.2.0`); `scripts/build-auth-wasm.sh --verify`.
Not done yet: key fingerprints and key-change warnings (`hmmly-keys` part B2, API `observe_key`, ...).
