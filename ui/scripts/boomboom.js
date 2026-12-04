// boomboom.js
// ============================================================
// bOOmbOOm.NOW! — app.js (ES6 modular, cleaned & fixed)
// ============================================================

// ------------------ Imports ------------------
import { Api } from './lib/api.js';
import { loadAppState, getAppMode, loginAllowed, registerAllowed } from './lib/app-state.js';
import { Auth } from './lib/auth.js';
import { promptBlock } from './lib/blocks.js';
import { BBNCrypto } from './lib/crypto.js';
import { initDebugConsole } from './lib/debug.js';
import { renderFavourites, initSearchBar } from './lib/favourites.js';
import { GeoState, initGeo, pushLocation, connectLocWS, closeLocWS } from './lib/geo.js';
import { initUnlockButton, wireAuthHooks } from './lib/lock.js';
import { initLanguageSelects, t } from './lib/i18n.js';
import { BbnPrefs } from './lib/prefs.js';
import { MapModule } from './lib/map.js';
import * as Messages from './lib/messages.js';
import { initNotifications } from './lib/notifications.js';
import { OpaqueClient } from './lib/opaque-client.js';
import { initMyProfile, initPublicProfile } from './lib/profile.js';
import { PWAInstall } from './lib/pwa-install.js';
import { initSettings } from './lib/settings.js';
import { initVerify, getAttestation, resetVerified, verificationRequiredForRegistration } from './lib/verify.js';
import { warmUpBackend } from './lib/warmup.js';

// ------------------ Constants ------------------
const BASE = '';
const $ = (id) => document.getElementById(id);
const escHtml = (s) => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

// Protected routes — guests must not access these
const PROTECTED_PATHS = [
  BASE + '/messages',
  BASE + '/favourites',
  BASE + '/profile',
  BASE + '/admin',
  BASE + '/settings',
];

// ------------------ Helpers ------------------
// The UI follows the state of the app (app-state.js): only what works is offered. Bootstrap classes only.
// Shown AFTER the session is known, so a signed-in admin does not see a notice that is not meant for them.
function renderAppState() {
  const mode = getAppMode();
  document.getElementById('regAdminCodeGroup')?.classList.toggle('d-none', mode !== 'setup');
  applyModeToTriggers();
  const container = $('notifBanner');
  if (!container) return;
  container.querySelector('.bbn-app-closed-banner')?.remove();
  if (mode === null || mode === 'open') return;
  const text = mode === 'setup' ? t('app.setup_pending.notice')
    : mode === 'closed' ? t('app.unavailable.notice')
    : Auth.isAdmin() ? t('app.setup_code_still_set.notice')
    : t('app.closed.notice');
  const div = document.createElement('div');
  div.className = 'alert alert-warning mb-0 rounded-0 text-center bbn-app-closed-banner';
  div.setAttribute('role', 'alert');
  div.textContent = text;
  container.appendChild(div);
}

// Login and register buttons exist only where the state allows them (also the ones built later, and the ones in
// page content); a modal that is not allowed does not open at all.
function applyModeToTriggers() {
  document.querySelectorAll('[data-bs-target="#loginModal"]').forEach(el => el.classList.toggle('d-none', !loginAllowed()));
  document.querySelectorAll('[data-bs-target="#registerModal"]').forEach(el => el.classList.toggle('d-none', !registerAllowed()));
}
function guardModals() {
  [['loginModal', loginAllowed], ['registerModal', registerAllowed]].forEach(([id, allowed]) => {
    document.getElementById(id)?.addEventListener('show.bs.modal', (e) => { if (!allowed()) e.preventDefault(); });
  });
}

async function refreshAppState() {
  await loadAppState();
  renderAppState();
}

