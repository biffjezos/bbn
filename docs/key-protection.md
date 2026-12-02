# How messages and message keys are protected

> **Review status:** the libraries below (`hmmly-auth`, `hmmly-keys`) and their use in bbn were designed, written
> and reviewed only by AI agents, with independent re-implementations of the test vectors. There has been **no
> independent human cryptographic review**. Do not describe this to users as audited.

## 1. Threat model (what is defended against, what is not)

| Adversary | What they get | Defence | Residual risk |
|---|---|---|---|
| Reads the database only | Public keys, OPAQUE records, wrapped private keys, message ciphertext | The wrap key needs the OPAQUE export key, which needs the server's OPAQUE secret; messages need a private key | None offline without the OPAQUE secret |
| Reads the database AND `OPAQUE_SERVER_SETUP` (full server compromise) | Can test passwords offline against a wrapped key | Argon2id per guess (see 2) | A weak password falls. **The whole scheme then rests on this one secret staying private.** |
| Network observer | Ciphertext, metadata (who writes to whom, when) | TLS, end-to-end encryption | Metadata is visible to the server and to anyone who sees the traffic |
| Malicious server or database writer swaps a contact's public key | Can read new messages to that contact | Pinning plus hard block, fingerprint comparison, the server refuses key changes (see 4) | A swap before the first contact is invisible unless users compare the safety number |
| Malicious server relabels or reflects messages | Could show a message as coming from someone else | Sender id, recipient id and a format version are authenticated with every message (see 3) | Replay or deletion of a message by the server is not prevented |
| Stolen login token | Can act as the user on the API | Token expiry and version, the key cannot be changed through the API | Cannot read messages: the private key needs the password and the OPAQUE export key |
| Malicious code delivered to the browser (server operator, XSS, extension) | Everything the page can see | CSP enforce, no inline script, vendored assets | **Not defended.** Whoever controls the delivered code controls the user. |
| Compromised unlocked device | The unwrapped key and all stored messages | Session lock, key non-extractable in WebCrypto | Past messages are readable (no forward secrecy) |

## 2. The wrapped private key

Each user has a P-256 key pair for messages. The public key is stored in the clear; the private key is stored on
the server only as one opaque string (`hw1:` blob, built by `hmmly-keys`, vendored in `ui/scripts/keys-client/`):

- wrap key = HKDF( Argon2id(password) , OPAQUE export key of the current record ), AES-256-GCM, bound to the
  account id (the token's `sub`). Argon2id is 128 MiB and 3 passes (`hmmly-keys` v0.3.0; the library accepts 32-256
  MiB and 2-6 passes). Blobs made with weaker parameters, such as the 64 MiB ones of v0.2.0, are re-wrapped at the
  next unlock: the worker wraps, opens the result again, compares, and only then the new blob replaces the old one
  (the server accepts it because the public key stays the same). Cost: about 0.4 s per derivation in headless
  Chromium on a desktop-class machine. At 128 MiB, registration and login worked without problems on a Redmi
  25028RN03L (4 GB RAM; owner test, 2026-12-02). iOS Safari has not been tested.
- A stolen database alone does not allow offline guessing. With the database and the OPAQUE secret an attacker pays
  Argon2id per guess, which is expensive but finite: a weak password stays weak (the minimum is 8 characters).
- The export key and the account id are kept in the crypto worker's memory for the session (`setSession` /
  `endSession`), never stored. After a page reload in a browser without shared workers (older Safari) they are gone;
  unlocking then asks the user to sign in again (`lock.needs_login.error`). Owner decision: keep it that way until
  users complain.
- Password change: the blob is re-wrapped in the browser for the new password and the new record's export key. The
  new OPAQUE record, the new blob and the token version are written by ONE update of the user's document in
  `/users/me/password/finish` (a single-document update is atomic in MongoDB), so both change or neither. A failure
  before that request changes nothing.
