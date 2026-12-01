// ./lib/key-pins.js
// ============================================================
// Pins the public key of every contact on this device (hmmly-keys B2) and refuses a changed key.
//
// A contact's key never changes in bbn: the private key is wrapped on the server and unlocked on every device,
// a password change only re-wraps it, there is no recovery, and a deleted account that registers again is a
// NEW account id. So the same account id with another key can only be a swap (by the server, the database or
// someone with a stolen token), and the rule is strict: no sending to and no reading from that contact. There
// is no "accept" action; hmmly-keys' accept_key_change is deliberately not used.
//
// The pin is an opaque string kept in localStorage per viewer and contact; it holds a hash, never the key.
// Clearing the browser's data resets every contact to "first seen" (said in the UI text and docs).
//
// The optional fingerprint (safety number) lets two people compare their keys over another channel; it is the
// only defence against a swap that happened before the first contact. It can be switched off with the server
// setting KEY_FINGERPRINT (meta tag bbn-key-fingerprint); pinning and the block always stay on.
//
// hmmly-keys has had no independent human review (AI agents only); see docs/key-protection.md.
// ============================================================

import initKeys, { fingerprint, observe_key, mark_key_verified } from '../keys-client/hmmly_keys_wasm.js';

const ready = initKeys();
const PREFIX = 'bbn-pin:';

export class KeyBlockedError extends Error {
  // reason: 'changed' (pin differs, or unreadable pin) | 'invalid' (not a 65-byte uncompressed P-256 point)
  constructor(reason, wasVerified = false) {
    super('KEY_BLOCKED');
    this.code = 'KEY_BLOCKED';
    this.reason = reason;
    this.wasVerified = wasVerified;
  }
}

export function fingerprintEnabled() {
  return document.querySelector('meta[name="bbn-key-fingerprint"]')?.content !== 'off';
}

// Raw P-256 point as the library expects it; anything else is refused (never "fixed" by re-encoding).
export function keyBytes(publicKeyB64) {
  let bin;
  try { bin = atob(String(publicKeyB64)); } catch { throw new KeyBlockedError('invalid'); }
  if (bin.length !== 65 || bin.charCodeAt(0) !== 0x04) throw new KeyBlockedError('invalid');
  const out = new Uint8Array(65);
  for (let i = 0; i < 65; i++) out[i] = bin.charCodeAt(i);
  return out;
}

const slot = (viewerId, contactId) => PREFIX + viewerId + ':' + contactId;
function readPin(k) { try { return localStorage.getItem(k); } catch { return null; } }
function writePin(k, v) { try { localStorage.setItem(k, v); } catch { /* storage blocked: nothing is pinned */ } }

// Called for every key before it is used to encrypt or decrypt. Resolves { outcome, verified } for a key that is
// new or equal to the pinned one; throws KeyBlockedError for anything else.
export async function checkContactKey(viewerId, contactId, publicKeyB64) {
  await ready;
  const key = keyBytes(publicKeyB64);
  const k = slot(viewerId, contactId);
  let res;
  try {
    res = observe_key(readPin(k), String(viewerId), String(contactId), key);
  } catch {
    throw new KeyBlockedError('changed'); // BAD_PIN is treated like a change
  }
  if (res.outcome === 'changed') throw new KeyBlockedError('changed', !!res.verified);
  if (res.outcome === 'first' && res.pin) writePin(k, res.pin);
  return { outcome: res.outcome, verified: !!res.verified };
}

export function isVerified(viewerId, contactId) {
  return (readPin(slot(viewerId, contactId)) || '').endsWith(':v');
}

// The 32 digits (8 groups of 4) both users see for this pair of accounts and keys.
export async function contactFingerprint(viewerId, ownKeyB64, contactId, theirKeyB64) {
  await ready;
  return fingerprint(String(viewerId), keyBytes(ownKeyB64), String(contactId), keyBytes(theirKeyB64));
}

// "We compared the digits." Only works for the key that is pinned now.
export async function markVerified(viewerId, contactId, theirKeyB64) {
  await ready;
  const k = slot(viewerId, contactId);
  const stored = readPin(k);
  if (!stored) throw new KeyBlockedError('changed');
  try {
    writePin(k, mark_key_verified(stored, String(viewerId), String(contactId), keyBytes(theirKeyB64)));
  } catch (e) {
    if (e instanceof KeyBlockedError) throw e;
    throw new KeyBlockedError('changed');
  }
}
