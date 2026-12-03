// ============================================================
// lock.js — Inactivity & tab lock with modal
// ============================================================

import { t } from './i18n.js';
import { getSessionState, markLocked, markUnlocked, refreshSessionState } from './session-state.js';

const DEBUG = window.location.search.includes('dbg');

// Defaults, overridden by the admin settings (Admin → Settings → Session & Security)
// via GET /api/config/client. Used as is if that request fails.
let INACTIVITY_LOCK_MS = 15 * 60 * 1000; // 15 minutes
let HIDE_LOCK_MS = 5 * 60 * 1000;        // 5 minutes
const LOCK_MIN_MS = 10 * 1000;
const LOCK_MAX_MS = 24 * 60 * 60 * 1000;

function toLockMs(secs, fallbackMs) {
  const n = Number(secs);
  return Number.isFinite(n) ? Math.min(LOCK_MAX_MS, Math.max(LOCK_MIN_MS, n * 1000)) : fallbackMs;
}

async function loadLockConfig() {
  try {
    const res = await fetch('/api/config/client', { signal: AbortSignal.timeout(5000) });
    if (!res.ok) return;
    const d = await res.json();
    INACTIVITY_LOCK_MS = toLockMs(d.lockInactivitySecs, INACTIVITY_LOCK_MS);
    HIDE_LOCK_MS = toLockMs(d.lockHiddenSecs, HIDE_LOCK_MS);
    if (DEBUG) console.log('[Lock] Config loaded:', INACTIVITY_LOCK_MS, HIDE_LOCK_MS);
  } catch { /* keep the defaults */ }
}
loadLockConfig();

let _inactivityTimer = null;
let _hiddenTimer = null;
let _modal = null;
const isLocked = () => getSessionState() === 'locked';

// ── Modal ─────────────────────────────────────────────────
function getModal() {
  if (!_modal) {
    const el = document.getElementById('lockModal');
    if (el) _modal = new bootstrap.Modal(el);
  }
  return _modal;
}

// The same dialog serves two cases: a locked session (the default) and a key that is just not open yet
// ('camera': the person is signed in and only needs the password to encrypt the camera picture).
function setLockTexts(kind) {
  const camera = kind === 'camera';
  const h = document.getElementById('lockHeading');
  const p = document.getElementById('lockIntro');
  if (h) h.textContent = t(camera ? 'lock.camera_heading.text' : 'lock.modal.heading');
  if (p) p.textContent = t(camera ? 'lock.camera_intro.text' : 'lock.intro.text');
}

// ── Lock ──────────────────────────────────────────────────
export function lock() {
  if (window.Auth && !window.Auth.isRegistered()) return;  // Fixed: Check if Auth is defined
  if (isLocked()) return;
  markLocked();
  clearInactivityTimer();
  window.BBNCrypto?.lock();
  // Lock the session on the server too: from now on it refuses everything until the password is proven again.
  // Failing to reach the server leaves the lock on this page, which is the safe direction.
  window.Api?.lock?.().catch(() => {});
  if (DEBUG) console.log('[Lock] Keys locked.');
  // Blur focused element before showing modal — prevents aria-hidden warning
  if (document.activeElement) document.activeElement.blur();
  setLockTexts('session');
  const modal = getModal();
  if (modal) modal.show();
}

// ── Unlock ────────────────────────────────────────────────
export function unlock() {
  markUnlocked();
  loadLockConfig().then(resetInactivityTimer);
  resetInactivityTimer();
  // Blur focused element before hiding modal — prevents aria-hidden warning
  if (document.activeElement) document.activeElement.blur();
  const modal = getModal();
  if (modal) modal.hide();
  window.dispatchEvent(new CustomEvent('bbn:unlocked'));
  if (DEBUG) console.log('[Lock] Keys unlocked.');
}

// ── Inactivity timer ──────────────────────────────────────
function clearInactivityTimer() {
  if (_inactivityTimer) {
    clearTimeout(_inactivityTimer);
    _inactivityTimer = null;
  }
}

// The kept unlocked key must not outlive the inactivity limit even when this page's timers do not run (a frozen or
// closed tab): tell the crypto worker how long it may be kept, at most every 15 seconds while the person is active.
let _lastKeepAt = 0;
function keepKey(ms, force) {
  const now = Date.now();
  if (!force && now - _lastKeepAt < 15000) return;
  _lastKeepAt = now;
  window.BBNCrypto?.keepUnlocked?.(ms);
}

function resetInactivityTimer() {
  if (window.Auth && window.Auth.isRegistered()) {  // Fixed: Ensure Auth is available
    clearInactivityTimer();
    _inactivityTimer = setTimeout(lock, INACTIVITY_LOCK_MS);
    keepKey(INACTIVITY_LOCK_MS);
  }
}

// Reset timer on user activity
['mousemove', 'keydown', 'pointerdown', 'scroll', 'touchstart'].forEach(function (evt) {
  document.addEventListener(evt, function () {
    if (!isLocked()) resetInactivityTimer();
  }, { passive: true });
});

