// ./lib/password-normalize.js
// ============================================================
// One place that turns a typed password into the text that is hashed.
//
// The same password can reach the browser as NFC on one device and as NFD on another (iOS keyboards for
// "é", "ö"). The libraries hash the bytes exactly as given, so the app normalizes ONCE, to NFC (not NFKC),
// before BOTH OPAQUE (hmmly-auth) and the key wrap (hmmly-keys). This is the only normalization point.
// ============================================================

export function passwordNew(password) {
  return String(password).normalize('NFC');
}
