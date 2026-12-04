// ============================================================
// bOOmbOOm.NOW! — API Client (module version)
// ============================================================

import { t } from './i18n.js';
import { apiErrorMessage } from './api-errors.js';
import { passwordNew } from './password-normalize.js';

const DEBUG = true;
const API_BASE = '/api';

// Seconds to wait from a Retry-After header (whole seconds), kept within 1..120; null when absent or not a number.
export function retryAfterSeconds(header) {
    const n = Number.parseInt(header ?? '', 10);
    return Number.isFinite(n) ? Math.min(120, Math.max(1, n)) : null;
}

// options.quiet: no debug logging (the verify calls carry camera frames and an attestation).
// options.timeoutMs: replaces the default 10 s. options.signal: lets the caller cancel the request.
async function apiFetch(path, options = {}, _retries = 1) {
    const { quiet = false, timeoutMs = 10000, signal: callerSignal, ...fetchOptions } = options;
    options = fetchOptions;
    // The login token is an HttpOnly cookie the browser sends by itself; this header is the CSRF marker the
    // server requires on every request that changes something.
    const headers = {
        'Content-Type': 'application/json',
        'X-Requested-With': 'bbn',
        ...(options.headers || {}),
    };

    const url = `${API_BASE}${path}`;
    // `quiet` must skip the whole line: building its arguments would parse the (large) body for nothing.
    if (DEBUG && !quiet) console.log('[API] →', options.method || 'GET', url, options.body ? JSON.parse(options.body) : '');

    let res;
    try {
        const timeout = AbortSignal.timeout(timeoutMs);
        res = await fetch(url, { ...options, headers, signal: callerSignal ? AbortSignal.any([callerSignal, timeout]) : timeout });
    } catch (networkErr) {
        if (DEBUG) console.error('[API] Network error:', networkErr.message, 'URL:', url);
        if (_retries > 0 && !callerSignal?.aborted) {
            await new Promise(r => setTimeout(r, 1500));
            return apiFetch(path, { ...options, quiet, timeoutMs, signal: callerSignal }, _retries - 1);
        }
        throw networkErr;
    }

    const data = await res.json().catch(() => ({}));
    if (DEBUG && !quiet) console.log('[API] ←', res.status, url, data);

    if (res.status >= 500 && _retries > 0) {
        if (DEBUG) console.warn('[API] 5xx, retrying in 1.5 s…', res.status, url);
        await new Promise(r => setTimeout(r, 1500));
        return apiFetch(path, { ...options, quiet, timeoutMs, signal: callerSignal }, _retries - 1);
    }

    if (!res.ok) {
        const err = new Error(apiErrorMessage(data, `HTTP ${res.status}`));
        err.status = res.status;
        err.data = data;
        if (res.status === 429) {
            err.retryAfter = retryAfterSeconds(res.headers.get('Retry-After'));      // capped (the app's guest retry waits)
            const raw = Number(res.headers.get('Retry-After'));
            err.retryAfterRaw = Number.isFinite(raw) && raw > 0 ? raw : null;       // the real wait, for texts that tell it
        }
        else if (res.status === 503 && data.retryAfter != null) err.retryAfter = retryAfterSeconds(String(data.retryAfter));
        if (res.status === 403 && data.required) {
            document.dispatchEvent(new CustomEvent('bbn:tier-gate', { detail: data }));
        }
        if (res.status === 403 && data.code === 'SESSION_LOCKED') {
            // The server says this session is locked (locked in another tab, or by the timers): the page asks for the password.
            document.dispatchEvent(new CustomEvent('bbn:session-locked'));
        }
        if (res.status === 401 && (data.code === 'TOKEN_REVOKED' || data.code === 'TOKEN_INVALID')) {
            window.Auth?.logout?.();
        }
        if (data.code === 'APP_CLOSED') {
            // The app is closed (no admin yet, or only the admin may use it): a signed-in user is signed out at once.
            document.dispatchEvent(new CustomEvent('bbn:app-closed'));
            if (window.Auth?.isRegistered?.()) window.Auth.logout();
        }
        throw err;
    }

    return data;
}

