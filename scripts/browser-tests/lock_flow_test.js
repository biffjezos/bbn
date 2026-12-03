// The three states on the page: locking tells the server; unlocking is a password re-authentication on the existing
// session (no email, no "sign in again" dead end); a server that says SESSION_LOCKED opens the password dialog.
// Real api.js and lock.js in Chromium with a stubbed fetch, OPAQUE client, crypto worker and Bootstrap modal.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8774);

(async () => {
  const b = await chromium.launch(); const page = await (await b.newContext()).newPage();
  page.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await page.goto('http://127.0.0.1:8774/scripts/keys-client/VERSION');
  const res = await page.evaluate(async () => {
    const out = []; const ok = (n, c, x = '') => out.push({ n, c: !!c, x: String(x).slice(0, 200) });
    const calls = [];
    const originalFetch = window.fetch.bind(window);
    let serverMode = 'ok';   // what /auth/reauth/finish answers
    window.fetch = async (url, o = {}) => {
      const body = o.body ? JSON.parse(o.body) : null;
      if (String(url).startsWith('/i18n/')) return new Response('{}', { status: 404 });
      calls.push({ url, body });
      const json = (status, data) => new Response(JSON.stringify(data), { status, headers: { 'content-type': 'application/json' } });
      if (url === '/api/auth/reauth/start') return json(200, { credentialResponse: 'CRED-RESP', stateToken: 'STATE-1' });
      if (url === '/api/auth/reauth/finish') return serverMode === 'ok' ? json(200, { ok: true }) : json(403, { error: 'x', code: 'INVALID_CURRENT_PASSWORD' });
      if (url === '/api/auth/lock') return json(200, { locked: true });
      if (url === '/api/locked-thing') return json(403, { error: 'locked', code: 'SESSION_LOCKED' });
      return json(404, {});
    };
    let clientProof = 'ok';
    window.OpaqueClient = {
      loginStart: async (pw) => { calls.push({ op: 'loginStart', pw }); return 'CRED-REQ'; },
      loginFinish: async (pw, resp) => { calls.push({ op: 'loginFinish', resp }); if (clientProof !== 'ok') throw 'Incorrect password.'; return { finalization: 'FINAL', exportKey: 'EXPORT-KEY-B64' }; },
    };
    const { Api } = await import('/scripts/lib/api.js');
    const urls = () => calls.filter(c => c.url).map(c => c.url);

    // ── Api.reauth ──
    const r = await Api.reauth('correct horse');
    ok('reauth returns the export key for the crypto worker', r.exportKey === 'EXPORT-KEY-B64', JSON.stringify(r));
    ok('reauth order: client request, start, client proof, finish', calls.map(c => c.url || c.op).join(',') === 'loginStart,/api/auth/reauth/start,loginFinish,/api/auth/reauth/finish', calls.map(c => c.url || c.op).join(','));
    const startBody = calls.find(c => c.url === '/api/auth/reauth/start').body, finBody = calls.find(c => c.url === '/api/auth/reauth/finish').body;
    ok('start sends only the credential request (no email, no password)', JSON.stringify(startBody) === JSON.stringify({ credentialRequest: 'CRED-REQ' }), JSON.stringify(startBody));
    ok('finish sends only the state token and the finalization', JSON.stringify(finBody) === JSON.stringify({ stateToken: 'STATE-1', credentialFinalization: 'FINAL' }), JSON.stringify(finBody));
    ok('nothing sent to the server contains the password', !JSON.stringify(calls.filter(c => c.url)).includes('correct horse'));

    calls.length = 0; clientProof = 'bad';
    let e1 = null; try { await Api.reauth('wrong'); } catch (e) { e1 = e; }
    ok('a wrong password (client proof fails) is WRONG_PASSWORD and finish is never called', e1?.message === 'WRONG_PASSWORD' && !urls().includes('/api/auth/reauth/finish'), e1?.message + ' ' + urls());
    calls.length = 0; clientProof = 'ok'; serverMode = 'refuse';
    let e2 = null; try { await Api.reauth('wrong'); } catch (e) { e2 = e; }
    ok('the server refusing the proof is WRONG_PASSWORD too', e2?.message === 'WRONG_PASSWORD', e2?.message);
    serverMode = 'ok';

    // ── SESSION_LOCKED and lock ──
    let locked = 0; document.addEventListener('bbn:session-locked', () => locked++);
    let e3 = null; try { await (await import('/scripts/lib/api.js')).Api.getMyKeys.constructor && fetch('/api/locked-thing').then(x => x.status); } catch (e) { e3 = e; }
    // go through apiFetch: any Api call that hits a 403 SESSION_LOCKED; use a private path via Api.getMyKeys with the stub
    const realFetch = window.fetch;
    window.fetch = async (url, o) => url === '/api/users/me/keys' ? new Response(JSON.stringify({ error: 'locked', code: 'SESSION_LOCKED' }), { status: 403, headers: { 'content-type': 'application/json' } }) : realFetch(url, o);
    let e4 = null; try { await Api.getMyKeys(); } catch (e) { e4 = e; }
    window.fetch = realFetch;
    ok('a 403 SESSION_LOCKED fires bbn:session-locked and still throws', locked === 1 && e4?.status === 403, `locked=${locked} status=${e4?.status}`);
    calls.length = 0;
    await Api.lock();
    ok('Api.lock POSTs /api/auth/lock', urls().join() === '/api/auth/lock');

    // ── lock.js ──
    document.body.innerHTML = '<div id="lockModal"></div><input id="lockPassword"><button id="lockUnlockBtn"></button><button id="lockLogoutBtn"></button><div id="lockError" class="d-none"></div>';
    const shown = []; window.bootstrap = { Modal: class { constructor() {} show() { shown.push('show'); } hide() { shown.push('hide'); } } };
    const order = [];
    window.Auth = { isRegistered: () => true, getMyId: () => 'ACCT-1', logout: () => order.push('logout'), onLogin: null, onLogout: null };
    let unlockedNow = false;
    window.BBNCrypto = {
      isUnlocked: () => unlockedNow, lock: () => order.push('crypto.lock'), keepUnlocked: () => {},
      setSession: async (k, a) => { order.push(`setSession(${k},${a})`); },
      unlock: async (blob, pw, pub) => { order.push(`unlock(${blob},${pub})`); unlockedNow = true; return { ok: true }; },
    };
    let reauthResult = { exportKey: 'EXPORT-2' };
    window.Api = {
      lock: async () => { order.push('api.lock'); return {}; },
      reauth: async (pw) => { order.push('api.reauth'); if (reauthResult instanceof Error) throw reauthResult; return reauthResult; },
      getMyKeys: async () => { order.push('getMyKeys'); return { encryptedPrivateKey: 'BLOB', publicKey: 'PUB' }; },
      saveKeys: async () => {},
    };
    const L = await import('/scripts/lib/lock.js');
    L.initUnlockButton();
    const S = await import('/scripts/lib/session-state.js');
    const stateEvents = []; window.addEventListener('bbn:session-state', e => stateEvents.push(e.detail.state));
    ok('the session state starts as in (signed in, not locked)', S.getSessionState() === 'in');
    L.lock();
    ok('lock(): the one owner says locked, with exactly one event', S.getSessionState() === 'locked' && stateEvents.join() === 'locked', stateEvents.join());
    ok('lock(): the key is dropped here AND the server is told', order.includes('crypto.lock') && order.includes('api.lock'), order.join());
    ok('lock(): the password dialog is shown', shown.includes('show'));
    order.length = 0;
    document.getElementById('lockPassword').value = 'pw-1';
    document.getElementById('lockUnlockBtn').click();
    await new Promise(r => setTimeout(r, 300));
    ok('unlock = reauth, then the fresh login secret to the worker, then the key blob, then unlock', order.join() === 'api.reauth,setSession(EXPORT-2,ACCT-1),getMyKeys,unlock(BLOB,PUB)', order.join());
    ok('after unlock the state is in again (one more event)', S.getSessionState() === 'in' && stateEvents.join() === 'locked,in', stateEvents.join());
    ok('after unlock the dialog is hidden and the password field is cleared', shown.includes('hide') && document.getElementById('lockPassword').value === '');

    // wrong password: no worker call, a clear message, nothing else
    L.lock(); order.length = 0; unlockedNow = false;
    reauthResult = new Error('WRONG_PASSWORD');
    document.getElementById('lockPassword').value = 'nope';
    document.getElementById('lockUnlockBtn').click();
    await new Promise(r => setTimeout(r, 300));
    ok('wrong password: the worker is never touched', !order.some(x => x.startsWith('setSession') || x.startsWith('unlock')), order.join());
    const err = document.getElementById('lockError');
    ok('wrong password: the error is shown (the password-wrong text, not "sign in again")', !err.classList.contains('d-none') && err.textContent === 'lock.password_wrong.error', err.textContent);
    ok('the dialog stays open and the account is not logged out', !order.includes('logout'));

    // only the KEY is closed (after a login): asking for the password is not a locked session
    L.unlock(); stateEvents.length = 0; unlockedNow = false; shown.length = 0;   // (the case above ended locked)
    ok('requireUnlocked() with a closed key asks for the password', L.requireUnlocked('camera') === false && shown.includes('show'));
    ok('...and the session stays in: no state change, no event', S.getSessionState() === 'in' && stateEvents.length === 0, stateEvents.join());
    window.Auth.isRegistered = () => false;
    ok('nobody signed in is out, whatever was locked before', S.getSessionState() === 'out');
    window.Auth.isRegistered = () => true;
    shown.length = 0; L.unlock();   // reset for the next case

    // the server says SESSION_LOCKED (locked in another tab): the dialog opens
    document.getElementById('lockError').classList.add('d-none');
    const before = shown.length; L.unlock();   // pretend an earlier unlock reset the module state
    shown.length = 0;
    document.dispatchEvent(new CustomEvent('bbn:session-locked'));
    ok('bbn:session-locked opens the password dialog', shown.includes('show'), shown.join());
    const src = await (await originalFetch('/scripts/lib/lock.js')).text();
    ok('lock.js has no path that tells the person to sign in again except a missing account', (src.match(/lock\.needs_login\.error/g) || []).length === 1, String((src.match(/lock\.needs_login\.error/g) || []).length));
    return out;
  });
  let fail = 0;
  for (const r of res) { console.log(r.c ? 'PASS' : 'FAIL', r.n, r.c ? '' : '— ' + r.x); if (!r.c) fail++; }
  await b.close(); srv.close();
  process.exit(fail ? 1 : 0);
})();
