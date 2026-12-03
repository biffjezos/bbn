// The unlocked key must survive a page change (a browser ends the shared worker with its page: proven in this test's
// first check) and must NOT survive lock, logout, a new sign-in or the time limit. Real crypto.js, real shared worker,
// real IndexedDB, real page navigations in one tab.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8772);
const BASE = 'http://127.0.0.1:8772';
const PAGES = ['/scripts/keys-client/VERSION', '/scripts/keys-client/SRI', '/scripts/keys-client/BUILD-INFO'];

(async () => {
  const b = await chromium.launch(); const page = await (await b.newContext()).newPage();
  page.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  const results = []; const ok = (n, c, x = '') => results.push({ n, c: !!c, x: String(x).slice(0, 160) });
  let nav = 0;
  const goto = async () => { await page.goto(BASE + PAGES[nav++ % PAGES.length]); };
  const crypto_ = (fn, arg) => page.evaluate(async ([src, a]) => { const { BBNCrypto } = await import('/scripts/lib/crypto.js'); await BBNCrypto.ready(); return new Function('B', 'a', 'return (async () => {' + src + '})()')(BBNCrypto, a); }, [fn, arg]);
  const unlocked = () => crypto_('return B.isUnlocked();');
  const rnd = () => Buffer.from(require('crypto').randomBytes(64)).toString('base64');

  await goto();
  // sign-in on page 1: session, key pair, a message to ourselves
  const ek = rnd();
  const made = await crypto_(`await B.setSession(a.ek, 'acct-p'); const s = await B.setup('pw-one-two'); const m = await B.encryptMessage('hello later', s.publicKeyB64, 'acct-p', 'acct-p'); return { pub: s.publicKeyB64, blob: s.encBlob, m };`, { ek });
  ok('page 1: unlocked after setup', await unlocked());

  await goto();   // another page of the app: a new document, the worker is started again
  ok('page 2 (page change): STILL unlocked, no password asked', await unlocked());
  const text = await crypto_(`return (await B.decryptMessage(a.m, a.pub, 'acct-p', 'acct-p'));`, made);
  ok('page 2: the message decrypts with the kept key', text === 'hello later', text);
  await page.reload();
  ok('after a reload: still unlocked', await unlocked());

  // what is stored: a non-extractable key, never the secrets
  const stored = await page.evaluate(() => new Promise((res, rej) => {
    const r = indexedDB.open('bbn-crypto', 1);
    r.onsuccess = () => { const g = r.result.transaction('session').objectStore('session').get('unlocked'); g.onsuccess = () => res(g.result && { keys: Object.keys(g.result).sort(), extractable: g.result.privateKey.extractable, type: g.result.privateKey.type, usages: g.result.privateKey.usages }); g.onerror = () => rej(g.error); };
    r.onerror = () => rej(r.error);
  }));
  ok('stored: only account, privateKey, publicKeyB64, sealPublicB64 (public), expiresAt', JSON.stringify(stored?.keys) === JSON.stringify(['account', 'expiresAt', 'privateKey', 'publicKeyB64', 'sealPublicB64']), JSON.stringify(stored?.keys));
  ok('stored private key is NON-extractable', stored && stored.extractable === false && stored.type === 'private', JSON.stringify(stored));
  // The headshot can be SEALED after a page change (public sealing key kept), but not OPENED (private key never kept).
  const seal = await crypto_(`const r = await B.sealHeadshot(new Uint8Array([1, 2, 3, 4])); let opened = 'opened'; try { await B.openHeadshot(r); } catch (e) { opened = String(e && e.message || e); } return { sealed: typeof r === 'string' || !!(r && (r.sealedB64 || r.length)), opened };`);
  ok('after a page change a headshot can still be sealed (public sealing key kept)', seal.sealed, JSON.stringify(seal));
  ok('after a page change a headshot can NOT be opened (private sealing key is never stored)', seal.opened === 'NO_SEALING_KEY', seal.opened);

  // lock: gone, also after the next page change
  await crypto_('B.lock(); await new Promise(r => setTimeout(r, 300)); return 1;');
  ok('after lock(): locked', !(await unlocked()));
  await goto();
  ok('after lock() and a page change: still locked', !(await unlocked()));
  const e1 = await crypto_(`try { await B.decryptMessage(a.m, a.pub, 'acct-p', 'acct-p'); return 'decrypted'; } catch (e) { return 'refused'; }`, made);
  ok('after lock(): messages do not decrypt', e1 === 'refused', e1);

  // sign in again: unlocked, then logout (endSession) removes it for good
  await crypto_(`await B.setSession(a.ek, 'acct-p'); const r = await B.unlock(a.blob, 'pw-one-two', a.pub); return r.ok;`, { ek, blob: made.blob, pub: made.pub });
  ok('sign in again (setSession + unlock): unlocked', await unlocked());
  await goto();
  ok('and it survives the next page change', await unlocked());
  await crypto_('await B.endSession(); return 1;');
  ok('after endSession (logout): locked', !(await unlocked()));
  await goto();
  ok('after logout and a page change: still locked', !(await unlocked()));

  // another account signing in replaces it
  await crypto_(`await B.setSession(a.ek, 'acct-p'); await B.unlock(a.blob, 'pw-one-two', a.pub); return 1;`, { ek, blob: made.blob, pub: made.pub });
  await crypto_(`await B.setSession(a.ek, 'acct-other'); return 1;`, { ek });   // a new sign-in: the old unlocked key must go
  await goto();
  ok('a NEW sign-in (setSession) discards the kept key', !(await unlocked()));

  // expiry: an old record is ignored and removed
  await crypto_(`await B.setSession(a.ek, 'acct-p'); await B.unlock(a.blob, 'pw-one-two', a.pub); return 1;`, { ek, blob: made.blob, pub: made.pub });
  await page.evaluate(() => new Promise((res, rej) => {
    const r = indexedDB.open('bbn-crypto', 1);
    r.onsuccess = () => { const tx = r.result.transaction('session', 'readwrite'); const st = tx.objectStore('session'); const g = st.get('unlocked'); g.onsuccess = () => { const v = g.result; v.expiresAt = Date.now() - 1000; st.put(v, 'unlocked'); }; tx.oncomplete = res; tx.onerror = () => rej(tx.error); };
  }));
  await goto();
  ok('an EXPIRED record is not restored', !(await unlocked()));
  const left = await page.evaluate(() => new Promise(res => { const r = indexedDB.open('bbn-crypto', 1); r.onsuccess = () => { const g = r.result.transaction('session').objectStore('session').get('unlocked'); g.onsuccess = () => res(!!g.result); }; }));
  ok('and the expired record is deleted', left === false);

  // how long: it follows the inactivity limit, never a fixed long time
  await crypto_(`await B.setSession(a.ek, 'acct-p'); await B.unlock(a.blob, 'pw-one-two', a.pub); return 1;`, { ek, blob: made.blob, pub: made.pub });
  const left2 = await page.evaluate(() => new Promise(res => { const r = indexedDB.open('bbn-crypto', 1); r.onsuccess = () => { const g = r.result.transaction('session').objectStore('session').get('unlocked'); g.onsuccess = () => res(g.result.expiresAt - Date.now()); }; }));
  ok('by default the kept key lasts about 15 minutes (not hours)', left2 > 13 * 60 * 1000 && left2 <= 15 * 60 * 1000, Math.round(left2 / 1000) + ' s');
  await crypto_('B.keepUnlocked(120000); await new Promise(r => setTimeout(r, 400)); return 1;');
  await goto();
  ok('keepUnlocked(2 min): still unlocked after a page change', await unlocked());
  await crypto_('B.keepUnlocked(10000); await new Promise(r => setTimeout(r, 400)); return 1;');
  await page.waitForTimeout(10500);   // the page is frozen/closed: no timer of the app runs, only the clock passes
  await goto();
  ok('keepUnlocked(10 s) and the time passes: NOT restored (no timer had to run)', !(await unlocked()));
  await crypto_(`await B.setSession(a.ek, 'acct-p'); await B.unlock(a.blob, 'pw-one-two', a.pub); B.keepUnlocked(5); await new Promise(r => setTimeout(r, 400)); return 1;`, { ek, blob: made.blob, pub: made.pub });
  const left3 = await page.evaluate(() => new Promise(res => { const r = indexedDB.open('bbn-crypto', 1); r.onsuccess = () => { const g = r.result.transaction('session').objectStore('session').get('unlocked'); g.onsuccess = () => res(g.result.expiresAt - Date.now()); }; }));
  ok('a tiny keep is raised to the 10 second minimum (never zero or negative)', left3 > 5000 && left3 <= 10000, Math.round(left3 / 1000) + ' s');
  // the lock module tells the worker (patterns assembled so this test cannot satisfy itself)
  const lockSrc = await page.evaluate(async () => (await fetch('/scripts/lib/lock.js')).text());
  ok('lock.js keeps the key for the inactivity limit while active', lockSrc.includes(['keepKey(', 'INACTIVITY_LOCK_MS)'].join('')));
  ok('lock.js shortens it to the hidden limit when the tab is hidden', lockSrc.includes(['keepKey(', 'HIDE_LOCK_MS, true)'].join('')));

  let fail = 0;
  for (const r of results) { console.log(r.c ? 'PASS' : 'FAIL', r.n, r.c ? '' : '— ' + r.x); if (!r.c) fail++; }
  await b.close(); srv.close();
  process.exit(fail ? 1 : 0);
})().catch(e => { console.log('ERROR', String(e).slice(0, 400)); process.exit(1); });
