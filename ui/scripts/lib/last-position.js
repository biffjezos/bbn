// ============================================================
// last-position.js — the last known position, kept in THIS browser tab only
//
// Every page loads fresh, so a position held in memory is lost on each page change and on a login. Keeping the last
// one lets the map open on the person at once instead of the world view. Rules (owner, 2026-12-05):
//  - only in sessionStorage (this tab, same origin, gone when the tab closes); never sent anywhere, never encrypted
//    (the key would sit in the same page, no protection);
//  - kept only until the next position update replaces it (geo.js writes every fix);
//  - forgotten whenever the person becomes unauthenticated: logout, a revoked or invalid token (api.js calls
//    Auth.logout), account deletion, an expired guest session, and a registered session that did not come back;
//    a guest who logs in keeps it;
//  - forgotten after LAST_POSITION_MAX_AGE_MS: the location service forgets a position as old (LOCATION_TTL_SECS,
//    default 600), so a stored one older than that is no longer a position the app would know;
//  - validated on read: anything that is not a plausible, fresh position is removed and treated as absent.
// map.js is the only reader; auth.js and geo.js write and forget.
// ============================================================

const KEY = 'bbn_lastpos';
export const LAST_POSITION_MAX_AGE_MS = 600_000;

/** `registered`: whether a registered session held the position when it was recorded. */
export function rememberPosition(lat, lng, registered) {
  try { sessionStorage.setItem(KEY, JSON.stringify({ lat, lng, at: Date.now(), reg: registered === true })); } catch { /* storage not available */ }
}

export function forgetPosition() {
  try { sessionStorage.removeItem(KEY); } catch { /* storage not available */ }
}

function read() {
  let raw;
  try { raw = sessionStorage.getItem(KEY); } catch { return null; }
  if (raw === null) return null;
  try {
    const p = JSON.parse(raw);
    const age = Date.now() - p?.at;
    if (Number.isFinite(p?.lat) && Number.isFinite(p?.lng) && Math.abs(p.lat) <= 90 && Math.abs(p.lng) <= 180
      && Number.isFinite(age) && age >= 0 && age <= LAST_POSITION_MAX_AGE_MS) return p;
  } catch { /* not valid JSON */ }
  forgetPosition();
  return null;
}

/** The remembered position {lat, lng}, or null (absent, too old or not valid: removed on read). */
export function rememberedPosition() {
  const p = read();
  return p ? { lat: p.lat, lng: p.lng } : null;
}

/** A session that held a registered account's position is over (it did not come back): forget it. A guest's stays. */
export function forgetRegisteredPosition() {
  if (read()?.reg === true) forgetPosition();
}
