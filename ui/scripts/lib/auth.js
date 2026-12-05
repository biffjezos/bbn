// ============================================================
// bOOmbOOm.NOW! — Auth State (module version)
// ============================================================

import { Api } from './api.js';
import { adoptSavedLanguage, currentLanguageForAccount, t } from './i18n.js';
import { validateNewPassword } from './password-policy.js';
import { guestAllowed } from './app-state.js';
import { storeHeadshotAfterRegistration } from './verify.js';
import { forgetPosition, forgetRegisteredPosition } from './last-position.js';

const STORAGE_GUEST_KEY = 'bbn_guest_id';
const STORAGE_NICK_KEY  = 'bbn_nickname';
const STORAGE_SEX_KEY   = 'bbn_sex';
const STORAGE_GUEST_EXP = 'bbn_guest_exp';
const GUEST_TTL_MS      = 15 * 60 * 1000;
const GUEST_CLEANUP_MS  = 60 * 60 * 1000; // 1 hour

// Gives the OPAQUE export key of this login/registration and the account id (the token's sub) to the crypto
// worker. Resolves to false (and logs nothing sensitive) when that is not possible.
async function handOverSession(exportKey, account) {
    try {
        if (!window.BBNCrypto || !exportKey || !account) return false;
        await window.BBNCrypto.setSession(exportKey, account);
        return true;
    } catch (e) {
        console.warn('[Auth] Crypto session failed:', e.message);
        return false;
    }
}

function getOrCreateGuestId() {
    let id = localStorage.getItem(STORAGE_GUEST_KEY);
    if (!id) {
        if (typeof crypto !== 'undefined' && crypto.randomUUID) {
            id = crypto.randomUUID();
        } else {
            const b = crypto.getRandomValues(new Uint8Array(16));
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            const h = Array.from(b, x => x.toString(16).padStart(2, '0')).join('');
            id = `${h.slice(0,8)}-${h.slice(8,12)}-${h.slice(12,16)}-${h.slice(16,20)}-${h.slice(20)}`;
        }
        localStorage.setItem(STORAGE_GUEST_KEY, id);
    }
    return id;
}

