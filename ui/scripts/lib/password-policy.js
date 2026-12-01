// ./lib/password-policy.js
// ============================================================
// The ONE password rule of the app.
//
// Passwords never reach the server (OPAQUE), so the server cannot check them. It defines the rule
// once (env PASSWORD_MIN_LENGTH, validated at server start) and puts it into every page as
// <meta name="bbn-password-min">. This module reads it when the app starts and is the only place
// that decides whether a NEW password is acceptable.
//
// Every way of setting a password (registration, password change) ends in
// the registerStart step of OpaqueClient, which calls validateNewPassword(): a feature cannot skip the rule.
// If the rule is missing the app refuses to set passwords (fail closed).
// A test in services/server (password_rules_have_one_source) checks that no feature bypasses this.
// ============================================================

import { t } from './i18n.js';

function readMinLength() {
  const raw = document.querySelector('meta[name="bbn-password-min"]')?.content;
  const n = Number.parseInt(raw, 10);
  return Number.isInteger(n) && n >= 8 && String(n) === String(raw).trim() ? n : null;
}

/** Minimum length of a new password, or null when the page did not provide the rule. */
export const PASSWORD_MIN_LENGTH = readMinLength();

/** Throws an Error with a translated message unless `password` is acceptable as a NEW password. */
export function validateNewPassword(password) {
  if (PASSWORD_MIN_LENGTH === null) throw new Error(t('password.policy_missing.error'));
  // Count characters (code points), not UTF-16 units, so an emoji counts once.
  if (typeof password !== 'string' || [...password].length < PASSWORD_MIN_LENGTH) {
    throw new Error(t('password.too_short.error', { min: PASSWORD_MIN_LENGTH }));
  }
}
