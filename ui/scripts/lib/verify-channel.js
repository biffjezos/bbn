// ============================================================
// verify-channel.js — the encrypted channel to the verification service (browser side)
//
// Every camera frame is sealed (hmmly-keys sealed box, HPKE, P-256) to the ephemeral public key the verification
// service made for THIS attempt, so only that service process can open it: the public server and the gateway only
// ever carry ciphertext. A frame is bound to its session, to the number of frames and to its own position, so it
// cannot be moved, repeated, dropped or reordered. The Rust side builds the same context in
// services/verification-service/src/channel.rs (a fixture test keeps the two in step).
//
// The key the service hands out must itself be authenticated, otherwise whoever sits between us and the service
// (an internal hop) could substitute its own key and read the frames. That is the job of openChannel(): it refuses
// unless the service's signature over (session, challenge, key) verifies against the pinned public key.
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

  // TODO(attestation): verify answer.keyProof (a token signed by the service's long-lived Ed25519 key, pinned in
  // the page) and check that it names this session, this challenge and exactly this public key. Until that
  // exists no channel is opened: a key nobody vouched for must never receive the camera frames.
  throw new Error('KEY_PROOF_UNAVAILABLE');
  // return { sessionId, challenge: answer.challenge, publicKey };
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
