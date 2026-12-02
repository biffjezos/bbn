// ============================================================
// app-state.js — the state of the app, as the authority reports it (open, setup, closed, lockdown)
//
// The UI follows it so that nothing is offered that cannot work:
//   open      guests, login and registration
//   setup     registration only (with the admin setup code)
//   lockdown  login only (the administrator)
//   closed    nothing
// When the state cannot be read (network), nothing is switched off: the server enforces the state anyway.
// ============================================================

import { Api } from './api.js';

let _mode = null; // null = unknown

export async function loadAppState() {
  try { _mode = (await Api.authStatus())?.mode || null; } catch { _mode = null; }
  return _mode;
}

export const getAppMode     = () => _mode;
export const guestAllowed   = () => _mode === null || _mode === 'open';
export const loginAllowed   = () => _mode === null || _mode === 'open' || _mode === 'lockdown';
export const registerAllowed = () => _mode === null || _mode === 'open' || _mode === 'setup';
