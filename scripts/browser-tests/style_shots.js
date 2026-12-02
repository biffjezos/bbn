// Full-page screenshots of the server-rendered pages (with fake signed-in tokens) for a before/after comparison,
// and CSP violations for style-src. Usage: OUT=dir node style_shots.js
const { chromium } = require('playwright'); const crypto = require('crypto'); const fs = require('fs');
const ORIGIN = 'http://127.0.0.1:8099', OUT = process.env.OUT; fs.mkdirSync(OUT, { recursive: true });
const b64 = o => Buffer.from(typeof o === 'string' ? o : JSON.stringify(o)).toString('base64url');
function jwt(c) { const h = b64({alg:'HS256',typ:'JWT'}), p = b64(c); return `${h}.${p}.${crypto.createHmac('sha256','x').update(h+'.'+p).digest('base64url')}`; }
const now = Math.floor(Date.now()/1000);
const user  = jwt({ sub:'65f000000000000000000001', role:'user',  tier:'regular', account_type:'user', tv:0, iat:now, exp:now+3600 });
const admin = jwt({ sub:'65f000000000000000000002', role:'admin', tier:'regular', account_type:'user', tv:0, iat:now, exp:now+3600 });
(async () => {
  const b = await chromium.launch(); let viol = 0;
  const plan = [['index','/',null,{w:1280,h:900}],['index-m','/',null,{w:375,h:800}],['donate','/donate/',null,{w:1280,h:900}],['messages','/messages/',user,{w:1280,h:900}],
    ['thread','/messages/thread/?uid=65f000000000000000000009&name=Bob',user,{w:1280,h:900}],['profile','/profile/',user,{w:1280,h:900}],['profile-m','/profile/',user,{w:375,h:800}],
    ['favourites','/favourites/',user,{w:1280,h:900}],['settings','/settings/',user,{w:1280,h:900}],['admin','/admin/',admin,{w:1280,h:900}]];
  for (const [name, url, tok, vp] of plan) {
    const ctx = await b.newContext({ viewport: { width: vp.w, height: vp.h }, locale: 'en-US', serviceWorkers: 'block', reducedMotion: 'reduce' });
    if (tok) await ctx.addCookies([{ name: 'bbn_tok', value: tok, url: ORIGIN }]);
    await ctx.addInitScript(() => { window.__csp = []; document.addEventListener('securitypolicyviolation', e => window.__csp.push(e.effectiveDirective)); });
    // deterministic page: no API data, no timers moving things
    await ctx.route('**/api/**', r => r.fulfill({ status: 401, contentType: 'application/json', body: '{}' }));
    const p = await ctx.newPage();
    await p.goto(ORIGIN + url, { waitUntil: 'domcontentloaded' }); await p.waitForTimeout(1500);
    // open every modal in turn so their (inline-styled) markup is checked too
    const modals = await p.$$eval('.modal', els => els.map(e => e.id).filter(Boolean));
    for (const id of modals) { await p.evaluate(i => { const el = document.getElementById(i); if (window.bootstrap) bootstrap.Modal.getOrCreateInstance(el).show(); }, id); await p.waitForTimeout(150);
      await p.screenshot({ path: `${OUT}/${name}--modal-${id}.png` }); await p.evaluate(i => bootstrap.Modal.getInstance(document.getElementById(i))?.hide(), id); await p.waitForTimeout(150); }
    await p.screenshot({ path: `${OUT}/${name}.png`, fullPage: true });
    const csp = await p.evaluate(() => window.__csp); if (csp.length) { viol += csp.length; console.log(name, 'CSP:', JSON.stringify([...new Set(csp)])); }
    await ctx.close();
  }
  await b.close(); console.log('screenshots in', OUT, '- style violations:', viol);
})();
