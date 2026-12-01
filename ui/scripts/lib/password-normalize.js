// ./lib/password-normalize.js
// ============================================================
// One place that turns a typed password into the text that is hashed.
//
// The same password can reach the browser as NFC on one device and as NFD on another (iOS keyboards for
// "é", "ö"). The libraries hash the bytes exactly as given, so the app normalizes ONCE, to NFC (not NFKC),
// before BOTH OPAQUE (hmmly-auth) and the key wrap (hmmly-keys). This is the only normalization point.
//
// Accounts created before this existed hashed the raw text. passwordForms() therefore lists the NFC form
// first and the raw form second ONLY when it differs, so such an account can still sign in and unlock; the
// caller tries them in that order. New passwords (registration, password change) always use passwordNew().
// ============================================================

export function passwordNew(password) {
  return String(password).normalize('NFC');
}

export function passwordForms(password) {
  const raw = String(password);
  const nfc = raw.normalize('NFC');
  return nfc === raw ? [nfc] : [nfc, raw];
}