export const Api = {
    guestAuth: (guestId) => apiFetch('/auth/guest', { method: 'POST', body: JSON.stringify({ guestId }) }),

    // Resolves to the server's answer plus `exportKey` (base64, the OPAQUE export key of the new record). The
    // caller hands it to the crypto worker and must not store it anywhere else.
    register: async ({ email, nickname, password, age, sex, adminSetupCode, attestation }) => {
        const opaque = window.OpaqueClient;
        const emailHash = await opaque.hashEmail(email);
        const regRequest = await opaque.registerStart(password);
        const startRes = await apiFetch('/auth/register/start', {
            method: 'POST',
            body: JSON.stringify({ emailHash, registrationRequest: regRequest }),
        });
        const { upload: regUpload, exportKey } = await opaque.registerFinish(password, startRes.registrationResponse);
        const data = await apiFetch('/auth/register/finish', {
            method: 'POST',
            body: JSON.stringify({ emailHash, registrationUpload: regUpload, nickname, age: Number(age), sex, ...(adminSetupCode ? { adminSetupCode } : {}), ...(attestation ? { attestation } : {}) }),
        });
        return { ...data, exportKey };
    },

    // Resolves to the server's answer plus `exportKey` (base64, the OPAQUE export key of this login).
    login: async ({ email, password, guestId, endOldSessions = false }) => {
        const opaque = window.OpaqueClient;
        const emailHash = await opaque.hashEmail(email);
        const pw = passwordNew(password);
        const loginReq = await opaque.loginStart(pw);
        const startRes = await apiFetch('/auth/login/start', {
            method: 'POST',
            body: JSON.stringify({ emailHash, credentialRequest: loginReq, guestId }),
        });
        const finishData = await opaque.loginFinish(pw, startRes.credentialResponse);
        const data = await apiFetch('/auth/login/finish', {
            method: 'POST',
            body: JSON.stringify({
                emailHash,
                stateToken: startRes.stateToken,
                credentialFinalization: finishData.finalization,
                guestId,
                // Only a real `true` ends the account's other website sessions (the server reads it after the proof).
                ...(endOldSessions === true ? { endOldSessions: true } : {}),
            }),
        });
        return { ...data, exportKey: finishData.exportKey };
    },

    // Lock this session on the server: every later request is refused (SESSION_LOCKED) until reauth() succeeds.
    lock: () => apiFetch('/auth/lock', { method: 'POST', body: '{}', quiet: true }),

    // Unlock = prove the password again for THIS session's own account (OPAQUE login without the email: the server
    // takes the account from the session). On success the server unlocks the session and sets the fresh cookie.
    // Resolves to { exportKey } (base64): the caller hands it to the crypto worker to open the account key.
    // Throws Error('WRONG_PASSWORD') for a wrong password (the client proof fails, or the server refuses it).
    reauth: async (password) => {
        const opaque = window.OpaqueClient;
        const pw = passwordNew(password);
        const request = await opaque.loginStart(pw);
        const startRes = await apiFetch('/auth/reauth/start', { method: 'POST', body: JSON.stringify({ credentialRequest: request }), quiet: true });
        let finishData;
        try { finishData = await opaque.loginFinish(pw, startRes.credentialResponse); }
        catch { throw new Error('WRONG_PASSWORD'); }   // a wrong password cannot open the OPAQUE envelope
        try {
            await apiFetch('/auth/reauth/finish', {
                method: 'POST',
                body: JSON.stringify({ stateToken: startRes.stateToken, credentialFinalization: finishData.finalization }),
                quiet: true,
            });
        } catch (e) {
            if (e?.data?.code === 'INVALID_CURRENT_PASSWORD') throw new Error('WRONG_PASSWORD');
            throw e;
        }
        return { exportKey: finishData.exportKey };
    },

    // Changing the password requires proof of the current one (OPAQUE login),
    // verified server-side. Passwords never leave the browser.
    // The wrapped private key is re-wrapped here for the NEW record (it needs the export key of the new record)
    // and sent in the SAME request as that record, so either both change or neither.
    changePassword: async ({ currentPassword, password }) => {
        const opaque = window.OpaqueClient;
        const registrationRequest = await opaque.registerStart(password);
        const current = passwordNew(currentPassword);
        const credentialRequest = await opaque.loginStart(current);
        const startRes = await apiFetch('/users/me/password/start', {
            method: 'POST',
            body: JSON.stringify({ credentialRequest, registrationRequest }),
        });
        let proof;
        try {
            proof = await opaque.loginFinish(current, startRes.credentialResponse);
        } catch {
            throw new Error(t('auth.current_password_wrong.error'));
        }
        const { upload: registrationUpload, exportKey: newExportKey } =
            await opaque.registerFinish(password, startRes.registrationResponse);

        const body = { stateToken: startRes.stateToken, credentialFinalization: proof.finalization, registrationUpload };
        const keys = window.BBNCrypto ? await apiFetch('/users/me/keys') : null;
        if (keys?.encryptedPrivateKey && keys.publicKey) {
            const account = window.Auth?.getMyId?.();
            if (!account) throw new Error(t('profile.password_failed.error'));
            try {
                body.encryptedPrivateKey = await window.BBNCrypto.rewrap({
                    encBlob: keys.encryptedPrivateKey,
                    oldPassword: currentPassword, oldExportKeyB64: proof.exportKey,
                    newPassword: password, newExportKeyB64: newExportKey, account,
                });
            } catch {
                // The server already accepted the proof of the current password; the stored key could not be opened with it.
                throw new Error(t('profile.password_incorrect.error'));
            }
            body.publicKey = keys.publicKey;
        }
        return apiFetch('/users/me/password/finish', { method: 'POST', body: JSON.stringify(body) });
    },

    // Verify identity. No retries (a session is single-use and the frames are large) and no debug logging.
    // `signal` cancels the request when the user closes the modal. The frames upload gets 30 s.
    verifySession: (signal) => apiFetch('/verify/session', { method: 'POST', quiet: true, signal }, 0),
    verifyFrames: (sessionId, frames, signal) => apiFetch('/verify/frames', { method: 'POST', body: JSON.stringify({ sessionId, frames }), quiet: true, timeoutMs: 30000, signal }, 0),
    // The one sealed headshot of the account. Only the sealed text travels; quiet, so it is never logged.
    putHeadshot: (sealed) => apiFetch('/verify/headshot', { method: 'PUT', body: JSON.stringify({ sealed }), quiet: true, timeoutMs: 30000 }, 0),
    // Verify later: the attestation of a passed check makes the account verified. Quiet (it carries a token), no retries.
    verifyAccount: (attestation) => apiFetch('/auth/verification', { method: 'POST', body: JSON.stringify({ attestation }), quiet: true }, 0),
    getHeadshot: () => apiFetch('/verify/headshot', { quiet: true }, 0),
    deleteHeadshot: () => apiFetch('/verify/headshot', { method: 'DELETE', quiet: true }, 0),

    getMe: () => apiFetch('/users/me'),
    updateMe: (fields) => apiFetch('/users/me', { method: 'PUT', body: JSON.stringify(fields) }),
    deleteMe: () => apiFetch('/users/me', { method: 'DELETE' }),
    getProfile: (userId) => apiFetch(`/users/${encodeURIComponent(userId)}/profile`),
    saveKeys: (publicKey, encryptedPrivateKey) => apiFetch('/users/me/keys', { method: 'PUT', body: JSON.stringify({ publicKey, encryptedPrivateKey }) }),
    session: () => apiFetch('/session'),
    authStatus: () => apiFetch('/auth/status'),
    logout: () => apiFetch('/auth/logout', { method: 'POST', body: '{}' }),
    getMyKeys: () => apiFetch('/users/me/keys'),
    getPreferences: () => apiFetch('/users/me/preferences'),
    updatePreferences: (prefs) => apiFetch('/users/me/preferences', { method: 'PUT', body: JSON.stringify(prefs) }),
    putLocation: (lat, lon, accuracy) => apiFetch('/location', { method: 'PUT', body: JSON.stringify({ lat, lon, accuracy: accuracy || 'gps' }) }),
    deleteLocation: () => apiFetch('/location', { method: 'DELETE' }),
    getNearby: (lat, lon) => apiFetch(`/location/nearby?lat=${lat}&lon=${lon}`),
    getNearbyRadius: (tier) => apiFetch(`/tiers/radius/nearby/${encodeURIComponent(tier)}`),
    getTierInfo: (tier) => apiFetch(`/tiers/${encodeURIComponent(tier)}/info`),
    searchUsers: ({ nickname, ageMin, ageMax, sex, online, accountType } = {}) => {
        const qs = new URLSearchParams();
        if (nickname) qs.set('nickname', nickname);
        if (ageMin != null) qs.set('ageMin', ageMin);
        if (ageMax != null) qs.set('ageMax', ageMax);
        if (sex != null) qs.set('sex', sex);
        if (online != null) qs.set('online', online ? 'yes' : 'no');
        if (accountType) qs.set('accountType', accountType);
        return apiFetch(`/users/search?${qs.toString()}`);
    },

    getConversations: () => apiFetch('/messages'),
    getConversation: (userId) => apiFetch(`/messages/${encodeURIComponent(userId)}`),
    sendMessage: (userId, text) => apiFetch(`/messages/${encodeURIComponent(userId)}`, { method: 'POST', body: JSON.stringify({ text }) }),
    deleteMessage: (id) => apiFetch(`/messages/${id}`, { method: 'DELETE' }),

    getFavourites: () => apiFetch('/favourites'),
    addFavourite: (userId) => apiFetch(`/favourites/${encodeURIComponent(userId)}`, { method: 'POST' }),
    removeFavourite: (userId) => apiFetch(`/favourites/${encodeURIComponent(userId)}`, { method: 'DELETE' }),
    isMutualFavourite: (userId) => apiFetch(`/favourites/is-mutual/${encodeURIComponent(userId)}`),

    blockUser: (userId, reason) => apiFetch(`/blocks/${encodeURIComponent(userId)}`, { method: 'POST', body: JSON.stringify({ reason }) }),
    unblockUser: (userId) => apiFetch(`/blocks/${encodeURIComponent(userId)}`, { method: 'DELETE' }),
    getBlocks: () => apiFetch('/blocks'),

    getNotifications: () => apiFetch('/notifications'),
    dismissNotification: (id) => apiFetch(`/notifications/${encodeURIComponent(id)}`, { method: 'DELETE' }),

    getMyVenues: () => apiFetch('/manager/venues'),
    createVenue: (fields) => apiFetch('/manager/venues', { method: 'POST', body: JSON.stringify(fields) }),
    updateVenue: (id, fields) => apiFetch(`/manager/venues/${encodeURIComponent(id)}`, { method: 'PUT', body: JSON.stringify(fields) }),
    deleteVenue: (id) => apiFetch(`/manager/venues/${encodeURIComponent(id)}`, { method: 'DELETE' }),

    // ── Admin ─────────────────────────────────────────────────
    adminGetConfig: () => apiFetch('/admin/config'),
    adminGetSettings: () => apiFetch('/admin/settings'),
    adminGetLocationConfig: () => apiFetch('/admin/location-config'),
    adminUpdateSetting: (key, value) => apiFetch(`/admin/settings/${encodeURIComponent(key)}`, { method: 'PUT', body: JSON.stringify({ value }) }),
    adminSearchUsers: ({ q, by, accountType } = {}) => {
        const qs = new URLSearchParams();
        if (q)           qs.set('q', q);
        if (by)          qs.set('by', by);
        if (accountType) qs.set('accountType', accountType);
        return apiFetch(`/admin/users?${qs.toString()}`);
    },
    adminListVenueManagers: () => {
        const qs = new URLSearchParams({ by: 'role', q: 'venue_manager' });
        return apiFetch(`/admin/users?${qs.toString()}`);
    },
    signOutEverywhere: () => apiFetch('/users/me/signout-all', { method: 'POST', body: '{}' }),
    adminSignOutUser: (userId) => apiFetch(`/admin/users/${encodeURIComponent(userId)}/signout`, { method: 'POST', body: '{}' }),
    adminSetApiAccess: (userId, apiAccess) => apiFetch(`/admin/users/${encodeURIComponent(userId)}/api-access`, { method: 'PATCH', body: JSON.stringify({ apiAccess: apiAccess === true }) }),
    adminPatchUser: (userId, changes) => apiFetch(`/admin/users/${encodeURIComponent(userId)}`, { method: 'PATCH', body: JSON.stringify(changes) }),
    adminReassignVenueManager: (venueId, newManagerId) => apiFetch(`/admin/venues/${encodeURIComponent(venueId)}/manager`, { method: 'PATCH', body: JSON.stringify({ managerId: newManagerId }) }),
    adminListTiers: () => apiFetch('/admin/tiers'),
    adminCreateTier: (payload) => apiFetch('/admin/tiers', { method: 'POST', body: JSON.stringify(payload) }),
    adminUpdateTier: (name, payload) => apiFetch(`/admin/tiers/${encodeURIComponent(name)}`, { method: 'PUT', body: JSON.stringify(payload) }),
    adminDeleteTier: (name) => apiFetch(`/admin/tiers/${encodeURIComponent(name)}`, { method: 'DELETE' }),
    adminListFeatures: () => apiFetch('/admin/features'),
    adminUpdateFeature: (name, payload) => apiFetch(`/admin/features/${encodeURIComponent(name)}`, { method: 'PUT', body: JSON.stringify(payload) }),
};

// Optional: global tier-gate modal handler
export function initApiGlobals() {
    document.addEventListener('bbn:tier-gate', () => {
        const el = document.getElementById('tierGateModal');
        if (el && window.bootstrap) bootstrap.Modal.getOrCreateInstance(el).show();
    });
}