function showRateLimitBanner(retryAfter) {
  const container = $('notifBanner');
  if (!container) return;
  if (container.querySelector('.bbn-rate-limit-banner')) return;

  const div = document.createElement('div');
  div.className = 'alert alert-warning alert-dismissible d-flex align-items-center gap-2 mb-0 rounded-0 bbn-rate-limit-banner';
  div.setAttribute('role', 'alert');
  div.style.cssText = 'border-left:none;border-right:none;border-top:none';
  div.innerHTML =
    '<i class="bi bi-exclamation-triangle-fill flex-shrink-0"></i>' +
    '<span>' + (retryAfter ? '<span class="d-block">' + escHtml(t('app.rate_limit.wait', { seconds: retryAfter })) + '</span>' : '') +
    escHtml(t('app.rate_limit.notice')) + ' ' +
    `<a href="${BASE}/donate/" class="alert-link">${escHtml(t('app.rate_limit_support.text'))}</a></span>` +
    '<button type="button" class="btn-close ms-auto flex-shrink-0"></button>';

  div.querySelector('.btn-close').onclick = () => div.remove();
  container.appendChild(div);
}

// Redirect to home if on a protected route
function redirectIfProtected() {
  if (PROTECTED_PATHS.some(p => location.pathname.startsWith(p))) {
    window.location.href = BASE + '/';
  }
}

// ------------------ UI State ------------------
function buildDesktopNav(isReg) {
  const el = $('navLinksDesktop');
  if (!el) return;

  const p = location.pathname;

  if (!isReg) {
    el.innerHTML =
      '<button class="btn btn-bbn-ghost btn-sm" data-bs-toggle="modal" data-bs-target="#loginModal">' + escHtml(t('app.nav_login.button')) + '</button>' +
      '<button class="btn btn-bbn-primary btn-sm" data-bs-toggle="modal" data-bs-target="#registerModal">' + escHtml(t('app.nav_signup.button')) + '</button>';
  } else {
    el.innerHTML = `
      <a href="${BASE}/messages/" class="nav-link ${p.startsWith(BASE + '/messages/') ? 'active' : ''}">
        <i class="bi bi-chat-dots me-1"></i>${escHtml(t('app.nav_messages.label'))}</a>
      <a href="${BASE}/favourites/" class="nav-link ${p.startsWith(BASE + '/favourites/') ? 'active' : ''}">
        <i class="bi bi-star me-1"></i>${escHtml(t('app.nav_favourites.label'))}</a>
      <a href="${BASE}/profile/" class="nav-link ${p.startsWith(BASE + '/profile/') ? 'active' : ''}">
        <i class="bi bi-person-circle me-1"></i>${escHtml(t('app.nav_profile.label'))}</a>
    `;
  }
}

function syncOffcanvas(isReg) {
  const guestMenu = $('guestMenu');
  const userMenu = $('userMenu');
  const adminLink = $('adminNavLink');

  if (!guestMenu || !userMenu) return;

  if (adminLink) {
    adminLink.classList.toggle('d-none', !(isReg && Auth.isAdmin()));
  }

  if (isReg) {
    guestMenu.classList.add('d-none');
    userMenu.classList.remove('d-none');

    const nickEl = $('menuNickname');
    if (nickEl) {
      const profile = Auth.getProfile();
      nickEl.textContent = profile.nickname || '—';

      const color =
        profile.sex === 'f' ? 'var(--bbn-pink-light)' :
        profile.sex === 'm' ? 'var(--bbn-blue-light)' :
        'var(--bbn-text)';

      nickEl.style.cssText = `-webkit-text-fill-color:${color}; color:${color}`;
    }
  } else {
    guestMenu.classList.remove('d-none');
    userMenu.classList.add('d-none');
  }
}

function applyAuthState(isReg) {
  buildDesktopNav(isReg);
  syncOffcanvas(isReg);
  applyModeToTriggers();
}

// ------------------ Auth Hooks ------------------
function wireAuth(mapModule) {
  Auth.onLogin = () => {
    applyAuthState(true);

    if (window.DEBUG) {
      console.log('[App] onLogin fired, sex:', Auth.getSex());
    }

    mapModule.refreshMarkers();
    mapModule.refreshRadius();
    mapModule.loadFavourites();
    setTimeout(() => mapModule.refreshMarkers(), 1000);
    renderFavourites(true);
    BbnPrefs.sync();
  };

  Auth.onLogout = () => {
    applyAuthState(false);
    mapModule.onLogout();

    if (PROTECTED_PATHS.some(p => location.pathname.startsWith(p))) {
      window.location.href = BASE + '/';
    }
  };

  Auth.onRateLimited = showRateLimitBanner;

  // Fetch guest tier radius after guest init completes — at this point _token is
  // the guest token, so getTier() correctly returns 'guest' rather than a stale tier.
  Auth.onGuestReady = () => { mapModule.refreshRadius(); };
  Auth.onGuestExpired = () => { mapModule.onGuestExpired(); };
}

