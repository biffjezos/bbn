// The tracked people ("compass") are stored per account: they survive logout and login of the same account and are
// never shown to another account on the same browser.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const u = q.url.split('?')[0];
  if (u.startsWith('/api/') || u.startsWith('/i18n/')) { r.writeHead(200, { 'content-type': 'application/json' }); return r.end('{}'); }
  const f = path.join(ROOT, decodeURIComponent(u));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8772);
(async () => {
  const b = await chromium.launch(); let f = 0;
  const check = (n, ok, info = '') => { console.log((ok ? 'PASS ' : 'FAIL ') + n + (info ? '  ' + info : '')); if (!ok) f++; };
  const p = await (await b.newContext()).newPage();
  await p.goto('http://127.0.0.1:8772/scripts/keys-client/VERSION');
  const r = await p.evaluate(async () => {
    localStorage.setItem('bbn_meet', JSON.stringify([{ uid: 'old', nickname: 'Old' }])); // the old global key
    let me = 'A';
    window.Auth = { getMyId: () => me };
    const M = await import('/scripts/lib/meet.js');
    const out = {};
    out.legacyDropped = localStorage.getItem('bbn_meet') === null;
    out.addA = M.toggleMeet('u1', 'Una').tracked;
    out.tracked = M.isMeeting('u1');
    // logout: no account, then the same account again
    me = null; out.guestSees = M.isMeeting('u1'); out.guestListLen = M.getMeetList().length;
    M.toggleMeet('u9', 'Nope'); // a guest cannot track
    me = 'A'; out.backSees = M.isMeeting('u1'); out.backList = M.getMeetList().map(t => t.uid).join(',');
    // another account on the same browser
    me = 'B'; out.otherSees = M.isMeeting('u1'); out.otherLen = M.getMeetList().length;
    M.toggleMeet('u2', 'Zed'); me = 'A'; out.aStillOnlyOwn = M.getMeetList().map(t => t.uid).join(',');
    out.keys = Object.keys(localStorage).filter(k => k.startsWith('bbn_meet')).sort().join(',');
    return out;
  });
  check('the old global list is dropped, not adopted', r.legacyDropped);
  check('a tracked person is tracked', r.addA && r.tracked);
  check('with nobody signed in nothing is shown or stored', !r.guestSees && r.guestListLen === 0 && r.backList === 'u1', JSON.stringify({ g: r.guestSees, back: r.backList }));
  check('the same account sees its list again after logout and login', r.backSees);
  check('another account does not see it', !r.otherSees && r.otherLen === 0);
  check("each account keeps only its own list", r.aStillOnlyOwn === 'u1' && r.keys === 'bbn_meet:A,bbn_meet:B', r.keys);
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
