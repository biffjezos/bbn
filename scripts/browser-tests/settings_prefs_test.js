// The settings page saves map zoom and favourite pins on the account, and shows the account's values.
// Real server binary + a stub gateway. Needs: SERVER_BIN (default /tmp/claude-0/target-c/debug/server).
const { chromium } = require('playwright');
const http = require('http'), crypto = require('crypto'), path = require('path');
const { spawn } = require('child_process');
const ROOT = path.resolve(__dirname, '../..');
const BIN = process.env.SERVER_BIN || '/tmp/claude-0/target-c/debug/server';
const GW = 9111, SRV = 8097;
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' });
const p = b64({ iat: now, exp: now + 600, tv: 1, ch: 'web', sub: '65f000000000000000000001', role: 'user', tier: 'regular', account_type: 'user' });
const TOKEN = `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), KP.privateKey).toString('base64url')}`;
let stored = { mapZoom: 12, showFavPins: false }, broken = false; const puts = [];
const gw = http.createServer((q, r) => {
  let body = ''; q.on('data', d => body += d); q.on('end', () => {
    const send = (o, s = 200) => { r.writeHead(s, { 'content-type': 'application/json' }); r.end(JSON.stringify(o)); };
    if (q.url === '/api/auth/session') return send({ sub: 'x' });
    if (q.url === '/api/users/me/preferences') {
      if (q.method === 'PUT') {
        if (broken) return send({ error: 'Internal error.' }, 500);
        puts.push(JSON.parse(body)); stored = { ...stored, ...JSON.parse(body) }; return send({ ok: true });
      }
      return send(stored);
    }
    send({});
  });
}).listen(GW);

(async () => {
  const srv = spawn(BIN, [], { env: { ...process.env, USER_TOKEN_PUBLIC_KEYS: `k1:${PUB}`, GATEWAY_URL: `http://127.0.0.1:${GW}`, GATEWAY_ALLOWED_HOST: '127.0.0.1', PORT: String(SRV), CSP_MODE: 'enforce',
    STATIC_DIR: `${ROOT}/ui`, TEMPLATES_DIR: `${ROOT}/services/server/templates`, I18N_DIR: `${ROOT}/i18n` }, stdio: 'ignore' });
  await new Promise(r => setTimeout(r, 2500));
  const base = `http://127.0.0.1:${SRV}`;
  const b = await chromium.launch(); let f = 0;
  const check = (n, ok, info = '') => { console.log((ok ? 'PASS ' : 'FAIL ') + n + (info ? '  ' + info : '')); if (!ok) f++; };
  const open = async () => {
    const ctx = await b.newContext();
    await ctx.addCookies([{ name: 'bbn_tok', value: TOKEN, domain: '127.0.0.1', path: '/', httpOnly: true, secure: true, sameSite: 'Strict' }]);
    const page = await ctx.newPage();
    await page.goto(base + '/settings/');
    await page.locator('#prefSaveBtn:not([disabled])').waitFor({ timeout: 15000 });
    return page;
  };
  const values = page => page.evaluate(() => ({ zoom: document.getElementById('prefMapZoom').value, pins: document.getElementById('prefFavPins').checked, cached: localStorage.getItem('bbn_pref_map_zoom') }));
  try {
    let page = await open(), v = await values(page);
    check('the account values are shown (fresh browser)', v.zoom === '12' && v.pins === false, JSON.stringify(v));
    await page.fill('#prefMapZoom', '14'); await page.check('#prefFavPins'); await page.click('#prefSaveBtn');
    await page.locator('#prefSaveBtn:not([disabled])').waitFor();
    check('Save sends both values to the account', puts.length === 1 && puts[0].mapZoom === 14 && puts[0].showFavPins === true, JSON.stringify(puts));
    await page.reload(); await page.locator('#prefSaveBtn:not([disabled])').waitFor(); v = await values(page);
    check('the value survives a reload', v.zoom === '14' && v.pins === true && v.cached === '14', JSON.stringify(v));
    broken = true;
    await page.fill('#prefMapZoom', '9'); await page.click('#prefSaveBtn');
    await page.locator('#prefSaveBtn:not([disabled])').waitFor(); v = await values(page);
    const status = await page.textContent('#prefStatus');
    check('a failed save says so and keeps the old cached value', v.cached === '14' && !!status.trim(), JSON.stringify({ ...v, status }));
  } catch (e) { check('no exception', false, e.message); }
  await b.close(); srv.kill(); gw.close();
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); process.exit(f ? 1 : 0);
})();
