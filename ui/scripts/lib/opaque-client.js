// ./lib/opaque-client.js
// ============================================================
// bOOmbOOm.NOW! — OPAQUE client bridge (ES6 module version)
//
// Loads the hmmly-auth OPAQUE WASM client (built by scripts/build-auth-wasm.sh from a pinned
// library tag, see ui/scripts/opaque-client/VERSION) and exposes OpaqueClient as an export.
//
// Exposed API (all async):
//   OpaqueClient.hashEmail(email)                          → hex string
//   OpaqueClient.registerStart(password)                   → base64 RegistrationRequest
//   OpaqueClient.registerFinish(password, b64Response)     → { upload, exportKey }  (both base64)
//   OpaqueClient.loginStart(password)                      → base64 LoginRequest
//   OpaqueClient.loginFinish(password, b64Response)        → { finalization, exportKey }  (exportKey base64)
//
// Passwords go in exactly as the caller passes them. New passwords (registerStart/registerFinish) are turned
// into NFC here, the one place for that (password-normalize.js); login callers pass each accepted form.
//
// OpaqueClient.ready is a Promise that resolves when the WASM is loaded.
// ============================================================

import { PASSWORD_MIN_LENGTH, validateNewPassword } from './password-policy.js';
import { t } from './i18n.js';
import { passwordNew } from './password-normalize.js';
import initWasm, { init, set_password_policy, register_start, register_finish_with_key, login_start, login_finish } 
  from '../opaque-client/hmmly_auth_wasm.js';

const enc = new TextEncoder();

function toBytes(str) {
  return enc.encode(str);
}

// PBKDF2 hash of email with a fixed domain salt
async function hashEmail(email) {
  const lower = email.trim().toLowerCase();
  const keyMaterial = await crypto.subtle.importKey(
    'raw',
    enc.encode(lower),
    'PBKDF2',
    false,
    ['deriveBits']
  );
  const bits = await crypto.subtle.deriveBits(
    {
      name: 'PBKDF2',
      salt: enc.encode('boomboom-email-v2'),
      iterations: 100_000,
      hash: 'SHA-256',
    },
    keyMaterial,
    256
  );
  return Array.from(new Uint8Array(bits))
    .map(b => b.toString(16).padStart(2, '0'))
    .join('');
}

// Initialise the WASM module exactly once.
// The library refuses to register any password until it has been told the rule (NO_PASSWORD_POLICY), so
// a forgotten policy fails closed. The rule is the server's PASSWORD_MIN_LENGTH (see password-policy.js);
// when the page did not provide it nothing is set and registration stays refused.
const ready = initWasm().then(() => {
  init();
  if (PASSWORD_MIN_LENGTH !== null) set_password_policy(PASSWORD_MIN_LENGTH, null);
});

// The library checks the rule again (at both registration steps). validateNewPassword() runs first, so
// these are the second line of defence; they are shown in the user's language like every other error.
function policyError(err) {
  const code = typeof err === 'string' ? err : err?.message;
  switch (code) {
    case 'PASSWORD_TOO_SHORT': return new Error(t('password.too_short.error', { min: PASSWORD_MIN_LENGTH }));
    case 'NO_PASSWORD_POLICY':
    case 'INVALID_PASSWORD_POLICY': return new Error(t('password.policy_missing.error'));
    case 'PASSWORD_TOO_LONG':
    case 'PASSWORD_NOT_TEXT':
    case 'PASSWORD_DENIED': return new Error(t('password.not_accepted.error'));
    default: return err;
  }
}

export const OpaqueClient = {
  ready,

  async hashEmail(email) {
    await ready;
    return hashEmail(email);
  },

  // Every new password (registration AND password change) starts here, so the rule cannot be skipped.
  async registerStart(password) {
    validateNewPassword(password);
    await ready;
    try { return register_start(toBytes(passwordNew(password))); } catch (err) { throw policyError(err); }
  },

  async registerFinish(password, serverResponse) {
    await ready;
    try { return register_finish_with_key(toBytes(passwordNew(password)), serverResponse); } catch (err) { throw policyError(err); }
  },

  async loginStart(password) {
    await ready;
    return login_start(toBytes(password));
  },

  async loginFinish(password, serverResponse) {
    await ready;
    return login_finish(toBytes(password), serverResponse);
  },
};
