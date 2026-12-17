// Browser test: a venue's marker popup keeps its size when the venue's texts (loaded later) arrive, even for the
// longest allowed texts (address 128, hours 128, description 500 characters). Serves ui/ itself with a stub page.
// Run: node scripts/browser-tests/popup_size_test.js
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const PAGE = `<!doctype html><html data-bs-theme="dark"><link rel="stylesheet" href="/vendor/bootstrap/bootstrap.min.css"><link rel="stylesheet" href="/vendor/bootstrap-icons/bootstrap-icons.min.css"><link rel="stylesheet" href="/vendor/leaflet/leaflet.css"><link rel="stylesheet" href="/styles/colours.css"><link rel="stylesheet" href="/styles/boomboom.css"><div id="map" style="width:800px;height:500px"></div>
<script src="/vendor/leaflet/leaflet.js"></script>
<script>window.Auth={getSex:()=>null,getAccountType:()=>null,isRegistered:()=>true,getTier:()=>'regular',getMyId:()=>'me'};window.__favs=[];window.Api={getFavourites:()=>Promise.resolve({favourites:window.__favs}),addFavourite:async(id)=>{window.__favs=[{userId:id,nickname:'Anna',accountType:'user',mutual:true,online:true,withinRange:true}]},removeFavourite:async()=>{window.__favs=[]},getNearbyRadius:()=>Promise.resolve({radiusM:0}),getProfile:()=>new Promise(r=>setTimeout(()=>r({address:'A'.repeat(128),openingHours:'H'.repeat(128),description:('word '.repeat(100)).slice(0,500)}),600))};</script>
<script type="module">import { MapModule } from '/scripts/lib/map.js'; window.ready = true;</script>`;
const srv = http.createServer((q, r) => { const u = decodeURIComponent(q.url.split('?')[0]); if (u === '/page') { r.writeHead(200, { 'content-type': 'text/html' }); return r.end(PAGE); }
  const f = path.join(ROOT, u); if (!fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const e = path.extname(f); r.writeHead(200, { 'content-type': e === '.js' ? 'application/javascript' : e === '.css' ? 'text/css' : 'application/octet-stream' }); fs.createReadStream(f).pipe(r); }).listen(0, async () => {
  const b = await chromium.launch(); const p = await (await b.newContext({ viewport: { width: 900, height: 600 } })).newPage();
  const errs = []; p.on('pageerror', e => errs.push(String(e).slice(0, 160)));
  await p.goto(`http://127.0.0.1:${srv.address().port}/page`); await p.waitForFunction(() => window.ready);
  await p.evaluate(() => { window.dispatchEvent(new CustomEvent('geo:position', { detail: { lat: 48.1376, lng: 11.5795 } })); });
  await p.waitForTimeout(3200);
  await p.evaluate(() => window.dispatchEvent(new CustomEvent('geo:nearby', { detail: { users: [{ userId: 'v1', lat: 48.1377, lon: 11.5796, nickname: 'Venue', accountType: 'venue', isRegistered: true }] } })));
  await p.waitForTimeout(500);
  await p.evaluate(() => window.dispatchEvent(new CustomEvent('geo:nearby', { detail: { users: [{ userId: 'u1', lat: 48.1377, lon: 11.5796, nickname: 'Anna', sex: 'f', age: 28, accountType: 'user', isRegistered: true }] } })));
  await p.waitForTimeout(500);
  await p.evaluate(() => window.dispatchEvent(new CustomEvent('geo:nearby', { detail: { users: [{ userId: 'v1', lat: 48.1377, lon: 11.5796, nickname: 'Venue', accountType: 'venue', isRegistered: true }] } })));
  await p.waitForTimeout(500);
  await p.locator('.bbn-marker.venue').first().click({ force: true });
  const h = async () => p.evaluate(() => document.querySelector('.bbn-pin-popup .leaflet-popup-content-wrapper').getBoundingClientRect().height);
  const w = async () => p.evaluate(() => document.querySelector('.bbn-pin-popup .leaflet-popup-content').getBoundingClientRect().width);
  await p.waitForTimeout(400);
  const before = { h: await h(), w: await w() };
  await p.waitForTimeout(2000);
  const after = { h: await h(), w: await w() };
  const hasText = await p.evaluate(() => document.querySelector('.bbn-pin-venue-details').innerText.length > 400);
  const checks = [];
  const ok = (n, c) => { checks.push(c); console.log(c ? 'PASS' : 'FAIL', n, c ? '' : JSON.stringify({ before, after })); };
  ok('the long texts have arrived', hasText);
  ok('the popup height does not change when the texts arrive', Math.abs(before.h - after.h) < 1);
  ok('the popup width does not change when the texts arrive', Math.abs(before.w - after.w) < 1);
  ok('no page errors', errs.length === 0);
  await b.close(); srv.close();
  process.exit(checks.every(Boolean) ? 0 : 1);
});
