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
- There is no legacy path: the old PBKDF2 blobs and non-NFC passwords were removed together with the old accounts
  (owner deleted the users before the first deploy of this scheme).
- No recovery key and no server escrow: a reset password means the old messages cannot be read again.
- `OPAQUE_SERVER_SETUP` is part of every wrap key. Losing or regenerating it makes all `hw1:` blobs unreadable. The
  owner accepted this (accounts are short-lived; no backups wanted).

Rebuild check: `scripts/build-keys-wasm.sh --verify` (client from tag `v0.2.0`); `scripts/build-auth-wasm.sh --verify`.


## Contacts' keys: pinning, hard block, optional fingerprint
A contact's key never changes in bbn (the private key is wrapped on the server and opened on every device, a
password change only re-wraps it, there is no recovery, a deleted account that registers again is a NEW account id).
So the same account id with a different key means a swap by the server, the database or someone with a stolen token.

- `ui/scripts/lib/key-pins.js` pins every contact's key on this device (hmmly-keys `observe_key`, pin = hash in
  localStorage per viewer and contact). `messages.js` `getPublicKey()` is the one choke point for encrypting and
  decrypting, so the check cannot be skipped. A changed, malformed (not 65 bytes with `0x04`) or unreadable pin
  blocks sending AND reading for that contact. There is no "accept" action (`accept_key_change` is not used).
- The users service refuses to change an account's public key once it is set (`KEY_LOCKED`, 409), also in the
  password-change request. First set and re-sending the same key (with a new wrapped private key) are allowed.
- Clearing the browser's data resets all pins to "first seen"; the UI text says so, and says the code was reviewed
  only by AI agents.
- Optional fingerprint (safety number: 32 digits, both users see the same): thread menu "Security key" opens a panel
  with the digits and "We compared the numbers" (marks the pin verified, so a later change is reported as a change
  of a verified contact). It covers a swap before the first contact, which pinning cannot. Switch: server env
  `KEY_FINGERPRINT=on|off` (default on, any other value stops the server). Pinning and the block ignore the switch.
