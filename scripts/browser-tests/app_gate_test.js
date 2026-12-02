// The app's four states in the browser (real server binary + stub gateway): the admin-code field in the register form
// only while the app waits for its admin, a notice while it is closed, no notice when open, and a forced logout of a
// signed-in user as soon as the app answers APP_CLOSED.
const { chromium } = require('playwright');
const http = require('http'), crypto = require('crypto'), path = require('path');
const { spawn } = require('child_process');
const ROOT = path.resolve(__dirname, '../..');
const BIN = process.env.SERVER_BIN || '/tmp/claude-0/target-c/debug/server';
const GW = 9103, SRV = 8096;
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
function jwt(claims) {
  const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' }), p = b64({ iat: now, exp: now + 600, tv: 1, ...claims });
  return `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), KP.privateKey).toString('base64url')}`;
}
let mode = 'open'; // what the stub authority reports
const gw = http.createServer((q, r) => {
  q.resume(); q.on('end', () => {
    const send = (o, s = 200) => { r.writeHead(s, { 'content-type': 'application/json' }); r.end(JSON.stringify(o)); };
    const u = q.url.split('?')[0], closedBody = { error: 'The app is closed.', code: 'APP_CLOSED' };
    if (u === '/api/auth/status') return send({ mode });
    const bearer = (q.headers.authorization || '').replace('Bearer ', '');
    let role = null; try { role = JSON.parse(Buffer.from(bearer.split('.')[1], 'base64url').toString()).role; } catch { /* no token */ }
    const tokenOk = mode === 'open' || (mode === 'lockdown' && role === 'admin');
    if (u === '/api/auth/session') return tokenOk ? send({ sub: 'x' }) : send(closedBody, 401);
    if (u === '/api/auth/guest') return mode === 'open' ? send({ token: jwt({ sub: 'guest-1', role: 'guest', tier: 'guest', account_type: 'guest' }) }) : send(closedBody, 403);
    if (u === '/api/auth/login/finish') { const admin = q.headers['x-test-admin'] === '1'; return send({ token: jwt({ sub: '65f000000000000000000001', role: admin ? 'admin' : 'user', tier: 'regular', account_type: 'user' }), nickname: 'Biff', sex: 'm' }); }
    if (u === '/api/users/me') return tokenOk ? send({ nickname: 'Biff' }) : send(closedBody, 401);
    send({ ok: true });
  });
}).listen(GW);

