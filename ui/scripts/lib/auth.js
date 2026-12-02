// ============================================================
// bOOmbOOm.NOW! — Auth State (module version)
// ============================================================

import { Api } from './api.js';
import { adoptSavedLanguage, currentLanguageForAccount } from './i18n.js';
import { validateNewPassword } from './password-policy.js';

const STORAGE_TOKEN_KEY = 'bbn_token';
const STORAGE_GUEST_KEY = 'bbn_guest_id';
const STORAGE_NICK_KEY  = 'bbn_nickname';
const STORAGE_SEX_KEY   = 'bbn_sex';
const STORAGE_GUEST_EXP = 'bbn_guest_exp';
const GUEST_TTL_MS      = 15 * 60 * 1000;
const GUEST_CLEANUP_MS  = 60 * 60 * 1000; // 1 hour

function parseJwt(token) {
    try {
        return JSON.parse(atob(token.split('.')[1].replace(/-/g,'+').replace(/_/g,'/')));
    } catch { return null; }
}

// Gives the OPAQUE export key of this login/registration and the account id (the token's sub) to the crypto
// worker. Resolves to false (and logs nothing sensitive) when that is not possible.
async function handOverSession(exportKey, token) {
    try {
        const account = parseJwt(token)?.sub;
        if (!window.BBNCrypto || !exportKey || !account) return false;
        await window.BBNCrypto.setSession(exportKey, account);
        return true;
    } catch (e) {
        console.warn('[Auth] Crypto session failed:', e.message);
        return false;
    }
}

function isTokenExpired(token) {
    const p = parseJwt(token);
    if (!p?.exp) return true;
    return Date.now() / 1000 >= p.exp;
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
    let _token = null;
    let _guestId = null;
    let _nickname = null;
    let _sex = null;
    let _isUser = false;
    let _countdownInterval = null;

    function saveToStorage() {
        if (_token)    sessionStorage.setItem(STORAGE_TOKEN_KEY, _token);
        if (_nickname) sessionStorage.setItem(STORAGE_NICK_KEY, _nickname);
        if (_sex)      sessionStorage.setItem(STORAGE_SEX_KEY, _sex);
    }

    function setBbnCookie(token) {
        document.cookie = `bbn_tok=${token}; SameSite=Strict; Secure; Path=/`;
    }

    function clearBbnCookie() {
        document.cookie = 'bbn_tok=; Max-Age=0; Path=/';
    }

    function clearUserStorage() {
        sessionStorage.removeItem(STORAGE_TOKEN_KEY);
        sessionStorage.removeItem(STORAGE_NICK_KEY);
        sessionStorage.removeItem(STORAGE_SEX_KEY);
        localStorage.removeItem('bbn_meet');
        clearBbnCookie();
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
                Auth.onGuestExpired?.();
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
            const stored = sessionStorage.getItem(STORAGE_TOKEN_KEY);
            if (stored && !isTokenExpired(stored)) {
                _token = stored;
                _nickname = sessionStorage.getItem(STORAGE_NICK_KEY);
                // The token carries no personal data; sex is kept next to the nickname.
                _sex = sessionStorage.getItem(STORAGE_SEX_KEY) ?? parseJwt(stored)?.sex ?? null; // old tokens (before this change) still carry it
                _isUser = true;
                setBbnCookie(stored);
                Auth.onLogin?.({ nickname: _nickname, sex: _sex });
                await Auth.onNeedsUnlock?.();
                return;
            }
            if (stored) clearUserStorage();
            await Auth.initGuest();
        },

        async initGuest(_retry = false) {
            _sex = null;
            _nickname = null;
            _guestId = getOrCreateGuestId();
            const now = Date.now();
            const storedExp = parseInt(localStorage.getItem(STORAGE_GUEST_EXP) || '0', 10);

            if (storedExp && storedExp <= now && (now - storedExp) < GUEST_CLEANUP_MS) {
                _token = null;
                _isUser = false;
                Auth.onGuestExpired?.();
                return;
            }

            if (storedExp && (now - storedExp) >= GUEST_CLEANUP_MS) {
                localStorage.removeItem(STORAGE_GUEST_EXP);
            }

            try {
                const data = await Api.guestAuth(_guestId);
                _token = data.token;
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
                Auth.onGuestExpired?.();
            }
        },

        async login({ email, password }) {
            const { exportKey, ...data } = await Api.login({ email, password, guestId: _guestId });
            // The export key goes to the crypto worker (the key unwrap needs it) and nowhere else.
            await handOverSession(exportKey, data.token);
            _token = data.token;
            _nickname = data.nickname;
            _sex = data.sex;
            _isUser = true;
            saveToStorage();
            setBbnCookie(_token);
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
            if (window.BBNCrypto && await handOverSession(exportKey, data.token)) {
                try {
                    ({ publicKeyB64, encBlob } = await window.BBNCrypto.setup(fields.password));
                } catch (e) {
                    console.warn('[Auth] Crypto setup failed:', e.message);
                }
            }
            _token = data.token;
            _nickname = data.nickname;
            _sex = data.sex;
            _isUser = true;
            saveToStorage();
            setBbnCookie(_token);
            stopCountdown();
            localStorage.removeItem(STORAGE_GUEST_EXP);

            if (publicKeyB64 && encBlob) {
                try { await Api.saveKeys(publicKeyB64, encBlob); }
                catch (e) { console.warn('[Auth] Failed to save crypto keys:', e.message); }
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

        refreshToken(token) { if (token) { _token = token; sessionStorage.setItem(STORAGE_TOKEN_KEY, token); setBbnCookie(token); } },

        logout() {
            Auth.onLogout?.();
            window.BBNCrypto?.endSession();
            window.BBNCrypto?.lock();
            clearUserStorage();
            _token = _nickname = _sex = null;
            _isUser = false;
            Auth.initGuest();
        },

        async deleteAccount() {
            await Api.deleteMe();
            Auth.onLogout?.();
            window.BBNCrypto?.endSession();
            window.BBNCrypto?.lock();
            clearUserStorage();
            _token = _nickname = _sex = null;
            _isUser = false;
            Auth.initGuest();
        },

        getTier: () => parseJwt(_token)?.tier || 'guest',
        getToken: () => _token,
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