// ------------------ Auth Form Wiring ------------------
// Called immediately at page load — must not wait for auth to complete
function wireAuthForms() {
  const loginForm = document.getElementById('loginForm');
  if (loginForm) {
    loginForm.addEventListener('submit', async (e) => {
      e.preventDefault();
      const email    = document.getElementById('loginEmail').value.trim();
      const password = document.getElementById('loginPassword').value;
      const errorEl  = document.getElementById('loginError');
      const btn      = document.getElementById('loginSubmitBtn');
      // The box is shown only after the server said the account is at its session limit; one tick is one use.
      const endOldRow = document.getElementById('loginEndOldRow');
      const endOldBox = document.getElementById('loginEndOld');
      const endOldSessions = !endOldRow.classList.contains('d-none') && endOldBox.checked;
      errorEl.classList.add('d-none');
      btn.disabled = true;
      let atLimit = false;
      try {
        await Auth.login({ email, password, endOldSessions });
        bootstrap.Modal.getInstance(document.getElementById('loginModal'))?.hide();
      } catch (err) {
        atLimit = err.data?.code === 'SESSION_LIMIT';
        errorEl.textContent = err.message || t('app.login_failed.error');
        errorEl.classList.remove('d-none');
      } finally {
        document.getElementById('loginPassword').value = '';
        endOldBox.checked = false;
        endOldRow.classList.toggle('d-none', !atLimit);
        btn.disabled = false;
      }
    });
  }

  // The password field starts read-only so browsers do not autofill it; typing/focus enables it.
  // (An inline onfocus attribute would need 'unsafe-inline' in the Content-Security-Policy.)
  document.getElementById('regPassword')?.addEventListener('focus', (e) => e.target.removeAttribute('readonly'), { once: true });

  initVerify();

  const registerForm = document.getElementById('registerForm');
  if (registerForm) {
    registerForm.addEventListener('submit', async (e) => {
      e.preventDefault();
      // The disabled button is not the only guard: in mode "required", no attestation, no registration.
      if (verificationRequiredForRegistration() && !getAttestation()) {
        const err = document.getElementById('registerError');
        err.textContent = t('register.verify_required.error');
        err.classList.remove('d-none');
        return;
      }
      const email    = document.getElementById('regEmail').value.trim();
      const nickname = document.getElementById('regNickname').value.trim();
      const password = document.getElementById('regPassword').value;
      const age      = document.getElementById('regAge').value;
      const sex      = document.getElementById('regSex').value;
      const adminSetupCode = document.getElementById('regAdminCode')?.value.trim() || '';
      const errorEl  = document.getElementById('registerError');
      const btn      = document.getElementById('regSubmitBtn');
      errorEl.classList.add('d-none');
      btn.disabled = true;
      try {
        await Auth.register({ email, nickname, password, age, sex, adminSetupCode, attestation: getAttestation() });
        await refreshAppState(); // the first admin changes the state of the app
        resetVerified(); // a new attestation is needed for the next registration
        bootstrap.Modal.getInstance(document.getElementById('registerModal'))?.hide();
      } catch (err) {
        errorEl.textContent = err.message || t('app.register_failed.error');
        errorEl.classList.remove('d-none');
      } finally {
        document.getElementById('regPassword').value = '';
        const codeEl = document.getElementById('regAdminCode');
        if (codeEl) codeEl.value = '';
        btn.disabled = verificationRequiredForRegistration() && !getAttestation();
      }
    });
  }
}

