// ============================================================
// bOOmbOOm.NOW! — crypto-worker.js (ES module worker)
// Runs as a SharedWorker (with regular Worker fallback for Safari).
// Private key is imported with extractable:false — it never leaves
// this worker. Only encrypted blobs, public keys, and message
// ciphertext/plaintext cross the thread boundary.
//
// The private key is stored wrapped by hmmly-keys ("hw1:" blob): Argon2id of the password AND the OPAQUE
// export key of the current login, AES-256-GCM, all inside the library (ui/scripts/keys-client/VERSION).
// The export key is kept here, in memory, for the session (setSession/endSession); it is not stored anywhere.
// hmmly-keys has had no independent human review (AI agents only); see docs.
// ============================================================

import initKeys, { wrap_private_key, unwrap_private_key, blob_needs_rewrap, derive_sealing_keypair, seal_to_key, open_sealed } from '../keys-client/hmmly_keys_wasm.js';
import { passwordNew } from './password-normalize.js';

const keysReady = initKeys();

const ECDH_PARAMS = { name: 'ECDH', namedCurve: 'P-256' };
const AES_PARAMS  = { name: 'AES-GCM', length: 256 };

let _privateKey = null;  // extractable: false — never exported
let _publicKey  = null;  // extractable: true  — public by definition
let _exportKey  = null;  // Uint8Array(64): OPAQUE export key of this session (never leaves the worker)
let _account    = null;  // stable account id (the token's sub) the key is bound to
// The headshot sealing key pair: DERIVED (one-way, label below) from the account key whenever that key is created
// or unlocked, never stored anywhere, wiped on lock and on logout. Sealing to a derived key instead of the account
// key keeps the message protocol (raw ECDH, no KDF) and the sealed box apart (hmmly-keys design-seal.md).
let _sealPrivate = null; // Uint8Array, PKCS#8 of the derived sealing key
let _sealPublic  = null; // Uint8Array(65), raw point
const HEADSHOT_LABEL = 'headshot/v1';

// ── Helpers ──────────────────────────────────────────────────

function buf2b64(buf) {
  const bytes = new Uint8Array(buf);
  let binary = '';
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]);
  return btoa(binary);
}

