// The ONE owner of "is this person logged out, locked or logged in" on the page.
//
//   out    nobody is signed in (derived from Auth, never stored here)
//   locked the session is locked (inactivity, hidden tab, the lock button, or the server said SESSION_LOCKED):
//          the password is needed to go on
//   in     signed in and not locked
//
// Others only RENDER the state: they read getSessionState() and listen for the one event 'bbn:session-state'
// ({ state, previous }), which fires once per change. A key that is merely not open yet (after a login, before the
// password was typed) is NOT a locked session: the person is "in"; asking for the password for it (requireUnlocked
// in lock.js) never changes this state.

let locked = false;
let last = null;

export function getSessionState() {
  if (!window.Auth?.isRegistered?.()) return 'out';
  return locked ? 'locked' : 'in';
}

function emit() {
  const state = getSessionState();
  if (state === last) return;
  const previous = last;
  last = state;
  window.dispatchEvent(new CustomEvent('bbn:session-state', { detail: { state, previous } }));
}

export function markLocked() { locked = true; emit(); }
export function markUnlocked() { locked = false; emit(); }
// Login and logout end any lock, and the derived "out" may have changed: call after Auth changed.
export function refreshSessionState() { locked = false; emit(); }