(async () => {
  const srv = spawn(BIN, [], { env: { ...process.env, USER_TOKEN_PUBLIC_KEYS: `k1:${PUB}`, GATEWAY_URL: `http://127.0.0.1:${GW}`, GATEWAY_ALLOWED_HOST: '127.0.0.1', PORT: String(SRV), CSP_MODE: 'enforce',
    STATIC_DIR: `${ROOT}/ui`, TEMPLATES_DIR: `${ROOT}/services/server/templates`, I18N_DIR: `${ROOT}/i18n` }, stdio: 'ignore' });
  await new Promise(r => setTimeout(r, 2500));
  const base = `http://127.0.0.1:${SRV}`;
  const b = await chromium.launch(); let f = 0;
  const check = (n, ok, info = '') => { console.log((ok ? 'PASS ' : 'FAIL ') + n + (info ? '  ' + info : '')); if (!ok) f++; };
  try {
    // what each state offers: [mode, admin-code field, login offered, register offered, guest location, notice]
    for (const [m, field, login, register, geo, banner] of [['open', false, true, true, true, false], ['setup', true, false, true, false, true], ['closed', false, false, false, false, true], ['lockdown', false, true, false, false, true]]) {
      mode = m;
      const ctx = await b.newContext(); const p = await ctx.newPage();
      await p.addInitScript(() => {
        window.__geoCalls = 0;
        Object.defineProperty(navigator, 'geolocation', { value: { getCurrentPosition() { window.__geoCalls++; }, watchPosition() { window.__geoCalls++; return 1; }, clearWatch() {} }, configurable: true });
      });
      await p.goto(base + '/');
      await p.waitForFunction(() => window.Auth && document.getElementById('regAdminCodeGroup'), null, { timeout: 15000 });
      await p.waitForTimeout(1200);
      const st = await p.evaluate(() => {
        const visible = sel => [...document.querySelectorAll(sel)].some(el => !el.classList.contains('d-none') && el.offsetParent !== null);
        const tryOpen = id => { const el = document.getElementById(id); window.bootstrap.Modal.getOrCreateInstance(el).show(); return new Promise(r => setTimeout(() => { const shown = el.classList.contains('show'); window.bootstrap.Modal.getInstance(el)?.hide(); r(shown); }, 400)); };
        return Promise.all([tryOpen('loginModal'), tryOpen('registerModal')]).then(([loginOpens, registerOpens]) => ({
          field: !document.getElementById('regAdminCodeGroup').classList.contains('d-none'),
          banner: document.querySelector('.bbn-app-closed-banner')?.textContent || null,
          loginButton: visible('[data-bs-target="#loginModal"]'), registerButton: visible('[data-bs-target="#registerModal"]'),
          loginOpens, registerOpens, geoCalls: window.__geoCalls, status: document.getElementById('statusText')?.textContent || '',
        }));
      });
      check(`${m}: admin-code field ${field ? 'shown' : 'hidden'}`, st.field === field, JSON.stringify(st));
      check(`${m}: notice ${banner ? 'shown' : 'not shown'}`, banner ? !!st.banner && st.banner.length > 10 && (m !== 'closed' || !/administrator/.test(st.banner)) : st.banner === null, String(st.banner));
      check(`${m}: login ${login ? 'offered' : 'not offered'} (button ${st.loginButton}, modal opens ${st.loginOpens})`, st.loginButton === login && st.loginOpens === login);
      check(`${m}: register ${register ? 'offered' : 'not offered'} (button ${st.registerButton}, modal opens ${st.registerOpens})`, st.registerButton === register && st.registerOpens === register);
      check(`${m}: location ${geo ? 'starts' : 'does not start'} (geolocation calls ${st.geoCalls}, status "${st.status}")`, geo ? st.geoCalls > 0 : (st.geoCalls === 0 && st.status !== 'locating…'));
      await ctx.close();
    }
    // a signed-in admin in lockdown: the admin notice, and the closed notice never flashes while the page loads
    mode = 'lockdown';
    {
      const ctx = await b.newContext(); const p = await ctx.newPage();
      await p.goto(base + '/');
      await p.waitForTimeout(800);
      await p.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn', 'X-Test-Admin': '1' }, body: '{}' }));
      await p.addInitScript(() => {
        window.__banners = [];
        new MutationObserver(() => { const el = document.querySelector('.bbn-app-closed-banner'); if (el && !window.__banners.includes(el.textContent)) window.__banners.push(el.textContent); }).observe(document, { childList: true, subtree: true });
      });
      await p.goto(base + '/');
      await p.waitForFunction(() => window.Auth?.isRegistered?.(), null, { timeout: 15000 });
      await p.waitForTimeout(800);
      const seen = await p.evaluate(() => window.__banners);
      check('admin in lockdown sees only the admin notice (no flash of the closed notice)', seen.length === 1 && /ADMIN_SETUP_CODE/.test(seen[0]), JSON.stringify(seen));
      await ctx.close();
    }
    // forced logout
    mode = 'open';
    const ctx = await b.newContext(); const p = await ctx.newPage();
    await p.goto(base + '/');
    await p.waitForFunction(() => window.Auth?.hasSession?.(), null, { timeout: 15000 });
    await p.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
    await p.goto(base + '/');
    await p.waitForFunction(() => window.Auth?.isRegistered?.(), null, { timeout: 15000 });
    mode = 'closed';
    const gone = await p.evaluate(async () => { try { await window.Api.getMe(); } catch { /* expected */ } await new Promise(r => setTimeout(r, 800)); return window.Auth.isRegistered(); });
    check('a signed-in user is logged out at once when the app answers APP_CLOSED', gone === false);
    const cookie = (await ctx.cookies()).find(c => c.name === 'bbn_tok');
    check('and the session cookie is gone', !cookie || !cookie.value, cookie ? 'cookie still there' : '');
  } catch (e) { console.error('HARNESS ERROR', e); f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED');
  await b.close(); srv.kill(); gw.close(); process.exit(f ? 1 : 0);
})();
