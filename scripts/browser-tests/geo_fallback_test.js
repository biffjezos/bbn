// geo.js: with browser location unavailable, the IP lookup services are called only when the admin setting allows it.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = require('path').resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const u = q.url.split('?')[0];
  if (u.startsWith('/i18n/')) { r.writeHead(200, { 'content-type': 'application/json' }); return r.end('{}'); }
  const f = path.join(ROOT, decodeURIComponent(u));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8770);
const HOSTS = ['ipwho.org', 'iplocate.io', 'api.ipapi.is'];
async function run(b, name, cfgBody, cfgStatus) {
  const ctx = await b.newContext(); // no geolocation permission: the browser refuses
  const calls = [], puts = [];
  await ctx.route('**/*', r => {
    const u = new URL(r.request().url());
    if (HOSTS.includes(u.hostname)) { calls.push(u.hostname); return r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ latitude: 48.1, longitude: 11.6 }) }); }
    if (u.pathname === '/api/config/client') return cfgStatus === 0 ? r.abort() : r.fulfill({ status: cfgStatus, contentType: 'application/json', body: JSON.stringify(cfgBody) });
    if (u.pathname.startsWith('/api/location') && r.request().method() === 'PUT') { puts.push(u.pathname); return r.fulfill({ status: 200, contentType: 'application/json', body: '{}' }); }
    return r.continue();
  });
  const p = await ctx.newPage();
  await p.goto('http://127.0.0.1:8770/scripts/keys-client/VERSION');
  await p.evaluate(async () => {
    window.__authReady = Promise.resolve();
    window.Auth = { hasSession: () => false, getMyId: () => null, isRegistered: () => false };
    Object.defineProperty(navigator, 'geolocation', { value: { getCurrentPosition: (ok, err) => err({ code: 1, message: 'denied' }), watchPosition() {} }, configurable: true });
    const G = await import('/scripts/lib/geo.js');
    G.initGeo();
  });
  await p.waitForTimeout(1500);
  await ctx.close();
  return { name, calls: calls.length };
}
(async () => {
  const b = await chromium.launch(); const res = [];
  res.push(await run(b, 'setting on (ipLocationFallback: true)', { ipLocationFallback: true }, 200));
  res.push(await run(b, 'setting off (false)', { ipLocationFallback: false }, 200));
  res.push(await run(b, 'setting missing from the answer', {}, 200));
  res.push(await run(b, 'config answer is an error (500)', {}, 500));
  res.push(await run(b, 'config request fails (network)', {}, 0));
  const exp = [1, 0, 0, 0, 0]; let f = 0;
  res.forEach((r, i) => { const okk = i === 0 ? r.calls >= 1 : r.calls === 0; console.log((okk ? 'PASS ' : 'FAIL ') + r.name + '  → third-party calls: ' + r.calls); if (!okk) f++; });
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