export const Auth = (() => {
    // The login token is never visible to this code (HttpOnly cookie). What the page may know are the claims the
    // server reports for it (GET /api/session): userId, role, tier, accountType.
    let _claims = null;
    let _guestId = null;
    let _nickname = null;
    let _sex = null;
    let _isUser = false;
    let _countdownInterval = null;

    // The account id that binds the wrapped key and the messages is pinned ONCE per sign-in: the id the answer of the
    // login/register gave must equal the id of the session cookie, or nothing is wrapped or unlocked.
    async function loadClaimsFor(userId) {
        const claims = await loadClaims();
        if (!userId || typeof userId !== 'string' || !claims || claims.userId !== userId) {
            _claims = null;
            throw new Error(t('app.login_failed.error'));
        }
        return claims;
    }

    async function loadClaims() {
        try {
            const s = await Api.session();
            _claims = s?.authenticated ? { userId: s.userId, role: s.role, tier: s.tier || 'guest', accountType: s.accountType, registered: !!s.registered, admin: !!s.admin, venueManager: !!s.venueManager } : null;
        } catch { _claims = null; }
        // The tracked people ("compass") belong to the account: tell the map and favourites which account is active.
        window.dispatchEvent(new CustomEvent('bbn:meet-changed'));
        return _claims;
    }

    function saveToStorage() {
        if (_nickname) sessionStorage.setItem(STORAGE_NICK_KEY, _nickname);
        if (_sex)      sessionStorage.setItem(STORAGE_SEX_KEY, _sex);
    }

    function clearUserStorage() {
        sessionStorage.removeItem(STORAGE_NICK_KEY);
        sessionStorage.removeItem(STORAGE_SEX_KEY);
    }

    // The guest session is over (expired or not obtainable): its position is forgotten with it.
    function guestEnded() {
        forgetPosition();
        Auth.onGuestExpired?.();
    }

    function startCountdown(expiryMs) {
        const el = document.getElementById('guestCountdown');
        const timer = document.getElementById('countdownTimer');
        if (!el || !timer) return;
        el.classList.remove('d-none');
        if (_countdownInterval) clearInterval(_countdownInterval);
        _countdownInterval = setInterval(() => {
            const rem = expiryMs - Date.now();
            if (rem <= 0) {
                clearInterval(_countdownInterval);
                timer.textContent = '0:00';
                el.classList.add('d-none');
                guestEnded();
                return;
            }
            const m = Math.floor(rem / 60000);
            const s = Math.floor((rem % 60000) / 1000).toString().padStart(2,'0');
            timer.textContent = `${m}:${s}`;
        }, 1000);
    }

    function stopCountdown() {
        if (_countdownInterval) clearInterval(_countdownInterval);
        document.getElementById('guestCountdown')?.classList.add('d-none');
    }

    return {
        async init() {
            const claims = await loadClaims();
            if (claims?.registered) {
                _nickname = sessionStorage.getItem(STORAGE_NICK_KEY);
                _sex = sessionStorage.getItem(STORAGE_SEX_KEY);
                _isUser = true;
                // A session restored by the cookie in a fresh tab has nothing in this tab's storage: ask the account
                // (the menu would show a dash and look signed out).
                if (!_nickname) {
                    try {
                        const me = await Api.getMe();
                        _nickname = me?.nickname || null;
                        _sex = me?.sex || _sex;
                        if (_nickname) sessionStorage.setItem(STORAGE_NICK_KEY, _nickname);
                        if (_sex) sessionStorage.setItem(STORAGE_SEX_KEY, _sex);
                    } catch { /* the menu keeps its dash; nothing else depends on it */ }
                }
                Auth.onLogin?.({ nickname: _nickname, sex: _sex });
                await Auth.onNeedsUnlock?.();
                return;
            }
            clearUserStorage();
            forgetRegisteredPosition(); // a registered session that did not come back: its position goes with it
            // A closed app has no guests: nothing is requested, nothing starts (the notice explains).
            if (!guestAllowed()) return;
            await Auth.initGuest();
        },

        async initGuest(_retry = false) {
            if (!guestAllowed()) return;
            _sex = null;
            _nickname = null;
            _guestId = getOrCreateGuestId();
            const now = Date.now();
            const storedExp = parseInt(localStorage.getItem(STORAGE_GUEST_EXP) || '0', 10);

            if (storedExp && storedExp <= now && (now - storedExp) < GUEST_CLEANUP_MS) {
                _claims = null;
                _isUser = false;
                guestEnded();
                return;
            }

            if (storedExp && (now - storedExp) >= GUEST_CLEANUP_MS) {
                localStorage.removeItem(STORAGE_GUEST_EXP);
            }

            try {
                await Api.guestAuth(_guestId); // the server answers with the cookie, not with a token
                await loadClaims();
                _isUser = false;

                if (storedExp && storedExp > now) {
                    startCountdown(storedExp);
                } else {
                    const expiryMs = now + GUEST_TTL_MS;
                    localStorage.setItem(STORAGE_GUEST_EXP, String(expiryMs));
                    startCountdown(expiryMs);
                }
                Auth.onGuestReady?.();
            } catch (err) {
                if (err.status === 429 && !_retry) {
                    await new Promise(r => setTimeout(r, Math.min(err.retryAfter ?? 2, 10) * 1000));
                    return Auth.initGuest(true);
                }
                console.warn('[Auth] Guest token failed', err);
                if (err.status === 429) Auth.onRateLimited?.(err.retryAfter);
                // A closed app is announced by the closed notice, not by the "guest session ended" screen.
                if (err.data?.code !== 'APP_CLOSED') guestEnded();
            }
        },

        async login({ email, password }) {
            const { exportKey, ...data } = await Api.login({ email, password, guestId: _guestId });
            // The export key goes to the crypto worker (the key unwrap needs it) and nowhere else.
            await loadClaimsFor(data.userId);
            await handOverSession(exportKey, data.userId);
            _nickname = data.nickname;
            _sex = data.sex;
            _isUser = true;
            saveToStorage();
            stopCountdown();
            localStorage.removeItem(STORAGE_GUEST_EXP);
            Auth.onLogin?.({ nickname: _nickname, sex: _sex });
            // Take over the language saved on the account; an account without one keeps the current.
            try {
                const me = await Api.getMe();
                if (me?.language) adoptSavedLanguage(me.language);
                else await Api.updateMe({ language: currentLanguageForAccount() });
            } catch { /* language is a convenience, never block the login */ }
            return data;
        },

        async register(fields) {
            validateNewPassword(fields.password); // before anything is sent

            const { exportKey, ...data } = await Api.register({ ...fields, guestId: _guestId });
            // The account id is only known now; the key pair is wrapped with this registration's export key.
            let publicKeyB64 = null, encBlob = null;
            await loadClaimsFor(data.userId);
            if (window.BBNCrypto && await handOverSession(exportKey, data.userId)) {
                try {
                    ({ publicKeyB64, encBlob } = await window.BBNCrypto.setup(fields.password));
                } catch (e) {
                    console.warn('[Auth] Crypto setup failed:', e.message);
                }
            }
            _nickname = data.nickname;
            _sex = data.sex;
            _isUser = true;
            saveToStorage();
            stopCountdown();
            localStorage.removeItem(STORAGE_GUEST_EXP);

            if (publicKeyB64 && encBlob) {
                let keysSaved = false;
                try { await Api.saveKeys(publicKeyB64, encBlob); keysSaved = true; }
                catch (e) { console.warn('[Auth] Failed to save crypto keys:', e.message); }
                // The crypto worker holds the new account key right now; this is the only moment the headshot can be sealed.
                if (keysSaved) await storeHeadshotAfterRegistration();
            }

            Auth.onLogin?.({ nickname: _nickname, sex: _sex });
            // A new account starts with the language that is active now.
            try { await Api.updateMe({ language: currentLanguageForAccount() }); } catch { /* best effort */ }
            return data;
        },

        updateProfile(fields) {
            if (fields.sex !== undefined) { _sex = fields.sex; if (_sex) sessionStorage.setItem(STORAGE_SEX_KEY, _sex); }
            if (fields.nickname !== undefined) { _nickname = fields.nickname; sessionStorage.setItem(STORAGE_NICK_KEY, _nickname); }
        },

        async logout() {
            forgetPosition();
            Auth.onLogout?.();
            window.BBNCrypto?.endSession();
            window.BBNCrypto?.lock();
            clearUserStorage();
            _claims = _nickname = _sex = null;
            _isUser = false;
            window.dispatchEvent(new CustomEvent('bbn:meet-changed'));
            try { await Api.logout(); } catch { /* the cookie ends with the browser session anyway */ }
            await Auth.initGuest();
        },

        async deleteAccount() {
            await Api.deleteMe();
            try { if (_claims?.userId) localStorage.removeItem('bbn_meet:' + _claims.userId); } catch { /* storage unavailable */ } // the account's tracked people (see meet.js)
            forgetPosition();
            Auth.onLogout?.();
            window.BBNCrypto?.endSession();
            window.BBNCrypto?.lock();
            clearUserStorage();
            _claims = _nickname = _sex = null;
            _isUser = false;
            try { await Api.logout(); } catch { /* see logout() */ }
            await Auth.initGuest();
        },

        getTier: () => _claims?.tier || 'guest',
        getRole: () => _claims?.role ?? null,
        // What the role means comes from the server (/api/session): the page does not list role names.
        isAdmin: () => !!_claims?.admin,
        isVenueManager: () => !!_claims?.venueManager,
        getMyId: () => _claims?.userId ?? null,
        getAccountType: () => _claims?.accountType ?? null,
        // A session exists (guest or registered); the token itself is not available to scripts.
        hasSession: () => !!_claims,
        getNickname: () => _nickname,
        getSex: () => _sex,
        isRegistered: () => _isUser,
        getGuestId: () => _guestId,
        getProfile: () => ({ nickname: _nickname, sex: _sex }),

        onLogin: null,
        onLogout: null,
        onGuestReady: null,
        onGuestExpired: null,
        onNeedsUnlock: null,
        onRateLimited: null
    };
})();