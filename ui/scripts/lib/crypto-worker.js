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
// Blobs from before (PBKDF2 JSON) can still be opened and are replaced by a wrapped one at the next unlock.
// hmmly-keys has had no independent human review (AI agents only); see docs.
// ============================================================

import initKeys, { wrap_private_key, unwrap_private_key, blob_needs_rewrap } from '../keys-client/hmmly_keys_wasm.js';
import { passwordForms, passwordNew } from './password-normalize.js';

const keysReady = initKeys();

const ECDH_PARAMS = { name: 'ECDH', namedCurve: 'P-256' };
const AES_PARAMS  = { name: 'AES-GCM', length: 256 };
const PBKDF2_ITER = 200000;
const PBKDF2_HASH = 'SHA-256';

let _privateKey = null;  // extractable: false — never exported
let _publicKey  = null;  // extractable: true  — public by definition
let _exportKey  = null;  // Uint8Array(64): OPAQUE export key of this session (never leaves the worker)
let _account    = null;  // stable account id (the token's sub) the key is bound to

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

function wipe(bytes) { try { bytes.fill(0); } catch { /* best effort */ } }

// hmmly-keys throws plain strings (stable codes); WebCrypto throws Error objects.
function codeOf(e) { return typeof e === 'string' ? e : (e && e.message) || ''; }

const isV1 = (blob) => typeof blob === 'string' && blob.startsWith('hw1:');

// Opens a v1 blob with each accepted password form (NFC first, raw second for older accounts).
// Returns { pkcs8, form } or { reason }. DECRYPT_FAILED means "wrong password / export key / account".
async function openV1(blob, password, exportKey, account) {
  await keysReady;
  for (const form of passwordForms(password)) {
    try {
      return { pkcs8: new Uint8Array(unwrap_private_key(blob, enc.encode(form), exportKey, account)), form };
    } catch (e) {
      if (codeOf(e) !== 'DECRYPT_FAILED') return { reason: 'bad_blob' };
    }
  }
  return { reason: 'wrong_password' };
}

async function wrapV1(pkcs8, password, exportKey, account) {
  await keysReady;
  return wrap_private_key(pkcs8, enc.encode(passwordNew(password)), exportKey, account);
}

async function deriveKeyFromPassword(password, saltB64) {
  const keyMaterial = await crypto.subtle.importKey(
    'raw', enc.encode(password), 'PBKDF2', false, ['deriveKey']
  );
  return crypto.subtle.deriveKey(
    { name: 'PBKDF2', salt: b642buf(saltB64), iterations: PBKDF2_ITER, hash: PBKDF2_HASH },
    keyMaterial, AES_PARAMS, false, ['encrypt', 'decrypt']
  );
}

async function exportPublicKey(key) {
  return buf2b64(await crypto.subtle.exportKey('raw', key));
}

async function decryptPkcs8(blob, password) {
  const aesKey = await deriveKeyFromPassword(password, blob.saltB64);
  const iv     = new Uint8Array(b642buf(blob.ivB64));
  return crypto.subtle.decrypt({ name: 'AES-GCM', iv }, aesKey, b642buf(blob.encryptedB64));
}

async function deriveSharedKey(theirPublicKeyB64) {
  const theirKey = await crypto.subtle.importKey(
    'raw', b642buf(theirPublicKeyB64), ECDH_PARAMS, false, []
  );
  return crypto.subtle.deriveKey(
    { name: 'ECDH', public: theirKey }, _privateKey, AES_PARAMS, false, ['encrypt', 'decrypt']
  );
}

function wipeSession() {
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

  endSession() {
    wipeSession();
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
    } finally { wipe(pkcs8); }
    _publicKey = keypair.publicKey;
    return { publicKeyB64: await exportPublicKey(_publicKey), encBlob };
  },

  // Result: { ok:true, newBlob? } or { ok:false, reason: 'wrong_password' | 'needs_login' | 'bad_blob' }.
  // newBlob is set when the stored blob should be replaced (legacy blob migrated, or weaker parameters).
  async unlock({ encBlob, password, publicKeyB64 }) {
    let pkcs8 = null, migrate = false;
    try {
      if (isV1(encBlob)) {
        if (!_exportKey || !_account) return { ok: false, reason: 'needs_login' };
        const r = await openV1(encBlob, password, _exportKey, _account);
        if (!r.pkcs8) return { ok: false, reason: r.reason };
        pkcs8 = r.pkcs8;
        await keysReady;
        migrate = blob_needs_rewrap(encBlob);
      } else {
        // Legacy PBKDF2 blob: opened with the password only, replaced by a wrapped one when a session exists.
        for (const form of passwordForms(password)) {
          try { pkcs8 = new Uint8Array(await decryptPkcs8(encBlob, form)); break; } catch { /* next form */ }
        }
        if (!pkcs8) return { ok: false, reason: 'wrong_password' };
        migrate = true;
      }
      let newBlob = null;
      if (migrate && _exportKey && _account) {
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
      return { ok: true, newBlob };
    } catch {
      _privateKey = null; _publicKey = null;
      return { ok: false, reason: 'bad_blob' };
    } finally { if (pkcs8) wipe(pkcs8); }
  },

  lock() {
    // The export key stays: unlocking needs the password too, and a page that stays open keeps working.
    _privateKey = null;
    _publicKey  = null;
    return {};
  },

  // Password change: open the blob with the OLD password and OLD export key (or the legacy blob with the old
  // password), wrap it for the NEW password and the NEW export key. Nothing is stored here; the caller sends
  // the result together with the new OPAQUE record in one request.
  async rewrap({ encBlob, oldPassword, oldExportKeyB64, newPassword, newExportKeyB64, account }) {
    let pkcs8 = null;
    try {
      if (isV1(encBlob)) {
        const r = await openV1(encBlob, oldPassword, exportKeyFromB64(oldExportKeyB64), String(account));
        if (!r.pkcs8) throw new Error(r.reason);
        pkcs8 = r.pkcs8;
      } else {
        for (const form of passwordForms(oldPassword)) {
          try { pkcs8 = new Uint8Array(await decryptPkcs8(encBlob, form)); break; } catch { /* next form */ }
        }
        if (!pkcs8) throw new Error('wrong_password');
      }
      return { encBlob: await wrapV1(pkcs8, newPassword, exportKeyFromB64(newExportKeyB64), String(account)) };
    } finally { if (pkcs8) wipe(pkcs8); }
  },

  isUnlocked() {
    return { unlocked: _privateKey !== null };
  },

  async getPublicKeyB64() {
    if (!_publicKey) return { publicKeyB64: null };
    return { publicKeyB64: await exportPublicKey(_publicKey) };
  },

  async encryptMessage({ plaintext, theirPublicKeyB64 }) {
    if (!_privateKey) throw new Error('No private key loaded.');
    const sharedKey = await deriveSharedKey(theirPublicKeyB64);
    const iv        = crypto.getRandomValues(new Uint8Array(12));
    const encrypted = await crypto.subtle.encrypt(
      { name: 'AES-GCM', iv }, sharedKey, enc.encode(plaintext)
    );
    return { ivB64: buf2b64(iv.buffer), cipherB64: buf2b64(encrypted) };
  },

  async decryptMessage({ payload, theirPublicKeyB64 }) {
    if (!_privateKey) throw new Error('No private key loaded.');
    const sharedKey = await deriveSharedKey(theirPublicKeyB64);
    const decrypted = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: new Uint8Array(b642buf(payload.ivB64)) },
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
