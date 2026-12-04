// ============================================================
// verify-channel.js — the encrypted channel to the verification service (browser side)
//
// Every camera frame is sealed (hmmly-keys sealed box, HPKE, P-256) to the ephemeral public key the verification
// service made for THIS attempt, so only that service process can open it: the public server and the gateway only
// ever carry ciphertext. A frame is bound to its session, to the number of frames and to its own position, so it
// cannot be moved, repeated, dropped or reordered. The Rust side builds the same context in
// the library hmmly-verification (`channel::frame_context`; a fixture sealed by this code is part of its tests).
//
// The key the service hands out must itself be authenticated, otherwise whoever sits between us and the service
// (an internal hop) could substitute its own key and read the frames. That is the job of openChannel(): it refuses
// unless the service's signature over (session, challenge, key) verifies against the public key the page pins
// (shown by the server in <meta name="verification-keys">; the pin comes from the same origin as this code, which the
// privacy text says).
//
// Review status: written by AI agents; the library (hmmly-keys) has had no independent human review.
// ============================================================

import initKeys, { seal_to_key } from '../keys-client/hmmly_keys_wasm.js';

export const MIN_FRAMES = 5;
export const MAX_FRAMES = 24;

const SESSION_ID = /^[0-9a-f]{32}$/;
const enc = new TextEncoder();
const keysReady = initKeys();

export function frameContext(sessionId, count, index) {
  return `bbn/verify/frames/v1/${sessionId}/${count}/${index}`;
}

export function b64decode(text) {
  const bin = atob(text);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export function b64encode(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

// ── The key proof ──────────────────────────────────────────────────────────

const PROOF_TYP = 'hmmly-attestation+jwt';
const PROOF_ISSUER = 'verification';
const PROOF_AUDIENCE = 'browser';
const LEEWAY_S = 5;
const MAX_PROOF_LIFETIME_S = 30 * 60;

/** Base64 or base64url text to bytes (the pinned keys are standard base64, the token parts are base64url). */
function b64any(text) {
  const std = String(text).replace(/-/g, '+').replace(/_/g, '/');
  return b64decode(std + '='.repeat((4 - (std.length % 4)) % 4));
}

/** The public keys the page pins: `<meta name="verification-keys" content="kid:base64,...">`, shown by the server. */
function pinnedKeys() {
  const content = document.querySelector('meta[name="verification-keys"]')?.getAttribute('content') || '';
  const keys = new Map();
  for (const item of content.split(',').map((x) => x.trim()).filter(Boolean)) {
    const [kid, b64] = item.split(':');
    if (kid && b64) keys.set(kid, b64any(b64));
  }
  return keys;
}

const text = (bytes) => new TextDecoder().decode(bytes);
const fail = () => { throw new Error('BAD_KEY_PROOF'); };

/**
 * The service signed "this key belongs to this session": check the signature against the PINNED public key and that
 * the proof names exactly this session, this challenge and this key text, for the browser, and has not expired.
 */
async function verifyKeyProof(answer) {
  const keys = pinnedKeys();
  if (!keys.size || !crypto?.subtle) throw new Error('KEY_PROOF_UNAVAILABLE');

  const parts = String(answer.keyProof || '').split('.');
  if (parts.length !== 3 || parts.some((p) => !p)) fail();
  let header, claims, signature;
  try {
    header = JSON.parse(text(b64any(parts[0])));
    claims = JSON.parse(text(b64any(parts[1])));
    signature = b64any(parts[2]);
  } catch { fail(); }
  if (header.alg !== 'EdDSA' || header.typ !== PROOF_TYP || header.kid !== PROOF_ISSUER) fail();
  const key = keys.get(header.kid);
  if (!key || key.length !== 32 || signature.length !== 64) fail();

  let valid = false;
  try {
    const publicKey = await crypto.subtle.importKey('raw', key, { name: 'Ed25519' }, false, ['verify']);
    valid = await crypto.subtle.verify({ name: 'Ed25519' }, publicKey, signature, new TextEncoder().encode(`${parts[0]}.${parts[1]}`));
  } catch {
    // A browser without Ed25519 in WebCrypto cannot check anything: refuse, never skip the check.
    throw new Error('KEY_PROOF_UNAVAILABLE');
  }
  if (!valid) fail();

  const now = Math.floor(Date.now() / 1000);
  const ok =
    claims.iss === PROOF_ISSUER && claims.aud === PROOF_AUDIENCE &&
    claims.sub === answer.sessionId && claims.challenge === answer.challenge && claims.pk === answer.publicKey &&
    typeof claims.jti === 'string' && /^[0-9a-f]{32,64}$/.test(claims.jti) &&
    Number.isInteger(claims.iat) && Number.isInteger(claims.exp) &&
    claims.iat <= now + LEEWAY_S && claims.exp > now - LEEWAY_S && claims.exp > claims.iat && claims.exp - claims.iat <= MAX_PROOF_LIFETIME_S;
  if (!ok) fail();
}

/**
 * Turn the service's answer to "open a session" into a channel the frames can be sealed to.
 * Throws if the answer is malformed or if the key is not authenticated.
 *
 * answer: { sessionId, challenge, publicKey (base64, 65 bytes), keyProof, expiresIn }
 */
export async function openChannel(answer) {
  const sessionId = answer?.sessionId;
  if (typeof sessionId !== 'string' || !SESSION_ID.test(sessionId)) throw new Error('BAD_SESSION');
  if (typeof answer.challenge !== 'string' || typeof answer.publicKey !== 'string') throw new Error('BAD_SESSION');
  const publicKey = b64decode(answer.publicKey);
  if (publicKey.length !== 65 || publicKey[0] !== 0x04) throw new Error('BAD_SESSION');

  // No unauthenticated key may ever receive the camera frames: this either returns or throws.
  await verifyKeyProof(answer);
  return { sessionId, challenge: answer.challenge, publicKey };
}

/**
 * Seal every frame (a Uint8Array holding one JPEG) to the channel's key, in capture order.
 * Returns the sealed frames as base64 strings.
 */
export async function sealFrames(channel, jpegs) {
  const count = jpegs.length;
  if (!(count >= MIN_FRAMES && count <= MAX_FRAMES)) throw new Error('BAD_FRAME_COUNT');
  if (!SESSION_ID.test(channel?.sessionId || '') || channel.publicKey?.length !== 65) throw new Error('BAD_CHANNEL');
  await keysReady;
  const out = [];
  for (let i = 0; i < count; i++) {
    out.push(b64encode(seal_to_key(channel.publicKey, jpegs[i], enc.encode(frameContext(channel.sessionId, count, i)))));
  }
  return out;
}
