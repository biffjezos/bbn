const { chromium } = require('playwright'); const crypto = require('crypto');
const ORIGIN = 'http://127.0.0.1:8099';
const b64 = o => Buffer.from(typeof o === 'string' ? o : JSON.stringify(o)).toString('base64url');
function jwt(claims) { const h = b64({alg:'HS256',typ:'JWT'}), p = b64(claims); const sig = crypto.createHmac('sha256','x').update(h+'.'+p).digest('base64url'); return `${h}.${p}.${sig}`; }
const now = Math.floor(Date.now()/1000);
const user  = jwt({ sub:'65f000000000000000000001', role:'user',  tier:'regular', account_type:'user', tv:0, iat:now, exp:now+3600 });
const admin = jwt({ sub:'65f000000000000000000002', role:'admin', tier:'regular', account_type:'user', tv:0, iat:now, exp:now+3600 });
(async () => {
  const browser = await chromium.launch(); let bad = 0, pages = 0;
  const plan = [['/', null], ['/donate/', null], ['/messages/', user], ['/profile/', user], ['/favourites/', user], ['/settings/', user], ['/admin/', admin]];
  for (const [url, tok] of plan) {
    const ctx = await browser.newContext({ locale: 'de-DE', serviceWorkers: 'block', geolocation: {latitude:48.17, longitude:11.65}, permissions: ['geolocation'] });
    if (tok) await ctx.addCookies([{ name: 'bbn_tok', value: tok, url: ORIGIN }]);
    await ctx.addInitScript(() => { window.__csp = []; document.addEventListener('securitypolicyviolation', e => window.__csp.push(e.effectiveDirective + ' ' + e.blockedURI)); });
    const page = await ctx.newPage(); const failed = [];
    page.on('response', r => { if (r.url().startsWith(ORIGIN) && r.status() >= 400 && !/\/api\/|\/ws\//.test(r.url())) failed.push(r.status() + ' ' + r.url().replace(ORIGIN, '')); });
    const consoleCsp = []; page.on('console', m => { if (/Content Security Policy|Content-Security-Policy/i.test(m.text())) consoleCsp.push(m.text().slice(0, 160)); });
    const res = await page.goto(ORIGIN + url, { waitUntil: 'domcontentloaded' }); await page.waitForTimeout(2500);
    if (url === '/') { await page.evaluate(() => { for (const id of ['loginModal','registerModal']) { const el = document.getElementById(id); if (el) bootstrap.Modal.getOrCreateInstance(el).show(); } }); await page.waitForTimeout(800); }
    const hdr = res.headers(); const csp = await page.evaluate(() => window.__csp);
    const icons = await page.evaluate(async () => { try { await document.fonts.load('16px bootstrap-icons'); return document.fonts.check('16px bootstrap-icons'); } catch { return false; } });
    const vend = await page.evaluate(() => typeof window.bootstrap + '/' + typeof window.L);
    const ok = csp.length === 0 && consoleCsp.length === 0 && failed.length === 0 && !!hdr['content-security-policy'] && hdr['x-frame-options'] === 'DENY' && hdr['x-content-type-options'] === 'nosniff' && vend === 'object/object';
    pages++; if (!ok) bad++;
    console.log((ok ? 'PASS ' : 'FAIL ') + url.padEnd(14) + ' status=' + res.status() + ' bootstrap/leaflet=' + vend + ' iconfont=' + icons + (csp.length ? ' CSP:' + JSON.stringify(csp) : '') + (failed.length ? ' LOCAL404:' + failed : '') + (consoleCsp.length ? ' console:' + consoleCsp : ''));
    await ctx.close();
  }
  await browser.close(); console.log(bad ? bad + ' FAILED' : 'ALL ' + pages + ' PAGES CLEAN'); process.exit(bad ? 1 : 0);
})();
