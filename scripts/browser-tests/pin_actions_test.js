// Browser test: the marker popup's icon actions (favourite toggle, compass, message, profile) follow the favourite and
// mutual state. Serves ui/ itself with a stub page; stubs only Auth and Api. Run: node scripts/browser-tests/pin_actions_test.js
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const PAGE = `<!doctype html><html data-bs-theme="dark"><link rel="stylesheet" href="/vendor/bootstrap/bootstrap.min.css"><link rel="stylesheet" href="/vendor/bootstrap-icons/bootstrap-icons.min.css"><link rel="stylesheet" href="/vendor/leaflet/leaflet.css"><link rel="stylesheet" href="/styles/colours.css"><link rel="stylesheet" href="/styles/boomboom.css"><div id="map" style="width:800px;height:500px"></div>
<script src="/vendor/leaflet/leaflet.js"></script>
<script>window.Auth={getSex:()=>null,getAccountType:()=>null,isRegistered:()=>true,getTier:()=>'regular',getMyId:()=>'me'};window.__favs=[];window.Api={getFavourites:()=>Promise.resolve({favourites:window.__favs}),addFavourite:async(id)=>{window.__favs=[{userId:id,nickname:'Anna',accountType:'user',mutual:true,online:true,withinRange:true}]},removeFavourite:async()=>{window.__favs=[]},getNearbyRadius:()=>Promise.resolve({radiusM:0}),getProfile:()=>Promise.resolve({address:'A 1',openingHours:'10-12',description:'d'})};</script>
<script type="module">import { MapModule } from '/scripts/lib/map.js'; window.ready = true;</script>`;
const srv = http.createServer((q, r) => { const u = decodeURIComponent(q.url.split('?')[0]); if (u === '/page') { r.writeHead(200, { 'content-type': 'text/html' }); return r.end(PAGE); }
  const f = path.join(ROOT, u); if (!fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const e = path.extname(f); r.writeHead(200, { 'content-type': e === '.js' ? 'application/javascript' : e === '.css' ? 'text/css' : 'application/octet-stream' }); fs.createReadStream(f).pipe(r); }).listen(0, async () => {
  const b = await chromium.launch(); const p = await (await b.newContext({ viewport: { width: 900, height: 600 } })).newPage();
  // meet.js talks to the real Api module: its DELETE reaches the page as a request, answered here (and the stub list emptied)
  await p.route('**/api/favourites/**', async (route) => { await p.evaluate(() => { window.__favs = []; }); await route.fulfill({ status: 200, contentType: 'application/json', body: '{}' }); });
  const errs = []; p.on('pageerror', e => errs.push(String(e).slice(0, 160)));
  await p.goto(`http://127.0.0.1:${srv.address().port}/page`); await p.waitForFunction(() => window.ready);
  await p.evaluate(() => { window.dispatchEvent(new CustomEvent('geo:position', { detail: { lat: 48.1376, lng: 11.5795 } })); });
  await p.waitForTimeout(3200);
  await p.evaluate(() => window.dispatchEvent(new CustomEvent('geo:nearby', { detail: { users: [{ userId: 'v1', lat: 48.1377, lon: 11.5796, nickname: 'Venue', accountType: 'venue', isRegistered: true }] } })));
  await p.waitForTimeout(500);
  await p.evaluate(() => window.dispatchEvent(new CustomEvent('geo:nearby', { detail: { users: [{ userId: 'u1', lat: 48.1377, lon: 11.5796, nickname: 'Anna', sex: 'f', age: 28, accountType: 'user', isRegistered: true }] } })));
  await p.waitForTimeout(500);
  const icons = () => p.evaluate(() => [...document.querySelectorAll('.bbn-pin-popup .fav-action-btn i')].map(i => i.className.replace('bi ', '')));
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const checks = [];
  const ok = (n, c) => { checks.push(c); console.log(c ? 'PASS' : 'FAIL', n); };
  await p.locator('.bbn-marker.female').first().click({ force: true }); await p.waitForTimeout(700);
  ok('not a favourite: star and profile only', same(await icons(), ['bi-star', 'bi-person']));
  await p.locator('.bbn-pin-popup .fav-action-btn').first().click(); await p.waitForTimeout(1200);
  ok('after adding (mutual): filled star, compass, chat, profile', same(await icons(), ['bi-star-fill', 'bi-compass', 'bi-chat-dots', 'bi-person']));
  await p.locator('.bbn-pin-popup .fav-meet-btn').click(); await p.waitForTimeout(500);
  ok('compass toggles to tracking', same(await icons(), ['bi-star-fill', 'bi-compass-fill', 'bi-chat-dots', 'bi-person']));
  await p.locator('.bbn-pin-popup .fav-action-btn').first().click(); await p.waitForTimeout(1200);
  ok('after removing: star and profile only, tracking stopped', same(await icons(), ['bi-star', 'bi-person']));
  ok('the tracked list no longer holds the removed favourite', (await p.evaluate(() => localStorage.getItem('bbn_meet:me') || '[]')).indexOf('u1') < 0);
  ok('no page errors', errs.length === 0);
  await b.close(); srv.close();
  process.exit(checks.every(Boolean) ? 0 : 1);
});
