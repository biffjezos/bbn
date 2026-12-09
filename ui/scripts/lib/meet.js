// ============================================================
// meet.js — tracked ("meeting") favourites
// State, the admin-set limit and the model/markup of the map pill.
// Shared by favourites.js (toggle button) and map.js (pill) so both
// agree; pure helpers are exported for testing without Leaflet.
// ============================================================

import { t } from './i18n.js';
import { Api } from './api.js';

// The list is stored PER ACCOUNT (`bbn_meet:<account id>`): it survives a logout and a new login of the same account,
// and a different account on the same browser never sees it.
const KEY_PREFIX = 'bbn_meet:';
const storageKey = () => { const id = window.Auth?.getMyId?.(); return id ? KEY_PREFIX + id : null; };

// Removes the stored list of an account (account deletion).
export function forgetMeet(accountId) {
  try { if (accountId) localStorage.removeItem(KEY_PREFIX + accountId); } catch { /* storage unavailable */ }
}
const DEFAULT_MAX = 5;
const MAX_CAP = 50;
let _max = DEFAULT_MAX;

const clampMax = n => Math.min(MAX_CAP, Math.max(1, Math.floor(Number(n)))) || DEFAULT_MAX;

// ── State ────────────────────────────────────────────────

// Older versions stored a single {uid, nickname}; newer ones store a list.
function normalise(raw) {
  const arr = Array.isArray(raw) ? raw : (raw && typeof raw === 'object' ? [raw] : []);
  const seen = new Set();
  return arr.filter(t => t && typeof t.uid === 'string' && t.uid && !seen.has(t.uid) && seen.add(t.uid))
            .map(t => ({ uid: t.uid, nickname: String(t.nickname || '') }));
}

function read() {
  const key = storageKey();
  if (!key) return []; // no signed-in account: nothing is tracked
  try { return normalise(JSON.parse(localStorage.getItem(key) || 'null')); } catch { return []; }
}

function write(list) {
  const key = storageKey();
  try {
    if (key && list.length) localStorage.setItem(key, JSON.stringify(list));
    else if (key) localStorage.removeItem(key);
  } catch { /* storage unavailable */ }
  window.dispatchEvent(new CustomEvent('bbn:meet-changed'));
}

export function getMaxTargets() { return _max; }

// At most the current limit is used, even if more were stored under a higher one.
export function getMeetList() { return read().slice(0, _max); }

export function isMeeting(uid) { return getMeetList().some(t => t.uid === uid); }

// Adds or removes. Returns { tracked, limitReached }.
export function toggleMeet(uid, nickname) {
  const list = getMeetList();
  if (list.some(t => t.uid === uid)) {
    write(list.filter(t => t.uid !== uid));
    return { tracked: false, limitReached: false };
  }
  if (list.length >= _max) return { tracked: false, limitReached: true };
  write([...list, { uid, nickname: String(nickname || '') }]);
  return { tracked: true, limitReached: false };
}

export function removeMeet(uid) {
  const list = read();
  if (list.some(t => t.uid === uid)) write(list.filter(t => t.uid !== uid));
}

// Removing a favourite also stops tracking it: the ONE place that does both (the favourites page and the map popup).
export async function removeFavouriteAndTracking(uid) {
  removeMeet(uid);
  await Api.removeFavourite(uid);
}

export function clearMeet() { write([]); }

// ── Limit from the admin settings ────────────────────────

export async function loadMeetConfig() {
  try {
    const res = await fetch('/api/config/client', { signal: AbortSignal.timeout(5000) });
    if (!res.ok) return;
    const d = await res.json();
    const next = clampMax(d.meetMaxTargets);
    if (Number.isFinite(next) && next !== _max) {
      _max = next;
      window.dispatchEvent(new CustomEvent('bbn:meet-changed'));
    }
  } catch { /* keep the default */ }
}
loadMeetConfig();

// ── Pill model ───────────────────────────────────────────

// rows: tracked people that are nearby first, sorted by distance (closest
// first); those who are offline or out of range come last, by name.
export function buildMeetRows(list, users, favOnline, distFn) {
  const rows = list.map(t => {
    const p = users.find(u => u.userId === t.uid);
    if (p) return { uid: t.uid, nickname: t.nickname, sex: p.sex ?? null, distM: distFn(p), status: 'near' };
    return { uid: t.uid, nickname: t.nickname, sex: null, distM: null,
             status: favOnline && favOnline.get(t.uid) === false ? 'offline' : 'out of range' };
  });
  return rows.sort((a, b) => {
    if (a.status === 'near' && b.status === 'near') return a.distM - b.distM;
    if (a.status === 'near') return -1;
    if (b.status === 'near') return 1;
    return a.nickname.localeCompare(b.nickname);
  });
}

function sexCls(sex) { return sex === 'm' ? 'male' : sex === 'f' ? 'female' : 'unknown'; }

function distHtml(r, fmtDist) {
  return r.status === 'near'
    ? `<span class="bbn-meet-dist">${fmtDist(r.distM)}</span>`
    : `<span class="bbn-meet-dist bbn-meet-absent">${r.status === 'offline' ? t('meet.offline.status') : t('meet.out_of_range.status')}</span>`;
}

// One tracked person keeps the compact single pill; several get a list.
export function meetPillView(rows, max, fmtDist, escHtml) {
  if (rows.length === 1) {
    const r = rows[0];
    return {
      single: true, sex: r.sex,
      html: `<span class="bbn-meet-icon">🧭</span>` +
            `<span class="bbn-meet-name">${escHtml(r.nickname)}</span>` +
            distHtml(r, fmtDist) +
            `<button class="bbn-meet-close" data-meet-remove="${escHtml(r.uid)}" title="${escHtml(t('meet.remove.tooltip', { name: r.nickname }))}">✕</button>`,
    };
  }
  return {
    single: false, sex: null,
    html: `<div class="bbn-meet-head"><span class="bbn-meet-icon">🧭</span>` +
          `<span class="bbn-meet-title">${escHtml(t('meet.pill.title'))}</span>` +
          `<span class="bbn-meet-count">${rows.length}/${max}</span>` +
          `<button class="bbn-meet-clear" title="${escHtml(t('meet.clear.tooltip'))}">✕</button></div>` +
          rows.map(r =>
            `<div class="bbn-meet-row bbn-meet-row--${sexCls(r.sex)}">` +
            `<span class="bbn-meet-dot"></span>` +
            `<span class="bbn-meet-name">${escHtml(r.nickname)}</span>` +
            distHtml(r, fmtDist) +
            `<button class="bbn-meet-close" data-meet-remove="${escHtml(r.uid)}" title="${escHtml(t('meet.remove.tooltip', { name: r.nickname }))}">✕</button>` +
            `</div>`).join(''),
  };
}
