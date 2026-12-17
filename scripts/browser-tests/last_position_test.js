// Browser test of the last known position (ui/scripts/lib/last-position.js) with the REAL map.js, auth.js, api.js and
// geo.js on a stub page; only the network answers are stubbed. Rules under test (owner, 2026-12-05): kept in this tab
// until the next fix replaces it; forgotten on logout, a revoked token (401), account deletion, an expired guest and a
// registered session that did not come back; a guest who logs in keeps it; forgotten after the location TTL; validated
// on read. Run: node scripts/browser-tests/last_position_test.js
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const PAGE = `<!doctype html><link rel="stylesheet" href="/vendor/leaflet/leaflet.css"><div id="map" class="bbn-test-map"></div>
<script src="/vendor/leaflet/leaflet.js"></script>
<script type="module">
import { Auth } from '/scripts/lib/auth.js';
import { Api } from '/scripts/lib/api.js';
import { MapModule } from '/scripts/lib/map.js';
import { initGeo } from '/scripts/lib/geo.js';
import * as LP from '/scripts/lib/last-position.js';
window.Auth = Auth; window.Api = Api; window.MM = MapModule; window.initGeo = initGeo; window.LP = LP; window.ready = true;
</script>`;
const srv = http.createServer((q, r) => {
  const u = decodeURIComponent(q.url.split('?')[0]);
  if (u === '/page') { r.writeHead(200, { 'content-type': 'text/html' }); return r.end(PAGE); }
  const f = path.join(ROOT, u);
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const e = path.extname(f);
  r.writeHead(200, { 'content-type': e === '.js' ? 'application/javascript' : e === '.css' ? 'text/css' : e === '.wasm' ? 'application/wasm' : 'application/octet-stream' });
  fs.createReadStream(f).pipe(r);
}).listen(0, async () => {
  const b = await chromium.launch();
  const ctx = await b.newContext({ geolocation: { latitude: 48.1374, longitude: 11.5755 }, permissions: ['geolocation'] });
  const p = await ctx.newPage();
  const errs = []; p.on('pageerror', (e) => errs.push(String(e).slice(0, 160)));
  const session = { authenticated: false };
  await p.route('**/api/**', async (route) => {
    const url = route.request().url();
    if (url.endsWith('/api/users/me') && route.request().method() === 'GET') return route.fulfill({ status: 401, contentType: 'application/json', body: '{"code":"TOKEN_REVOKED","error":"x"}' });
    if (url.endsWith('/api/session')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });
  const url = `http://127.0.0.1:${srv.address().port}/page`;
  const load = async () => { await p.goto(url); await p.evaluate(() => localStorage.removeItem('bbn_guest_exp')); await p.waitForFunction(() => window.ready); await p.waitForTimeout(300); };
  const stored = () => p.evaluate(() => sessionStorage.getItem('bbn_lastpos'));
  const markers = () => p.evaluate(() => document.querySelectorAll('.bbn-marker').length);
  const put = (v) => p.evaluate((x) => sessionStorage.setItem('bbn_lastpos', JSON.stringify(x)), v);
  const checks = [];
  const ok = (n, c) => { checks.push(c); console.log(c ? 'PASS' : 'FAIL', n); };
  const fresh = (extra = {}) => ({ lat: 48.1376, lng: 11.5795, at: Date.now(), reg: false, ...extra });

  await load();
  ok('nothing stored: world view, no marker', (await markers()) === 0 && (await stored()) === null);

  await put(fresh()); await load();
  ok('a fresh stored position: the map opens on it, marker at once', (await markers()) === 1);

  await put(fresh({ at: Date.now() - 601_000 })); await load();
  ok('older than the location TTL (600 s): ignored and removed on read', (await markers()) === 0 && (await stored()) === null);
  await put(fresh({ at: Date.now() - 599_000 })); await load();
  ok('just inside the TTL: still used', (await markers()) === 1);

  await put({ lat: 999, lng: 'x', at: Date.now() }); await load();
  ok('an invalid value is ignored and removed', (await markers()) === 0 && (await stored()) === null);
  await p.evaluate(() => sessionStorage.setItem('bbn_lastpos', 'not json')); await load();
  ok('garbage is ignored and removed', (await markers()) === 0 && (await stored()) === null);
  await put(fresh({ at: Date.now() + 3_600_000 })); await load();
  ok('a timestamp in the future is invalid', (await markers()) === 0 && (await stored()) === null);

  await put(fresh({ lat: 1, lng: 2 })); await load();
  await p.evaluate(() => { window.__authReady = Promise.resolve(); window.initGeo(); }); await p.waitForTimeout(1500);
  const s = JSON.parse((await stored()) || 'null');
  ok('the next fix replaces it (new position, new timestamp)', s && Math.abs(s.lat - 48.1374) < 1e-6 && Math.abs(s.lng - 11.5755) < 1e-6 && Date.now() - s.at < 5000);

  await put(fresh()); await load();
  await p.evaluate(() => window.Auth.logout().catch(() => {}));
  ok('logout forgets it', (await stored()) === null);

  await put(fresh()); await load();
  await p.evaluate(() => window.Api.getMe().catch(() => {})); await p.waitForTimeout(300);
  ok('a revoked token (401 TOKEN_REVOKED, e.g. a session replaced by a newer login) forgets it', (await stored()) === null);

  await put(fresh()); await load();
  await p.evaluate(() => window.Auth.deleteAccount().catch(() => {}));
  ok('deleting the account forgets it', (await stored()) === null);

  await put(fresh()); await load();
  await p.evaluate(() => { localStorage.setItem('bbn_guest_exp', String(Date.now() - 1000)); return window.Auth.initGuest().catch(() => {}); });
  ok('an expired guest session forgets it', (await stored()) === null);

  await put(fresh({ reg: true })); await load();
  await p.evaluate(() => window.Auth.init().catch(() => {}));
  ok('a registered session that did not come back (page loads as a guest) forgets it', (await stored()) === null);

  await put(fresh({ reg: false })); await load();
  await p.evaluate(() => window.Auth.init().catch(() => {}));
  ok('a guest page load keeps a guest position (guest -> login keeps it)', (await stored()) !== null);

  ok('no page errors', errs.length === 0);
  await b.close(); srv.close();
  process.exit(checks.every(Boolean) ? 0 : 1);
});
