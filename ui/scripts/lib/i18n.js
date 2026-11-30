// ============================================================
// i18n.js — translations in the browser
//
// Uses the same messages as the server-rendered pages: /i18n/<lang>.json is
// built from i18n/<lang>/*.toml (default language underneath). The page
// language is the <html lang> the server chose (cookie, else Accept-Language).
//
//   import { t } from './i18n.js';
//   t('favourites.compass.tooltip')
//   t('favourites.limit.notice', { max: 5 })     // "... up to {max} people ..."
//
// A missing key returns the key itself, so a gap is visible but never breaks a page.
// ============================================================

const COOKIE = 'bbn_lang';
let _msgs = {};
const _lang = document.documentElement.lang || 'en';

export function getLanguage() { return _lang; }

// Classic (non-module) scripts such as admin.js cannot import: they call window.bbnT(key, vars).
window.bbnT = t;

export function t(key, vars) {
  const s = _msgs[key];
  if (s === undefined) return key;
  return vars ? s.replace(/\{(\w+)\}/g, (m, k) => (k in vars ? String(vars[k]) : m)) : s;
}

async function loadMessages() {
  try {
    const res = await fetch(`/i18n/${encodeURIComponent(_lang)}.json`, { cache: 'no-cache', signal: AbortSignal.timeout(5000) });
    if (res.ok) _msgs = await res.json();
  } catch { /* keys are shown instead */ }
}

// Modules importing this file wait for the messages (top-level await).
await loadMessages();

// ── Language choice ──────────────────────────────────────

export function getLanguageCookie() {
  const m = document.cookie.split('; ').find(c => c.startsWith(COOKIE + '='));
  return m ? decodeURIComponent(m.slice(COOKIE.length + 1)) : '';
}

function setLanguageCookie(code) {
  document.cookie = `${COOKIE}=${encodeURIComponent(code)}; path=/; max-age=31536000; SameSite=Lax` +
    (location.protocol === 'https:' ? '; Secure' : '');
}

// Switches the language: remembers it in a cookie and, for a registered user, on the account.
export async function setLanguage(code) {
  setLanguageCookie(code);
  try {
    if (window.Auth?.isRegistered?.() && window.Api?.updateMe) await window.Api.updateMe({ language: code });
  } catch { /* the cookie still applies on this device */ }
  location.reload();
}

// After login: take over the language saved on the account. Returns true if the
// page is reloading to apply it.
export function adoptSavedLanguage(saved) {
  if (!saved || typeof saved !== 'string' || saved === getLanguageCookie()) return false;
  setLanguageCookie(saved);
  location.reload();
  return true;
}

// A new account starts with the language that is active now.
export function currentLanguageForAccount() { return getLanguageCookie() || _lang; }

// <select data-lang-select> elements (menu for guests, settings for users)
export function initLanguageSelects(root = document) {
  root.querySelectorAll('select[data-lang-select]').forEach(sel => {
    if (sel.dataset.bound) return;
    sel.dataset.bound = '1';
    sel.value = getLanguageCookie() && [...sel.options].some(o => o.value === getLanguageCookie()) ? getLanguageCookie() : _lang;
    sel.addEventListener('change', () => setLanguage(sel.value));
  });
}
