// Retry-After on 429: apiFetch exposes it (clamped 1..120), the guest retry waits that long (max 10 s, default 2 s),
// and the rate-limit banner shows the seconds.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const u = q.url.split('?')[0];
  if (u.startsWith('/i18n/')) { r.writeHead(200, { 'content-type': 'application/json' }); return r.end('{}'); }
  const f = path.join(ROOT, decodeURIComponent(u));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8771);

async function guestRun(b, header) {
  const ctx = await b.newContext(); const times = [];
  await ctx.route('**/api/auth/guest', r => {
    times.push(Date.now());
    if (times.length === 1) return r.fulfill({ status: 429, contentType: 'application/json', headers: header === null ? {} : { 'Retry-After': header }, body: JSON.stringify({ error: 'Too many requests.', code: 'RATE_LIMITED' }) });
    return r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ token: 'a.b.c' }) });
  });
  const p = await ctx.newPage();
  await p.goto('http://127.0.0.1:8771/scripts/keys-client/VERSION');
  const err = await p.evaluate(async () => {
    const { default: Auth } = await import('/scripts/lib/auth.js').then(m => ({ default: m.Auth || m.default }));
    window.Auth = Auth; Auth.onGuestReady = () => {}; Auth.onGuestExpired = () => {};
    await Auth.initGuest();
  }).then(() => null, e => String(e));
  await ctx.close();
  return { gap: times.length > 1 ? times[1] - times[0] : null, calls: times.length, err };
}
(async () => {
  const b = await chromium.launch(); let f = 0;
  const check = (name, ok, info) => { console.log((ok ? 'PASS ' : 'FAIL ') + name + '  ' + info); if (!ok) f++; };
  // apiFetch: header → err.retryAfter, clamped; absent → null
  const ctx = await b.newContext(); const p = await ctx.newPage();
  await p.goto('http://127.0.0.1:8771/scripts/keys-client/VERSION');
  const got = await p.evaluate(async () => {
    const { retryAfterSeconds } = await import('/scripts/lib/api.js');
    return ['3', '0', '9999', 'abc', null, '1'].map(retryAfterSeconds);
  });
  check('retryAfterSeconds parse and clamp', JSON.stringify(got) === JSON.stringify([3, 1, 120, null, null, 1]), JSON.stringify(got));
  await ctx.close();
  let r = await guestRun(b, '3');
  check('guest retry waits ~3 s for Retry-After: 3', r.calls === 2 && r.gap >= 2900 && r.gap < 4500, JSON.stringify(r));
  r = await guestRun(b, null);
  check('guest retry waits ~2 s without the header', r.calls === 2 && r.gap >= 1900 && r.gap < 3500, JSON.stringify(r));
  r = await guestRun(b, '60');
  check('guest retry waits at most 10 s', r.calls === 2 && r.gap >= 9900 && r.gap < 11500, JSON.stringify(r));
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