function b642buf(b64) {
  const bin = atob(b64);
  const buf = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
  return buf.buffer;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

function exportKeyFromB64(b64) {
  const k = new Uint8Array(b642buf(b64));
  if (k.length !== 64) throw new Error('Bad export key.');
  return k;
}

// ── Message binding (additional data of the AES-GCM message encryption) ─────
const MSG_VERSION = 1;
const MSG_LABEL   = 'bbn-msg/v1';

function lp(bytes) {
  const out = new Uint8Array(4 + bytes.length);
  new DataView(out.buffer).setUint32(0, bytes.length);
  out.set(bytes, 4);
  return out;
}

// lp(label) || lp(sender id) || lp(recipient id); both ids must be non-empty strings.
function messageAad(fromId, toId) {
  if (typeof fromId !== 'string' || typeof toId !== 'string' || !fromId || !toId) throw new Error('Missing message ids.');
  const parts = [lp(enc.encode(MSG_LABEL)), lp(enc.encode(fromId)), lp(enc.encode(toId))];
  const aad = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let o = 0;
  for (const p of parts) { aad.set(p, o); o += p.length; }
  return aad;
}

function wipe(bytes) { try { bytes.fill(0); } catch { /* best effort */ } }

// hmmly-keys throws plain strings (stable codes); WebCrypto throws Error objects.
function codeOf(e) { return typeof e === 'string' ? e : (e && e.message) || ''; }

// Opens an hw1 blob. Returns { pkcs8 } or { reason }. DECRYPT_FAILED means "wrong password / export key / account".
async function openV1(blob, password, exportKey, account) {
  await keysReady;
  // v0.5.0 zeroes its secret inputs: hand it a copy of the export key (see wrapV1).
  try {
    return { pkcs8: new Uint8Array(unwrap_private_key(blob, enc.encode(passwordNew(password)), exportKey.slice(), account)) };
  } catch (e) {
    return { reason: codeOf(e) === 'DECRYPT_FAILED' ? 'wrong_password' : 'bad_blob' };
  }
}

async function wrapV1(pkcs8, password, exportKey, account) {
  await keysReady;
  // hmmly-keys v0.5.0 overwrites its secret inputs with zeros: pass copies, the caller keeps its own.
  return wrap_private_key(pkcs8.slice(), enc.encode(passwordNew(password)), exportKey.slice(), account);
}

async function exportPublicKey(key) {
  return buf2b64(await crypto.subtle.exportKey('raw', key));
}

async function deriveSharedKey(theirPublicKeyB64) {
  const theirKey = await crypto.subtle.importKey(
    'raw', b642buf(theirPublicKeyB64), ECDH_PARAMS, false, []
  );
  return crypto.subtle.deriveKey(
    { name: 'ECDH', public: theirKey }, _privateKey, AES_PARAMS, false, ['encrypt', 'decrypt']
  );
}

// ── Surviving a page change ──────────────────────────────────
// A browser ends a (shared) worker as soon as its page goes away, and this app is made of pages: without this the
// unlocked key (and the sign-in secret) would be gone at EVERY page change and a person who just signed in would be
// asked to sign in again on the next page, forever. So the UNLOCKED key is kept in IndexedDB as the non-extractable
// CryptoKey it already is (nobody can read its bytes), with the public key and the account id, for at most
// KEEP_UNLOCKED_MS. It is deleted on lock, on logout and when it has expired. The export key, the password and the
// headshot key are NEVER stored: after a lock the person signs in again, as before.
// How long: it follows the person's own inactivity limit. The default is the default inactivity limit; the page extends it
// while the person is active and shortens it to the hidden-tab limit when the tab is hidden (keepUnlocked), so a tab
// that the browser freezes or closes cannot keep the key alive past those limits (no timer has to run for that).
const KEEP_UNLOCKED_MS = 15 * 60 * 1000;
const KEEP_MIN_MS = 10 * 1000, KEEP_MAX_MS = 2 * 60 * 60 * 1000;   // the minimum is the lock module's own minimum limit
let _keptPublicB64 = null;
const IDB_NAME = 'bbn-crypto', IDB_STORE = 'session', IDB_ID = 'unlocked';

function idbOpen() {
  return new Promise((resolve, reject) => {
    const r = indexedDB.open(IDB_NAME, 1);
    r.onupgradeneeded = () => r.result.createObjectStore(IDB_STORE);
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}
async function idbDo(mode, fn) {
  const db = await idbOpen();
  try {
    return await new Promise((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, mode);
      const req = fn(tx.objectStore(IDB_STORE));
      tx.oncomplete = () => resolve(req?.result);
      tx.onerror = tx.onabort = () => reject(tx.error);
    });
  } finally { db.close(); }
}

async function rememberUnlocked(publicKeyB64) {
  try {
    if (!_privateKey || !_account || !publicKeyB64) return;
    await idbDo('readwrite', (s) => s.put({ account: _account, privateKey: _privateKey, publicKeyB64, sealPublicB64: sealPublicB64(), expiresAt: Date.now() + KEEP_UNLOCKED_MS }, IDB_ID));
    _keptPublicB64 = publicKeyB64;
  } catch { /* the person then signs in again after a page change: never fatal */ }
}
function sealPublicB64() { return _sealPublic ? buf2b64(_sealPublic) : null; }
async function forgetUnlocked() {
  _keptPublicB64 = null;
  try { await idbDo('readwrite', (s) => s.delete(IDB_ID)); } catch { /* nothing to forget */ }
}
async function restoreUnlocked() {
  try {
    const rec = await idbDo('readonly', (s) => s.get(IDB_ID));
    if (!rec) return;
    if (!(rec.expiresAt > Date.now()) || !rec.privateKey || !rec.publicKeyB64 || !rec.account) { await forgetUnlocked(); return; }
    _publicKey  = await crypto.subtle.importKey('raw', b642buf(rec.publicKeyB64), ECDH_PARAMS, true, []);
    _privateKey = rec.privateKey;
    _account    = rec.account;
    _keptPublicB64 = rec.publicKeyB64;
    // The PUBLIC sealing key only (it can seal, never open): a headshot can be stored after a page change, while opening
    // one still needs the account unlocked in this page's session.
    if (typeof rec.sealPublicB64 === 'string' && rec.sealPublicB64) {
      const pub = new Uint8Array(b642buf(rec.sealPublicB64));
      if (pub.length === 65 && pub[0] === 0x04) _sealPublic = pub;
    }
  } catch { _privateKey = null; _publicKey = null; /* nothing restored: locked */ }
}
// Every command waits for this, so a page that starts asks the restored worker, never a half-started one.
const restored = restoreUnlocked();

function wipeSealKeys() {
  if (_sealPrivate) wipe(_sealPrivate);
  _sealPrivate = null;
  _sealPublic  = null;
}

// Derive the sealing key pair from the account key's PKCS#8 (only available while the key is created or unwrapped).
// The headshot is an OPTIONAL feature: if the derivation fails for any reason the account still unlocks and messages
// still work, there is simply no sealing key (sealing then refuses). It must never be able to block an unlock.
function deriveSealKeys(pkcs8) {
  wipeSealKeys();
  try {
    const d = derive_sealing_keypair(pkcs8, new TextEncoder().encode(HEADSHOT_LABEL));
    _sealPrivate = new Uint8Array(d.privateKey);
    _sealPublic  = new Uint8Array(d.publicKey);
    try { wipe(d.privateKey); } catch { /* the copy that came out of wasm; best effort */ }
  } catch {
    wipeSealKeys();
    console.warn('[Crypto] headshot key not derived');   // no error object: it could carry key material
  }
}

// The headshot is bound to the account: a sealed headshot of one account does not open for another.
function headshotContext() {
  if (!_account) throw new Error('NEEDS_LOGIN');
  return new TextEncoder().encode(`bbn/headshot/v1/${_account}`);
}

function wipeSession() {
  forgetUnlocked();
  wipeSealKeys();
  if (_exportKey) wipe(_exportKey);
  _exportKey = null;
  _account   = null;
}

// ── Commands ─────────────────────────────────────────────────

const CMD = {

  // Session secrets: the export key of the login/registration that just happened and the account id.
  setSession({ exportKeyB64, account }) {
    if (!account) throw new Error('Missing account.');
    wipeSession();
    _exportKey = exportKeyFromB64(exportKeyB64);
    _account   = String(account);
    return {};
  },

  async endSession() {
    wipeSession();
    await forgetUnlocked();
    return {};
  },

  hasSession() {
    return { has: _exportKey !== null && _account !== null };
  },

  // New key pair, wrapped with this session's export key. Needs a session (registration or login).
  async setup({ password }) {
    if (!_exportKey || !_account) throw new Error('NEEDS_LOGIN');
    // Generate extractable:true to export PKCS8, then re-import as non-extractable
    const keypair = await crypto.subtle.generateKey(ECDH_PARAMS, true, ['deriveKey']);
    const pkcs8   = new Uint8Array(await crypto.subtle.exportKey('pkcs8', keypair.privateKey));
    let encBlob;
    try {
      encBlob   = await wrapV1(pkcs8, password, _exportKey, _account);
      _privateKey = await crypto.subtle.importKey('pkcs8', pkcs8, ECDH_PARAMS, false, ['deriveKey']);
      await keysReady;
      deriveSealKeys(pkcs8);
    } finally { wipe(pkcs8); }
    _publicKey = keypair.publicKey;
    const publicKeyB64 = await exportPublicKey(_publicKey);
    await rememberUnlocked(publicKeyB64);
    return { publicKeyB64, encBlob };
  },

  // Result: { ok:true, newBlob? } or { ok:false, reason: 'wrong_password' | 'needs_login' | 'bad_blob' }.
  // newBlob is set when the stored blob should be replaced because its parameters are weaker than today's.
  async unlock({ encBlob, password, publicKeyB64 }) {
    let pkcs8 = null;
    try {
      if (typeof encBlob !== 'string') return { ok: false, reason: 'bad_blob' };
      if (!_exportKey || !_account) return { ok: false, reason: 'needs_login' };
      const r = await openV1(encBlob, password, _exportKey, _account);
      if (!r.pkcs8) return { ok: false, reason: r.reason };
      pkcs8 = r.pkcs8;
      await keysReady;
      let newBlob = null;
      if (blob_needs_rewrap(encBlob)) {
        // Wrap, open it again and compare before anything is replaced; a failure keeps the old blob.
        try {
          const candidate = await wrapV1(pkcs8, password, _exportKey, _account);
          const check = await openV1(candidate, password, _exportKey, _account);
          if (check.pkcs8 && check.pkcs8.length === pkcs8.length && check.pkcs8.every((v, i) => v === pkcs8[i])) newBlob = candidate;
          if (check.pkcs8) wipe(check.pkcs8);
        } catch { /* keep the old blob */ }
      }
      _privateKey = await crypto.subtle.importKey('pkcs8', pkcs8, ECDH_PARAMS, false, ['deriveKey']);
      _publicKey  = await crypto.subtle.importKey('raw', b642buf(publicKeyB64), ECDH_PARAMS, true, []);
      deriveSealKeys(pkcs8);
      await rememberUnlocked(publicKeyB64);
      return { ok: true, newBlob };
    } catch {
      _privateKey = null; _publicKey = null; wipeSealKeys();
      return { ok: false, reason: 'bad_blob' };
    } finally { if (pkcs8) wipe(pkcs8); }
  },

  // The page tells how long the unlocked key may be kept from now (its inactivity limit while the person is active,
  // its hidden-tab limit while the tab is hidden). Nothing happens when there is no unlocked key.
  async keepUnlocked({ ms }) {
    if (!_privateKey || !_account || !_keptPublicB64) return {};
    const keep = Math.min(KEEP_MAX_MS, Math.max(KEEP_MIN_MS, Number(ms) || KEEP_UNLOCKED_MS));
    await idbDo('readwrite', (s) => s.put({ account: _account, privateKey: _privateKey, publicKeyB64: _keptPublicB64, sealPublicB64: sealPublicB64(), expiresAt: Date.now() + keep }, IDB_ID)).catch(() => {});
    return {};
  },

  lock() {
    // The export key stays: unlocking needs the password too, and a page that stays open keeps working.
    _privateKey = null;
    _publicKey  = null;
    wipeSealKeys();
    return forgetUnlocked().then(() => ({}));
  },

  // Password change: open the blob with the OLD password and OLD export key, wrap it for the NEW password and
  // the NEW export key. Nothing is stored here; the caller sends the result together with the new OPAQUE
  // record in one request.
  async rewrap({ encBlob, oldPassword, oldExportKeyB64, newPassword, newExportKeyB64, account }) {
    let pkcs8 = null;
    try {
      const r = await openV1(encBlob, oldPassword, exportKeyFromB64(oldExportKeyB64), String(account));
      if (!r.pkcs8) throw new Error(r.reason);
      pkcs8 = r.pkcs8;
      return { encBlob: await wrapV1(pkcs8, newPassword, exportKeyFromB64(newExportKeyB64), String(account)) };
    } finally { if (pkcs8) wipe(pkcs8); }
  },

  isUnlocked() {
    return { unlocked: _privateKey !== null };
  },

  // The headshot (a JPEG, base64) sealed to the derived sealing key and bound to this account: only the owner,
  // with the account unlocked, can open it again. Needs the account key (created or unlocked in this session).
  async sealHeadshot({ jpegB64 }) {
    if (!_sealPublic) throw new Error('NO_SEALING_KEY');
    await keysReady;
    return { sealedB64: buf2b64(seal_to_key(_sealPublic, new Uint8Array(b642buf(jpegB64)), headshotContext())) };
  },

  // For the owner only, when they choose to show the headshot (for example an age check). Returns the JPEG as base64.
  async openHeadshot({ sealedB64 }) {
    if (!_sealPrivate) throw new Error('NO_SEALING_KEY');
    await keysReady;
    const jpeg = open_sealed(_sealPrivate, new Uint8Array(b642buf(sealedB64)), headshotContext());
    try { return { jpegB64: buf2b64(jpeg) }; } finally { wipe(jpeg); }
  },

  async getPublicKeyB64() {
    if (!_publicKey) return { publicKeyB64: null };
    return { publicKeyB64: await exportPublicKey(_publicKey) };
  },

  // Messages are bound to who sends them to whom: sender id, recipient id and a format label are authenticated
  // as additional data, so the server cannot relabel a message (for example reflect your own message back to you
  // as if the contact had sent it). `v: 1` is required on decryption, so stripping it is no way to a weaker format.
  async encryptMessage({ plaintext, theirPublicKeyB64, fromId, toId }) {
    if (!_privateKey) throw new Error('No private key loaded.');
    const aad       = messageAad(fromId, toId);
    const sharedKey = await deriveSharedKey(theirPublicKeyB64);
    const iv        = crypto.getRandomValues(new Uint8Array(12));
    const encrypted = await crypto.subtle.encrypt(
      { name: 'AES-GCM', iv, additionalData: aad }, sharedKey, enc.encode(plaintext)
    );
    return { v: MSG_VERSION, ivB64: buf2b64(iv.buffer), cipherB64: buf2b64(encrypted) };
  },

  async decryptMessage({ payload, theirPublicKeyB64, fromId, toId }) {
    if (!_privateKey) throw new Error('No private key loaded.');
    if (!payload || payload.v !== MSG_VERSION) throw new Error('Unsupported message format.');
    const aad       = messageAad(fromId, toId);
    const sharedKey = await deriveSharedKey(theirPublicKeyB64);
    const decrypted = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: new Uint8Array(b642buf(payload.ivB64)), additionalData: aad },
      sharedKey,
      b642buf(payload.cipherB64)
    );
    return { plaintext: dec.decode(decrypted) };
  },

};

// ── Message dispatch ──────────────────────────────────────────

function makeHandler(port) {
  return async function ({ data }) {
    const { id, cmd, args } = data;
    try {
      await restored;
      const handler = CMD[cmd];
      if (!handler) throw new Error(`Unknown command: ${cmd}`);
      const result = await handler(args || {});
      port.postMessage({ id, ok: true, result });
    } catch (err) {
      port.postMessage({ id, ok: false, error: err.message });
    }
  };
}

// SharedWorker entry point
if (typeof SharedWorkerGlobalScope !== 'undefined') {
  self.onconnect = function (e) {
    const port = e.ports[0];
    port.onmessage = makeHandler(port);
    port.start();
  };
} else {
  // Regular Worker fallback (Safari, iOS) — keys survive the current page only
  self.onmessage = makeHandler({ postMessage: (msg) => self.postMessage(msg) });
}
