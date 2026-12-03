// ============================================================
// bOOmbOOm.NOW! — crypto.js (ES6 module)
// Thin proxy to crypto-worker.js.
// ============================================================

const workerUrl = '/scripts/lib/crypto-worker.js';

let port = null;

// ------------------ Worker Init ------------------
function initWorker() {
  try {
    if (typeof SharedWorker !== 'undefined') {
      const sw = new SharedWorker(workerUrl, { type: 'module', name: 'bbn-crypto' });
      port = sw.port;
      port.start();
      console.log('[Crypto] SharedWorker started.');
    } else {
      port = new Worker(workerUrl, { type: 'module' });
      console.log('[Crypto] Worker started (fallback).');
    }
  } catch (e) {
    console.error('[Crypto] Failed to start worker:', e);
    port = null;
  }
}

initWorker();

// ------------------ Internal State ------------------
let nextId = 0;
const pending = new Map();

// Shadow lock state (sync access)
let unlocked = false;

// ------------------ Message Handling ------------------
if (port) {
  port.onmessage = ({ data }) => {
    const p = pending.get(data.id);
    if (!p) return;

    pending.delete(data.id);

    if (data.ok) {
      p.resolve(data.result);
    } else {
      p.reject(new Error(data.error));
    }
  };
}

// ------------------ Core Send ------------------
function send(cmd, args = {}) {
  if (!port) {
    return Promise.reject(new Error('Crypto worker unavailable.'));
  }

  return new Promise((resolve, reject) => {
    const id = ++nextId;
    pending.set(id, { resolve, reject });
    port.postMessage({ id, cmd, args });
  });
}

// ------------------ Ready State ------------------
const readyPromise = send('isUnlocked')
  .then(r => { unlocked = r.unlocked; })
  .catch(() => {});

// ------------------ Public API ------------------
const BBNCrypto = {

  async ready() {
    return readyPromise;
  },

  isUnlocked() {
    return unlocked;
  },

  // Session secrets of the current login/registration (the OPAQUE export key, as base64, and the account id).
  // They live in the worker only and are dropped by endSession() (logout, account deletion).
  async setSession(exportKeyB64, account) {
    await send('setSession', { exportKeyB64, account });
  },

  async endSession() {
    unlocked = false;
    await send('endSession').catch(() => {});
  },

  async hasSession() {
    return (await send('hasSession')).has;
  },

  async setup(password) {
    const r = await send('setup', { password });
    unlocked = true;
    return r; // { publicKeyB64, encBlob }
  },

  // → { ok, reason?, newBlob? }  (reason: 'wrong_password' | 'needs_login' | 'bad_blob')
  async unlock(encBlob, password, publicKeyB64) {
    const r = await send('unlock', { encBlob, password, publicKeyB64 });
    unlocked = r.ok;
    return r;
  },

  lock() {
    unlocked = false;
    send('lock'); // fire-and-forget
  },

  // Wrapped key for a password change (nothing is stored by the worker).
  async rewrap(args) {
    const r = await send('rewrap', args);
    return r.encBlob;
  },

  async getPublicKeyB64() {
    const r = await send('getPublicKeyB64');
    return r.publicKeyB64;
  },

  // How long the unlocked key may be kept across page changes, from now (the page's inactivity / hidden-tab limits).
  keepUnlocked(ms) {
    send('keepUnlocked', { ms }).catch(() => {});
  },

  // The headshot (JPEG bytes) sealed so that only this account's owner can open it; returns base64 text.
  async sealHeadshot(jpegBytes) {
    let bin = '';
    for (let i = 0; i < jpegBytes.length; i++) bin += String.fromCharCode(jpegBytes[i]);
    const r = await send('sealHeadshot', { jpegB64: btoa(bin) });
    return r.sealedB64;
  },

  // Owner only (account unlocked): the sealed headshot as JPEG bytes.
  async openHeadshot(sealedB64) {
    const r = await send('openHeadshot', { sealedB64 });
    const bin = atob(r.jpegB64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  },

  // fromId / toId: the ids of the sender and the recipient (authenticated together with the message).
  async encryptMessage(plaintext, theirPublicKeyB64, fromId, toId) {
    return send('encryptMessage', { plaintext, theirPublicKeyB64, fromId, toId });
  },

  async decryptMessage(payload, theirPublicKeyB64, fromId, toId) {
    const r = await send('decryptMessage', { payload, theirPublicKeyB64, fromId, toId });
    return r.plaintext;
  }

};

// ------------------ Exports ------------------
export { BBNCrypto };
export default BBNCrypto;

// ------------------ Optional Global (compat) ------------------
if (typeof window !== 'undefined') {
  window.BBNCrypto = BBNCrypto;
}