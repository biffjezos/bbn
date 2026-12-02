// messages.js
// ============================================================
// bOOmbOOm.NOW! — Messages page ES6 module
// ============================================================

import { Api } from './api.js';
import { t } from './i18n.js';
import { apiErrorMessage } from './api-errors.js';
import { requireUnlocked } from './lock.js';
import { promptBlock } from './blocks.js';
import { checkContactKey, contactFingerprint, markVerified, isVerified, fingerprintEnabled, KeyBlockedError } from './key-pins.js';

const _pubKeyCache = {};
const _CACHE_TTL_MS = 5 * 60 * 1000;

let _msgWs = null;
let _wsRetry = 1000;
let _wsRetryTmr = null;
let _threadInitialized = false;
let _viewUid = null;          // thread being viewed (thread page only)
let _lastConvMsgs = null;     // last frames, re-rendered after unlock
let _lastThreadMsgs = null;
let _lastSentText = '';
let _wsConvSeen = false;       // a conversations frame arrived over the WebSocket
let _wsThreadSeen = false;
let _convSeq = 0;             // guards against out-of-order async renders
let _threadSeq = 0;
const MAX_LEN = 144;
const _profileCache = new Map();
const PROFILE_TTL_MS = 60 * 1000;

// ── Utilities ─────────────────────────────────────────────
export function escHtml(str) {
  return String(str || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function timeAgo(iso) {
  const diff = Date.now() - new Date(iso).getTime();
  if (diff < 60000) return t('messages.time_just_now.text');
  if (diff < 3600000) return t('messages.time_minutes.text', { n: Math.floor(diff / 60000) });
  return t('messages.time_hours.text', { n: Math.floor(diff / 3600000) });
}

export function sexClass(sex) {
  return sex === 'f' ? 'female' : sex === 'm' ? 'male' : 'unknown';
}

export function sexEmoji(sex) {
  return sex === 'f' ? '👌' : sex === 'm' ? '👆' : '👊';
}

export function getMyId() {
  try {
    // JWT payloads are base64url; atob() only reads the standard alphabet.
    return JSON.parse(atob(window.Auth.getToken().split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub || null;
  } catch {
    return null;
  }
}

export function isRegistered() {
  return window.Auth?.isRegistered?.() ?? false;
}

export function loadingHtml(text = t('messages.loading.status')) {
  return `<div class="bbn-loading"><p>${escHtml(text)}</p></div>`;
}

// ── Crypto ───────────────────────────────────────────────
// Every key that is used to encrypt or decrypt passes through here, so the pin check cannot be skipped. A key
// that was swapped (or is malformed) is refused for the whole cache period; there is no way around it.
export async function getPublicKey(userId) {
  const hit = _pubKeyCache[userId];
  if (hit && hit.exp > Date.now()) {
    if (hit.blocked) throw hit.blocked;
    return hit.value;
  }

  const profile = await Api.getProfile(userId);

  if (profile.accountType === 'venue' && profile.managerId) {
    return getPublicKey(profile.managerId);
  }

  if (!profile.publicKey) throw new Error('Missing public key');

  const myId = getMyId();
  if (!myId) throw new Error('Not signed in'); // a pin is bound to the viewer: never pin without one
  try {
    await checkContactKey(myId, userId, profile.publicKey);
  } catch (err) {
    if (err instanceof KeyBlockedError) {
      _pubKeyCache[userId] = { blocked: err, exp: Date.now() + _CACHE_TTL_MS };
    }
    throw err;
  }

  _pubKeyCache[userId] = {
    value: profile.publicKey,
    exp: Date.now() + _CACHE_TTL_MS
  };

  return profile.publicKey;
}

export async function decryptFrom(payload, senderId, recipientId) {
  if (!window.BBNCrypto?.isUnlocked()) return t('messages.encrypted.text');

  const myId = getMyId();
  const otherId = myId === senderId ? recipientId : senderId;

  try {
    const key = await getPublicKey(otherId);
    return await window.BBNCrypto.decryptMessage(payload.cipher, key, senderId, recipientId);
  } catch (err) {
    if (err?.code === 'KEY_BLOCKED') return t('messages.key_blocked.text');
    return t('messages.decryption_failed.text');
  }
}

// ── Helpers ──────────────────────────────────────────────
function qs(name) {
  return new URLSearchParams(location.search).get(name) || '';
}

// Profile lookup that never throws: one unavailable profile must not stop a
// whole list from rendering.
async function getProfileSafe(userId) {
  const hit = _profileCache.get(userId);
  if (hit && hit.exp > Date.now()) return hit.value;
  let value = null;
  try { value = await Api.getProfile(userId); } catch { /* unknown/blocked user */ }
  _profileCache.set(userId, { value, exp: Date.now() + PROFILE_TTL_MS });
  return value;
}

// Decrypts when the payload is an encrypted envelope, otherwise returns the text as is.
async function messageText(m) {
  const text = m.text;
  try {
    const payload = JSON.parse(text);
    if (payload && payload.cipher) return await decryptFrom(payload, m.fromUserId, m.toUserId);
  } catch { /* not JSON: plain text */ }
  return text;
}

function setNotice(containerId, text) {
  const el = document.getElementById(containerId);
  if (el) el.innerHTML = `<div class="bbn-empty"><p>${escHtml(text)}</p></div>`;
}

// ── Locked keys ──────────────────────────────────────────
// Encrypted messages cannot be read while the key is locked (after a restart,
// a reload in a new session or the auto-lock). Ask for the password once per
// lock, and keep an Unlock button on screen in case the dialog is dismissed.
let _autoPrompted = false;

// requireUnlocked() opens a Bootstrap dialog; if that fails (e.g. Bootstrap did not
// load) the caller must still carry on and show its own message.
function promptUnlock() {
  try { return requireUnlocked(); } catch { return false; }
}

function hasCipher(list) {
  return list.some(m => { try { return !!JSON.parse(m.text)?.cipher; } catch { return false; } });
}

async function cryptoReady() {
  try { await window.BBNCrypto?.ready?.(); } catch { /* worker unavailable */ }
}

// True when the list has encrypted messages and the key is locked.
function lockedWithCipher(list) {
  if (!hasCipher(list) || window.BBNCrypto?.isUnlocked?.()) return false;
  if (!_autoPrompted) { _autoPrompted = true; promptUnlock(); }
  return true;
}

const LOCK_NOTICE_HTML =
  '<div class="alert alert-warning small d-flex align-items-center gap-2 py-2 mb-2" data-msg-lock-notice>' +
  '<i class="bi bi-lock-fill"></i><span class="flex-grow-1">' + escHtml(t('messages.locked.notice')) + '</span>' +
  '<button type="button" class="btn btn-sm btn-bbn-primary" data-msg-unlock>' + escHtml(t('messages.unlock.button')) + '</button></div>';

document.addEventListener('click', e => {
  if (e.target.closest?.('[data-msg-unlock]')) promptUnlock();
});

// ── WebSocket ────────────────────────────────────────────
function msgWsUrl() {
  return location.origin.replace(/^http/, 'ws') + '/ws/messages';
}

function wsSend(obj) {
  if (_msgWs?.readyState === WebSocket.OPEN) {
    _msgWs.send(JSON.stringify(obj));
    return true;
  }
  return false;
}

function showSendError(text) {
  const el = document.getElementById('sendError');
  if (!el) return;
  el.textContent = text || '';
  el.classList.toggle('d-none', !text);
}

function connectMsgWS() {
  if (!isRegistered()) return;
  if (_msgWs && (_msgWs.readyState === WebSocket.OPEN || _msgWs.readyState === WebSocket.CONNECTING)) return;
  clearTimeout(_wsRetryTmr);

  const ws = new WebSocket(msgWsUrl());
  _msgWs = ws;

  ws.onopen = () => {
    _wsRetry = 1000;
    ws.send(JSON.stringify({ type: 'auth', token: window.Auth.getToken() }));
    // The gateway only pushes a thread after it is told which one is open.
    if (_viewUid) ws.send(JSON.stringify({ type: 'view', userId: _viewUid }));
  };

  ws.onmessage = e => {
    let msg;
    try { msg = JSON.parse(e.data); } catch { return; }

    if (msg.type === 'conversations') { _wsConvSeen = true; handleConversationsUpdate(msg.messages); }
    else if (msg.type === 'thread') { _wsThreadSeen = true; handleThreadUpdate(msg.messages, msg.userId); }
    else if (msg.type === 'send:error') {
      showSendError(apiErrorMessage({ error: msg.error }, t('thread.send_failed.error')));
      const input = document.getElementById('msgInput');
      if (input && !input.value) { input.value = _lastSentText; input.dispatchEvent(new Event('input')); }
    }
  };

  ws.onclose = ev => {
    if (_msgWs === ws) _msgWs = null;
    // 4001 = invalid/expired token, 4003 = registered account required: retrying cannot help.
    if (ev.code === 4001 || ev.code === 4003) {
      const msg = ev.code === 4003 ? t('messages.registered_required.error') : t('messages.session_expired.error');
      if (document.querySelector('#convListWrap .bbn-loading')) setNotice('convListWrap', msg);
      if (document.querySelector('#threadMsgs .bbn-loading')) setNotice('threadMsgs', msg);
      return;
    }
    _wsRetryTmr = setTimeout(connectMsgWS, _wsRetry);
    _wsRetry = Math.min(_wsRetry * 2, 30000);
  };
}

// Messages decrypted as "[encrypted]" while locked are re-rendered after unlock.
window.addEventListener('bbn:unlocked', () => {
  _autoPrompted = false;
  if (_lastConvMsgs) handleConversationsUpdate(_lastConvMsgs);
  if (_lastThreadMsgs) handleThreadUpdate(_lastThreadMsgs, _viewUid);
});

// ── Conversations ────────────────────────────────────────
export async function handleConversationsUpdate(messages) {
  _lastConvMsgs = messages;
  const wrap = document.getElementById('convListWrap');
  if (!wrap) return;

  const seq = ++_convSeq;
  const list = Array.isArray(messages) ? messages : [];
  const myId = getMyId();
  await cryptoReady();
  const locked = lockedWithCipher(list);

  const threads = new Map();
  list.forEach(m => {
    const partner = m.fromUserId === myId ? m.toUserId : m.fromUserId;
    const cur = threads.get(partner);
    if (!cur || new Date(m.sentAt) > new Date(cur.sentAt)) threads.set(partner, m);
  });

  if (threads.size === 0) {
    wrap.innerHTML = `<div class="bbn-empty"><p>${escHtml(t('messages.empty.text'))}</p></div>`;
    return;
  }

  const sorted = [...threads.entries()].sort((a, b) => new Date(b[1].sentAt) - new Date(a[1].sentAt));
  const rows = await Promise.all(sorted.map(async ([uid, m]) => {
    const [profile, text] = await Promise.all([getProfileSafe(uid), messageText(m)]);
    const nick = profile?.nickname || t('messages.unknown_user.text');
    const isVenue = profile?.accountType === 'venue';
    const avatarCls = isVenue ? 'unknown' : sexClass(profile?.sex);
    const avatar = isVenue ? '<i class="bi bi-house-fill"></i>' : sexEmoji(profile?.sex);
    const href = `/messages/thread/?uid=${encodeURIComponent(uid)}&name=${encodeURIComponent(nick)}`;
    const preview = m.fromUserId === myId ? t('messages.own_preview.text', { text }) : text;
    return `
      <a class="conv-item" href="${href}">
        <div class="conv-avatar ${avatarCls}">${avatar}</div>
        <div class="conv-body">
          <div class="conv-name">${escHtml(nick)}</div>
          <div class="conv-preview">${escHtml(preview)}</div>
        </div>
        <div class="conv-meta">${timeAgo(m.sentAt)}</div>
      </a>`;
  }));

  if (seq !== _convSeq) return; // a newer update has been rendered meanwhile
  wrap.innerHTML = (locked ? LOCK_NOTICE_HTML : '') + rows.join('');
}

// ── Thread ───────────────────────────────────────────────
export async function handleThreadUpdate(messages, userId) {
  if (userId && _viewUid && userId !== _viewUid) return; // frame for another thread
  _lastThreadMsgs = messages;
  const wrap = document.getElementById('threadMsgs');
  if (!wrap) return;

  const seq = ++_threadSeq;
  const list = Array.isArray(messages) ? messages : [];
  if (list.length === 0) {
    wrap.innerHTML = `<div class="bbn-empty"><p>${escHtml(t('thread.empty.text'))}</p></div>`;
    return;
  }

  const myId = getMyId();
  await cryptoReady();
  const locked = lockedWithCipher(list);
  const items = await Promise.all(list.map(async m => ({ m, text: await messageText(m) })));
  if (seq !== _threadSeq) return;

  const wasAtBottom = !wrap.dataset.rendered
    || wrap.scrollHeight - wrap.scrollTop - wrap.clientHeight < 80;

  wrap.innerHTML = (locked ? LOCK_NOTICE_HTML : '') + items.map(({ m, text }) => {
    const out = m.fromUserId === myId;
    return `<div class="d-flex ${out ? 'justify-content-end' : 'justify-content-start'}">
      <div>
        <div class="message-bubble ${out ? 'outgoing' : 'incoming'} px-3 py-2">${escHtml(text)}</div>
        <div class="message-expiry small mt-1">${timeAgo(m.sentAt)}</div>
      </div>
    </div>`;
  }).join('');
  wrap.dataset.rendered = '1';

  if (wasAtBottom) wrap.scrollTop = wrap.scrollHeight;
}

// ── Renderers ────────────────────────────────────────────
export function renderConversationList() {
  const el = document.getElementById('convListWrap');
  if (el) el.innerHTML = loadingHtml();
}

// Only the messages area: the surrounding thread page (header, compose box)
// belongs to the page template and must stay intact.
export function renderThread() {
  const el = document.getElementById('threadMsgs');
  if (el) el.innerHTML = loadingHtml(t('thread.loading.status'));
}

// ── Thread UI ────────────────────────────────────────────
export function setupThreadUI() {
  const input = document.getElementById('msgInput');
  const btn = document.getElementById('sendBtn');
  if (!input || !btn) return;

  const uid = qs('uid');
  const counter = document.getElementById('charCount');
  const updateCounter = () => { if (counter) counter.textContent = String(MAX_LEN - input.value.length); };
  input.addEventListener('input', updateCounter);
  updateCounter();

  async function send() {
    const text = input.value.trim();
    if (!text || !uid) return;
    showSendError('');

    // Never send plain text: an encrypted envelope is required.
    if (!promptUnlock()) {
      showSendError(t('thread.unlock_required.error'));
      return;
    }
    let payload;
    try {
      const enc = await window.BBNCrypto.encryptMessage(text, await getPublicKey(uid), getMyId(), uid);
      payload = JSON.stringify({ cipher: enc });
    } catch (err) {
      showSendError(err?.code === 'KEY_BLOCKED' ? t('thread.key_blocked.error') : t('thread.encrypt_failed.error'));
      return;
    }

    if (!wsSend({ type: 'send', toUserId: uid, text: payload })) {
      showSendError(t('thread.not_connected.error'));
      return;
    }
    _lastSentText = text;
    input.value = '';
    updateCounter();
  }

  btn.onclick = send;
  input.addEventListener('keydown', e => {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); send(); }
  });
}

async function setupThreadHeader() {
  const uid = qs('uid');
  const nameEl = document.getElementById('threadDisplayName');
  const initialName = qs('name');
  if (nameEl && initialName) nameEl.textContent = initialName;

  const blockBtn = document.getElementById('threadBlockBtn');
  if (blockBtn && uid) {
    blockBtn.addEventListener('click', () => promptBlock(uid, nameEl?.textContent || initialName));
    document.addEventListener('bbn:user-blocked', () => { location.href = '/messages/'; }, { once: true });
  }

  if (uid) {
    const profile = await getProfileSafe(uid);
    if (profile?.nickname && nameEl) nameEl.textContent = profile.nickname;
    setupKeySecurity(uid);
  }
}

// ── Contact key: block and optional fingerprint ──────────
// A changed key blocks the thread for good (key-pins.js says why). The fingerprint panel is optional and can be
// switched off by the server (KEY_FINGERPRINT); the block cannot.
async function setupKeySecurity(uid) {
  const notice = document.getElementById('keyBlockedNotice');
  const input = document.getElementById('msgInput');
  const sendBtn = document.getElementById('sendBtn');
  const keyBtn = document.getElementById('threadKeyBtn');
  const modalEl = document.getElementById('keyModal');
  let blocked = null;
  try { await getPublicKey(uid); }
  catch (err) { if (err?.code === 'KEY_BLOCKED') blocked = err; else return; }

  if (blocked) {
    if (notice) {
      notice.textContent = t(blocked.reason === 'invalid' ? 'thread.key_invalid.error' : 'thread.key_blocked.error');
      notice.classList.remove('d-none');
    }
    if (input) input.disabled = true;
    if (sendBtn) sendBtn.disabled = true;
  }
  if (!keyBtn || !modalEl || !fingerprintEnabled()) return;
  keyBtn.classList.remove('d-none');
  keyBtn.addEventListener('click', () => openKeyModal(uid, modalEl, blocked));
}

async function openKeyModal(uid, modalEl, blocked) {
  const digitsEl = document.getElementById('keyDigits');
  const statusEl = document.getElementById('keyStatus');
  const verifyBtn = document.getElementById('keyVerifyBtn');
  const errEl = document.getElementById('keyError');
  const myId = getMyId();
  errEl.classList.add('d-none');
  verifyBtn.classList.add('d-none');
  digitsEl.textContent = '—';
  statusEl.textContent = '';
  if (window.bootstrap) bootstrap.Modal.getOrCreateInstance(modalEl).show();
  if (blocked) { statusEl.textContent = t('thread.key_modal.blocked.text'); return; }
  try {
    const theirKey = await getPublicKey(uid);
    const mine = (await Api.getMyKeys()).publicKey;
    digitsEl.textContent = await contactFingerprint(myId, mine, uid, theirKey);
    const refresh = () => {
      const v = isVerified(myId, uid);
      statusEl.textContent = t(v ? 'thread.key_modal.verified.status' : 'thread.key_modal.unverified.status');
      verifyBtn.classList.toggle('d-none', v);
    };
    refresh();
    verifyBtn.onclick = async () => {
      try { await markVerified(myId, uid, theirKey); refresh(); }
      catch { errEl.textContent = t('thread.key_modal.error'); errEl.classList.remove('d-none'); }
    };
  } catch {
    errEl.textContent = t('thread.key_modal.error');
    errEl.classList.remove('d-none');
  }
}

// ── First load over plain requests ───────────────────────
// The WebSocket pushes every update, but a page that only waits for it shows "loading" forever when the
// socket cannot connect (a deploy in progress, a flaky mobile network, a proxy). So the first state is
// also fetched with an ordinary request; once a WebSocket frame has arrived it is the newer truth and
// the request's answer is dropped.
async function loadFirstState(containerId, fetchMessages, apply, alreadyLive) {
  try {
    const messages = await fetchMessages();
    if (alreadyLive()) return;
    await apply(Array.isArray(messages) ? messages : (messages?.messages ?? []));
  } catch (err) {
    const el = document.getElementById(containerId);
    // Only replace the loading placeholder; the WebSocket may still deliver the real content.
    if (el?.querySelector('.bbn-loading') && err?.status !== 401) setNotice(containerId, t('messages.load_failed.error'));
  }
}

// ── Init ────────────────────────────────────────────────
export function initMessagesPage({ thread = false, convList = false } = {}) {
  if (!isRegistered()) {
    if (convList) setNotice('convListWrap', t('messages.login_required.notice'));
    if (thread) setNotice('threadMsgs', t('thread.login_required.notice'));
    return;
  }

  if (convList) {
    renderConversationList();
    loadFirstState('convListWrap', () => Api.getConversations(), handleConversationsUpdate, () => _wsConvSeen);
  }

  if (thread) {
    _threadInitialized = true;
    _viewUid = qs('uid') || null;
    if (!_viewUid) { setNotice('threadMsgs', t('thread.no_conversation.notice')); return; }
    renderThread();
    loadFirstState('threadMsgs', () => Api.getConversation(_viewUid), msgs => handleThreadUpdate(msgs, _viewUid), () => _wsThreadSeen);
    setupThreadUI();
    setupThreadHeader();
  }

  connectMsgWS();
}
