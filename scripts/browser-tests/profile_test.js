// Own profile and other users' profiles render (no endless spinner) and the loading spinner is horizontally centred
// on a laptop and on a phone. Real server binary + stub gateway (like cookie_session_test.js).
const { chromium } = require('playwright');
const http = require('http'), crypto = require('crypto'), path = require('path');
const { spawn } = require('child_process');
const ROOT = path.resolve(__dirname, '../..');
const BIN = process.env.SERVER_BIN || '/tmp/claude-0/target-c/debug/server';
const GW = 9102, SRV = 8097;
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
function jwt(claims) {
  const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' }), p = b64({ iat: now, exp: now + 600, tv: 1, ...claims });
  return `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), KP.privateKey).toString('base64url')}`;
}
let hang = false; // API answers for profile data never come while true
const gw = http.createServer((q, r) => {
  q.resume(); q.on('end', () => {
    const send = (o, s = 200) => { r.writeHead(s, { 'content-type': 'application/json' }); r.end(JSON.stringify(o)); };
    const u = q.url.split('?')[0];
    if (u === '/api/auth/session') return send({ sub: 'x' });
    if (u === '/api/auth/guest') return send({ token: jwt({ sub: 'guest-1', role: 'guest', tier: 'guest', account_type: 'guest' }) });
    if (u === '/api/auth/login/finish') return send({ token: jwt({ sub: '65f000000000000000000001', role: 'user', tier: 'regular', account_type: 'user' }), nickname: 'Biff', sex: 'm' });
    if (['/api/users/me', '/api/tiers/regular/info'].includes(u) || u.endsWith('/profile')) { if (hang) return; }
    if (u === '/api/users/me') return send({ nickname: 'Biff', sex: 'm', age: 30, accountType: 'user', language: 'en' });
    if (u === '/api/tiers/regular/info') return send({ label: 'Regular', cls: 'primary', nearby_radius: 1000 });
    if (u.endsWith('/profile')) return send({ nickname: 'Bob', sex: 'f', age: 28, accountType: 'user', blockedByViewer: false });
    if (u === '/api/favourites') return send({ favourites: [] });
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
    for (const [label, vp] of [['laptop 1366x768', { width: 1366, height: 768 }], ['phone 390x844', { width: 390, height: 844 }]]) {
      const ctx = await b.newContext({ viewport: vp }); const p = await ctx.newPage();
      const errors = []; p.on('pageerror', e => errors.push(String(e).slice(0, 120)));
      hang = false;
      await p.goto(base + '/');
      await p.waitForFunction(() => window.Auth?.hasSession?.(), null, { timeout: 15000 });
      await p.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
      // renders
      await p.goto(base + '/profile/');
      await p.waitForSelector('#editNickname', { timeout: 8000 }).then(() => check(`${label}: own profile renders`, errors.length === 0, errors.join('|')), () => check(`${label}: own profile renders`, false, 'spinner never replaced; ' + errors.join('|')));
      await p.goto(base + '/profile/view/?uid=65f0000000000000000000a2&name=Bob');
      await p.waitForFunction(() => document.querySelector('#pubProfilePage') && !document.querySelector('#pubProfilePage [role=status]'), null, { timeout: 8000 })
        .then(() => check(`${label}: other user's profile renders`, true), () => check(`${label}: other user's profile renders`, false, errors.join('|')));
      // spinner centring while the API hangs
      hang = true;
      for (const [name, url, sel] of [['own profile', '/profile/', '#profileFormWrap [role=status]'], ["other user's profile", '/profile/view/?uid=65f0000000000000000000a2&name=Bob', '#pubProfilePage [role=status]']]) {
        await p.goto(base + url);
        await p.waitForSelector(sel, { timeout: 8000 });
        const off = await p.evaluate(s => { const r = document.querySelector(s).getBoundingClientRect(); return Math.abs((r.left + r.width / 2) - document.documentElement.clientWidth / 2); }, sel);
        check(`${label}: ${name} spinner is horizontally centred`, off <= 2, `off by ${off.toFixed(0)} px`);
      }
      await ctx.close();
    }
  } catch (e) { console.error('HARNESS ERROR', e); f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED');
  await b.close(); srv.kill(); gw.close(); process.exit(f ? 1 : 0);
})();