- Passwords are normalized to Unicode NFC once (`ui/scripts/lib/password-normalize.js`) before OPAQUE and the wrap.
  There is no raw-form or other legacy fallback: the old PBKDF2 blobs and non-NFC passwords were removed together
  with the old accounts (the owner deleted the users before the first deploy of this scheme).
- No recovery key and no server escrow. The app has no password reset: changing the password needs the current one.
  A user who forgot it cannot open the account again and registers a new one, which is a new account id and
  therefore a new contact for everyone else.
- `OPAQUE_SERVER_SETUP` is part of every wrap key. Losing or regenerating it makes all `hw1:` blobs unreadable. The
  owner accepted this (accounts are short-lived; no backups wanted).

Rebuild check: `scripts/build-keys-wasm.sh --verify` (client from tag `v0.3.0`); `scripts/build-auth-wasm.sh --verify`.

## 3. Messages

The sender derives an AES-256-GCM key from their private key and the recipient's public key; the recipient derives
the same key from the other pair. An outsider who knows both public keys cannot make a valid message: this is
static Diffie-Hellman, not a scheme where anyone can encrypt to a public key.

- **Binding.** Every message is encrypted with additional data `lp("bbn-msg/v1") || lp(sender id) || lp(recipient
  id)` and carries `v: 1` (required on decryption, so removing it is no downgrade). The server supplies the sender
  and recipient ids as plain metadata, but it cannot change them without the message failing to decrypt: a message
  reflected back to its author, or shown as coming from someone else, is refused. There is no fallback to the
  earlier format without binding; messages sent before this change cannot be read (they expire after 4 hours anyway).
- **No signatures, so no proof to third parties.** Both parties hold the key that produces a valid message, so a
  message proves nothing to anyone else about who wrote it (deniability, but also no non-repudiation).
- **No forward secrecy and no ratchet.** The key pair is long-lived. Anyone who obtains an unlocked private key can
  read every message still stored for that user (messages expire after 4 hours). A stolen token alone does not give
  the private key; a compromised unlocked device does.
- **Replay and deletion.** The server can still delete, delay or duplicate stored messages.
- The server stores the envelope `{ cipher }` and checks only its shape.

## 4. Contacts' keys: pinning, hard block, optional fingerprint

A contact's key never changes in bbn (the private key is wrapped on the server and opened on every device, a
password change only re-wraps it, there is no recovery, a deleted account that registers again is a NEW account id).
So the same account id with a different key means a swap by the server, the database or someone with a stolen token.

- `ui/scripts/lib/key-pins.js` pins every contact's key on this device (hmmly-keys `observe_key`, pin = hash in
  localStorage per viewer and contact). `messages.js` `getPublicKey()` is the one choke point for encrypting and
  decrypting, so the check cannot be skipped. A changed, malformed (not 65 bytes with `0x04`) or unreadable pin
  blocks sending AND reading for that contact. There is no "accept" action (`accept_key_change` is not used).
- The users service refuses to change an account's public key once it is set (`KEY_LOCKED`, 409), through the key
  upload and through the password change (the profile update no longer accepts keys; a guard test fails if another
  writer of the public key appears).
- **Pins live on one device.** Clearing the browser's data, a private window or a new browser starts every contact
  at "first seen" again, and a swap made before that point is then not detected. The UI text says so. This is
  inherent to trust on first use.
- **A swap before the first contact is not detected** by pinning. Only comparing the safety number over another
  channel covers it, and only if users do it.
- **A bad pin blocks that contact** until the browser's data is cleared (which also resets every other pin). Anything
  that can write the browser's storage is already running on the device; this is an accepted limit of failing closed.
- Optional fingerprint (safety number: 32 digits, both users see the same): thread menu "Security key" opens a panel
  with the digits and "We compared the numbers" (marks the pin verified, so a later change is reported as a change
  of a verified contact). Switch: server env `KEY_FINGERPRINT=on|off` (default on, any other value stops the
  server). Pinning and the block ignore the switch.
- The number shows that the keys on both sides match. It does not show who is behind an account.