// ── Visibility ────────────────────────────────────────────
document.addEventListener('visibilitychange', function () {
  if (document.hidden) {
    keepKey(HIDE_LOCK_MS, true);   // a hidden tab may be frozen: the kept key then expires by itself after the hidden limit
    _hiddenTimer = setTimeout(function () {
      if (document.hidden) {
        if (DEBUG) console.log('[Lock] Tab hidden too long — locking.');
        lock();
      }
    }, HIDE_LOCK_MS);
  } else {
    if (_hiddenTimer) {
      clearTimeout(_hiddenTimer);
      _hiddenTimer = null;
    }
    if (!isLocked()) { keepKey(INACTIVITY_LOCK_MS, true); resetInactivityTimer(); }
  }
});

// The server refused a request because this session is locked: show the password dialog.
document.addEventListener('bbn:session-locked', () => lock());

// ── Unlock button ─────────────────────────────────────────
export function initUnlockButton() {
  const unlockBtn = document.getElementById('lockUnlockBtn');
  const logoutBtn = document.getElementById('lockLogoutBtn');
  const pwInput = document.getElementById('lockPassword');
  const errorEl = document.getElementById('lockError');

  function showError(msg) {
    if (!errorEl) return;
    errorEl.textContent = msg;
    errorEl.classList.remove('d-none');
  }

  function clearError() {
    if (!errorEl) return;
    errorEl.classList.add('d-none');
  }

  async function tryUnlock() {
    const password = pwInput ? pwInput.value : '';
    if (!password) { showError(t('lock.password_missing.error')); return; }
    clearError();
    if (unlockBtn) { unlockBtn.disabled = true; unlockBtn.textContent = t('lock.unlocking.status'); }
    try {
      // 1. Prove the password again for this session (unlocks it on the server). Works after a reload, in a new tab and
      //    after a browser restart: the account comes from the session, nothing needs to survive in the page.
      const account = window.Auth?.getMyId?.();
      if (!account) throw new Error('NEEDS_LOGIN');
      const { exportKey } = await window.Api.reauth(password);
      await window.BBNCrypto.setSession(exportKey, account);
      // 2. Open the account key with the password and the fresh login secret.
      const keys = await window.Api.getMyKeys();
      if (DEBUG) console.log('[Lock] Key blob received, encryptedPrivateKey:', !!keys.encryptedPrivateKey, 'publicKey:', !!keys.publicKey);

      if (keys.encryptedPrivateKey && keys.publicKey) {
        if (DEBUG) console.log('[Lock] Unwrapping the private key…');
        const r = await window.BBNCrypto.unlock(keys.encryptedPrivateKey, password, keys.publicKey);
        if (!r.ok) {
          throw new Error(t('lock.password_wrong.error'));
        }
        if (r.newBlob) {
          // The blob had weaker parameters than today's: it was re-wrapped, opened again and compared in the worker.
          try { await window.Api.saveKeys(keys.publicKey, r.newBlob); }
          catch (e) { if (DEBUG) console.warn('[Lock] Could not store the wrapped key; the old one stays:', e.message); }
        }
        if (DEBUG) console.log('[Lock] Keys unlocked successfully.');
      } else {
        if (DEBUG) console.log('[Lock] No keys on server — generating new key pair…');
        const setup = await window.BBNCrypto.setup(password);
        if (DEBUG) console.log('[Lock] Key pair generated, saving to server…');
        await window.Api.saveKeys(setup.publicKeyB64, setup.encBlob);
        if (DEBUG) console.log('[Lock] New keys saved to server.');
      }

      if (pwInput) pwInput.value = '';
      unlock();
    } catch (e) {
      if (DEBUG) console.warn('[Lock] Unlock failed:', e.message);
      showError(e.message === 'NEEDS_LOGIN' ? t('lock.needs_login.error') : e.message === 'WRONG_PASSWORD' ? t('lock.password_wrong.error') : (e.message || t('lock.unlock_failed.error')));
    } finally {
      if (unlockBtn) { unlockBtn.disabled = false; unlockBtn.innerHTML = '<i class="bi bi-unlock me-2"></i>' + t('lock.unlock.button'); }
    }
  }

  if (unlockBtn) unlockBtn.addEventListener('click', tryUnlock);
  if (pwInput) pwInput.addEventListener('keydown', function (e) { if (e.key === 'Enter') tryUnlock(); });
  if (logoutBtn) logoutBtn.addEventListener('click', function () {
    if (pwInput) pwInput.value = '';
    clearError();
    window.Auth.logout();
    const modal = getModal();
    if (modal) modal.hide();
  });
}

// ── requireUnlocked() ─────────────────────────────────────
export function requireUnlocked(kind = 'session') {
  if (window.BBNCrypto?.isUnlocked()) return true;
  // Only the key is closed: the session itself stays as it is (see session-state.js), so no state change here.
  setLockTexts(kind);
  const modal = getModal();
  if (modal) modal.show();
  return false;
}

// ── Auth hooks ────────────────────────────────────────────
// Called from boomboom.js after window.Auth is set, to wire lock into the auth lifecycle.
export function wireAuthHooks() {
  if (!window.Auth) return;
  const _origOnLogin = window.Auth.onLogin;
  window.Auth.onLogin = function (data) {
    if (_origOnLogin) _origOnLogin(data);
    refreshSessionState();
    resetInactivityTimer();
  };
  const _origOnLogout = window.Auth.onLogout;
  window.Auth.onLogout = function () {
    if (_origOnLogout) _origOnLogout();
    clearInactivityTimer();
    if (_hiddenTimer) { clearTimeout(_hiddenTimer); _hiddenTimer = null; }
    refreshSessionState();
  };
}