// ------------------ UI Wiring ------------------
function wireUI(mapModule) {

  // FAB
  const fab = $('fabCentre');
  if (fab) {
    fab.addEventListener('click', () => mapModule.centreOnSelf());
  }

  // Logout
  const logoutBtn = $('logoutBtn');
  if (logoutBtn) {
    logoutBtn.onclick = () => {
      bootstrap.Offcanvas.getInstance($('appMenu'))?.hide();
      Auth.logout();
    };
  }

  // Handle message links
  const msgLink = $('pinMessageLink');
  if (msgLink) {
    const userId = msgLink.dataset.userId;
    const nickname = msgLink.dataset.nickname;
    if (userId) {
      msgLink.href = '/messages/thread/?uid=' + encodeURIComponent(userId) + '&name=' + encodeURIComponent(nickname || '');
      msgLink.classList.add('d-none');

      // Check if the user can receive messages
      Api.getProfile(userId).then(function(profile) {
        if (profile.canReceiveMessages === false) return;

        // Check for mutual favourites
        Api.isMutualFavourite(userId).then(function(data) {
          if (data.mutual) {
            msgLink.classList.remove('d-none');
          }
        }).catch(function() {});
      }).catch(function() {});
    }
  }
}

// ------------------ Init App ------------------
async function initApp() {

  // Expose globals for modules that still use window.* lookups
  window.Auth = Auth;
  window.Api = Api;
  window.OpaqueClient = OpaqueClient;
  window.BbnPrefs = BbnPrefs;

  // Service Worker
  if ('serviceWorker' in navigator) {
    try {
      await navigator.serviceWorker.register('/service-worker.js', { scope: '/' });
    } catch (err) {
      console.error('SW registration failed:', err);
    }
  }

  // Core systems
  initDebugConsole();

  // Use the imported MapModule directly (no need for 'new')
  const mapModule = MapModule;

  // (the favourites list is first rendered below, once auth is known: an earlier render would flash the login button)
  initSearchBar();
  PWAInstall.init();
  initUnlockButton();
  initLanguageSelects();
  warmUpBackend();

  // Auth wiring — must come before Auth.init() so hooks are set before auth completes
  wireAuth(mapModule);
  wireAuthHooks();   // wire lock module into Auth lifecycle
  initNotifications();

  // Wire login/register forms immediately — must not wait for auth,
  // as guests use these forms before auth completes
  wireAuthForms();
  guardModals();
  document.addEventListener('bbn:app-closed', refreshAppState);

  // Set __authReady BEFORE initGeo — geo.js checks instanceof Promise
  // The state of the app is known before the session and the location start; the notice comes after the session.
  window.__authReady = (async () => { await loadAppState(); await Auth.init(); renderAppState(); })();

  initGeo();
  GeoState.pushLocation = pushLocation;
  GeoState.connectLocWS = connectLocWS;
  GeoState.closeLocWS = closeLocWS;

  await window.__authReady;

  // Route guard — redirect unauthenticated users from protected pages.
  // Handles expired tokens on page load (Auth.init() falls through to guest
  // without calling onLogout, so the redirect in onLogout doesn't fire).
  if (!Auth.isRegistered()) {
    if (PROTECTED_PATHS.some(p => location.pathname.startsWith(p))) {
      window.location.href = BASE + '/';
      return;
    }
    // Fetch guest tier radius — refreshRadius() is only called on Auth.onLogin,
    // so fresh guest page loads would otherwise show no radius circle.
    mapModule.refreshRadius();
  }

  // Apply UI state AFTER auth is ready
  applyAuthState(Auth.isRegistered());

  // Re-render favourites now that auth is known (initial call was before auth)
  if (document.getElementById('favListWrap')) renderFavourites(true);

  // Messages: conversation list
  if (document.getElementById('convListWrap')) {
    Messages.initMessagesPage({ convList: true });
  }

  // Messages: thread view
  if (document.getElementById('threadMsgs')) {
    Messages.initMessagesPage({ thread: true });
  }

  // Admin: dynamically load admin.js (non-module) after auth is ready
  if (document.getElementById('adminPanel')) {
    const s = document.createElement('script');
    s.src = '/scripts/admin.js';
    document.body.appendChild(s);
  }

  // Settings and profile pages require auth (token for API calls)
  // Sync preferences in background — don't block settings page on API timeout
  if (Auth.isRegistered()) BbnPrefs.sync();
  initSettings();
  if (document.getElementById('profileFormWrap')) initMyProfile();
  if (document.getElementById('pubProfilePage'))  initPublicProfile();

  // Wire remaining UI (logout, message links, etc.)
  wireUI(mapModule);
}

// ------------------ Boot ------------------
// Modules wait for i18n.js (top-level await), so DOMContentLoaded may already have fired.
if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', initApp);
else initApp();
