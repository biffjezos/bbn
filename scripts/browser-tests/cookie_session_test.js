// Step 10: the login token exists only in an HttpOnly cookie. Real server binary + a stub gateway.
// Needs: SERVER_BIN (default /tmp/claude-0/target-c/debug/server, built with `cargo build -p server`).
const { chromium } = require('playwright');
const http = require('http'), crypto = require('crypto'), path = require('path');
const { spawn } = require('child_process');
const ROOT = path.resolve(__dirname, '../..');
const BIN = process.env.SERVER_BIN || '/tmp/claude-0/target-c/debug/server';
const GW = 9101, SRV = 8098;
// a fresh Ed25519 pair per run: the server gets the public key, the stub gateway signs with the private one
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
function jwt(claims) {
  const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' }), p = b64({ iat: now, exp: now + 600, tv: 1, ch: 'web', ...claims });
  return `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), KP.privateKey).toString('base64url')}`;
}
const seen = []; // what the gateway received
let revoked = false; // the stub authority says 'token revoked' while true
const gw = http.createServer((q, r) => {
  let body = ''; q.on('data', d => body += d); q.on('end', () => {
    seen.push({ url: q.url, method: q.method, authorization: q.headers.authorization || null, cookie: q.headers.cookie || null });
    const send = (o, s = 200) => { r.writeHead(s, { 'content-type': 'application/json' }); r.end(JSON.stringify(o)); };
    if (q.url === '/api/auth/session') return revoked ? send({ error: 'Token revoked.', code: 'TOKEN_REVOKED' }, 401) : send({ sub: 'x' });
    if (q.url === '/api/auth/guest') return send({ token: jwt({ sub: 'guest-1', role: 'guest', tier: 'guest', account_type: 'guest' }), expiresIn: 900000 });
    if (q.url === '/api/auth/login/finish') { const role = q.headers['x-test-role'] || 'admin', ch = q.headers['x-test-channel'] || 'web'; return send({ token: jwt({ sub: '65f000000000000000000001', role, ch, tier: 'regular', account_type: 'user' }), nickname: 'Biff', sex: 'm', tier: 'regular', role, accountType: 'user' }); }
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
    const ctx = await b.newContext(); const p = await ctx.newPage();
    await p.goto(base + '/');
    await p.waitForFunction(() => window.Auth?.hasSession?.(), null, { timeout: 15000 });
    const guestCookie = (await ctx.cookies()).find(c => c.name === 'bbn_tok');
    check('guest cookie is HttpOnly, Secure, SameSite=Strict', guestCookie && guestCookie.httpOnly && guestCookie.secure && guestCookie.sameSite === 'Strict', JSON.stringify({ h: guestCookie?.httpOnly, s: guestCookie?.secure, ss: guestCookie?.sameSite }));
    // login answer: token out of the body, in the cookie
    const login = await p.evaluate(async () => {
      const r = await fetch('/api/auth/login/finish', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Requested-With': 'bbn' }, body: '{}' });
      return { status: r.status, body: await r.json() };
    });
    check('login answer has no token, has userId', login.status === 200 && !('token' in login.body) && login.body.userId === '65f000000000000000000001', JSON.stringify(login.body));
    const sess = await p.evaluate(() => fetch('/api/session').then(r => r.json()));
    check('/api/session gives the claims (admin)', sess.authenticated && sess.role === 'admin' && sess.userId === '65f000000000000000000001' && !('token' in sess), JSON.stringify(sess));
    check('/api/session says what the role means (registered, admin), the page lists no roles', sess.registered === true && sess.admin === true && sess.venueManager === false, JSON.stringify(sess));
    const reg = await p.evaluate(async () => { await window.Auth.init(); return { reg: window.Auth.isRegistered(), role: window.Auth.getRole(), id: window.Auth.getMyId(), tier: window.Auth.getTier() }; });
    check('Auth.init after a reload takes the session from the cookie', reg.reg && reg.role === 'admin' && reg.id === '65f000000000000000000001' && reg.tier === 'regular', JSON.stringify(reg));
    // nothing readable by script
    const leak = await p.evaluate(() => {
      const all = document.cookie + JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage });
      return /eyJ[A-Za-z0-9_-]{10,}\./.test(all) || document.cookie.includes('bbn_tok');
    });
    check('no token in document.cookie, localStorage or sessionStorage', !leak);
    // API call: cookie becomes bearer at the gateway, cookie header not forwarded
    seen.length = 0;
    await p.evaluate(() => fetch('/api/users/me', { headers: { 'X-Requested-With': 'bbn' } }));
    const me = seen.find(s => s.url === '/api/users/me');
    check('gateway gets Authorization: Bearer from the cookie, no Cookie header', me?.authorization?.startsWith('Bearer eyJ') && me.cookie === null, JSON.stringify({ a: !!me?.authorization, c: me?.cookie }));
    // CSRF
    const noHdr = await p.evaluate(() => fetch('/api/users/me', { method: 'PUT', body: '{}' }).then(r => r.status));
    check('change without X-Requested-With is refused (403)', noHdr === 403, String(noHdr));
    const cookieHdr = (await ctx.cookies()).map(c => `${c.name}=${c.value}`).join('; ');
    const foreign = await fetch(base + '/api/users/me', { method: 'PUT', headers: { 'X-Requested-With': 'bbn', Origin: 'https://evil.example', Cookie: cookieHdr, 'Content-Type': 'application/json' }, body: '{}' });
    check('change with a foreign Origin is refused (403)', foreign.status === 403, String(foreign.status));
    const crossSite = await fetch(base + '/api/users/me', { method: 'PUT', headers: { 'X-Requested-With': 'bbn', 'Sec-Fetch-Site': 'cross-site', Cookie: cookieHdr, 'Content-Type': 'application/json' }, body: '{}' });
    check('change with Sec-Fetch-Site: cross-site is refused (403)', crossSite.status === 403, String(crossSite.status));
    const wsStatus = await new Promise(res => {
      const rq = http.request({ host: '127.0.0.1', port: SRV, path: '/ws/messages', headers: { Origin: 'https://evil.example', Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13', 'Sec-WebSocket-Key': 'dGhlIHNhbXBsZSBub25jZQ==', Cookie: cookieHdr } }, r => res(r.statusCode));
      rq.on('upgrade', () => res(101)); rq.on('error', () => res(-1)); rq.end();
    });
    check('WebSocket handshake from a foreign Origin is refused (403)', wsStatus === 403, String(wsStatus));
    // a token the authority has revoked (sign-out everywhere, logout elsewhere) reads as signed out and loses its cookie
    await p.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
    revoked = true;
    const rv = await p.evaluate(() => fetch('/api/session').then(r => r.json()));
    revoked = false;
    check('a revoked token reads as not authenticated and its cookie is removed', rv.authenticated === false && !(await ctx.cookies()).find(c => c.name === 'bbn_tok'), JSON.stringify(rv));
    await p.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
    // Auth.logout: cookie cleared by the server, then a fresh guest session
    await p.evaluate(async () => { await window.Auth.logout(); });
    const g = await p.evaluate(() => fetch('/api/session').then(r => r.json()));
    check('Auth.logout ends in a guest session', g.authenticated && g.role === 'guest', JSON.stringify(g));
    // only a script (api channel) session gets its token in the login answer, and then no cookie; the website channel never does
    const loginRaw = channel => fetch(base + '/api/auth/login/finish', { method: 'POST', headers: { 'content-type': 'application/json', 'X-Requested-With': 'bbn', 'Sec-Fetch-Site': 'same-origin', 'X-Test-Role': 'user', 'X-Test-Channel': channel }, body: '{}' });
    const lr1 = await loginRaw('api'), lb1 = await lr1.json(), lr2 = await loginRaw('web'), lb2 = await lr2.json();
    check('an api-channel login gets its token in the answer and no cookie', typeof lb1.token === 'string' && lb1.token.length > 40 && !!lb1.userId && !lr1.headers.get('set-cookie'));
    check('a website-channel login does not get it (cookie only)', lb2.token === undefined && !!lb2.userId && /bbn_tok=/.test(lr2.headers.get('set-cookie') || ''));
    // the API is closed: only /api/health is open; scripts need an api-channel bearer token; everything else must come from the site
    const raw = (p_, headers = {}, method = 'GET') => fetch(base + p_, { method, headers: { 'content-type': 'application/json', ...headers } });
    const same = { 'Sec-Fetch-Site': 'same-origin' };
    check('/api/health is open to everybody', (await raw('/api/health')).status === 200);
    const noEvidence = await raw('/api/config/client');
    check('a script without browser headers is refused (WEBSITE_ONLY)', noEvidence.status === 403 && (await noEvidence.json()).code === 'WEBSITE_ONLY');
    check('the website\'s own request (same-origin) passes', (await raw('/api/config/client', same)).status === 200);
    check('a cross-site request is refused', (await raw('/api/config/client', { 'Sec-Fetch-Site': 'cross-site' })).status === 403);
    const ordinary = jwt({ sub: '65f000000000000000000001', role: 'user', tier: 'unrestricted', account_type: 'user' });
    const admin = jwt({ sub: '65f000000000000000000003', role: 'admin', tier: 'regular', account_type: 'user' });
    const apiUser = jwt({ sub: '65f000000000000000000002', role: 'user', ch: 'api', tier: 'regular', account_type: 'user' });
    const apiUserGuestTier = jwt({ sub: '65f000000000000000000004', role: 'user', ch: 'api', tier: 'guest', account_type: 'user' });
    const asBearer = t => raw('/api/users/me', { Authorization: `Bearer ${t}` });
    const r1 = await asBearer(ordinary);
    check('a website-channel token as a bearer is refused (API_ACCESS_REQUIRED)', r1.status === 403 && (await r1.json()).code === 'API_ACCESS_REQUIRED');
    check('an admin\'s website token as a bearer is refused too', (await asBearer(admin)).status === 403);
    check('an api-channel token stays allowed at any tier (even guest tier)', (await asBearer(apiUserGuestTier)).status === 200);
    check('a garbage bearer token is refused', (await asBearer('garbage')).status === 403);
    check('an api-channel bearer token passes without browser headers', (await asBearer(apiUser)).status === 200);
    check('an api-channel token may also call a closed entry point', (await raw('/api/config/client', { Authorization: `Bearer ${apiUser}` })).status === 200);
    // an admin's script session never reaches the admin API; odd paths are not trusted; a script token in a cookie is refused
    const adminApi = jwt({ sub: '65f000000000000000000003', role: 'admin', ch: 'api', tier: 'regular', account_type: 'user' });
    const asAdminBearer = path => raw(path, { Authorization: `Bearer ${adminApi}` });
    const ar = await asAdminBearer('/api/admin/users');
    check('an admin\'s api session is refused on /api/admin (ADMIN_WEB_ONLY)', ar.status === 403 && (await ar.json()).code === 'ADMIN_WEB_ONLY');
    check('same with another letter case', (await asAdminBearer('/api/ADMIN/users')).status === 403);
    check('an escaped path is refused for a bearer', (await asAdminBearer('/api/%61dmin/users')).status === 403);
    check('a dot-dot path is refused for a bearer', (await asAdminBearer('/api/users/../admin/users')).status === 403);
    check('an admin\'s api session may use the other routes', (await asAdminBearer('/api/users/me')).status === 200);
    const ck = await raw('/api/users/me', { ...same, 'X-Requested-With': 'bbn', Cookie: `bbn_tok=${apiUser}` });
    check('a script token in the cookie is refused', ck.status === 403 && (await ck.json()).code === 'API_ACCESS_REQUIRED');
    // logout clears the cookie
    const out = await p.evaluate(() => fetch('/api/auth/logout', { method: 'POST', headers: { 'X-Requested-With': 'bbn' } }).then(r => r.status));
    const after = (await ctx.cookies()).find(c => c.name === 'bbn_tok');
    check('logout removes the cookie', out === 200 && !after, `status ${out}`);
    const s2 = await p.evaluate(() => fetch('/api/session').then(r => r.json()));
    check('/api/session after logout: not authenticated', s2.authenticated === false);
  } catch (e) { console.error('HARNESS ERROR', e); f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED');
  await b.close(); srv.kill(); gw.close(); process.exit(f ? 1 : 0);
})();
