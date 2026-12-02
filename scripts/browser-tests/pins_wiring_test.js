// messages.js wiring: getPublicKey / decryptFrom go through the pin check (fetch is stubbed, wasm is real).
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = require('path').resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const u = q.url.split('?')[0];
  if (u.startsWith('/i18n/')) { r.writeHead(200, { 'content-type': 'application/json' }); return r.end(JSON.stringify({ 'messages.key_blocked.text': 'BLOCKED-TEXT', 'messages.decryption_failed.text': 'DECRYPT-FAILED' })); }
  const f = path.join(ROOT, decodeURIComponent(u));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8769);
(async () => {
  const b = await chromium.launch(); const p = await (await b.newContext()).newPage();
  p.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await p.goto('http://127.0.0.1:8769/scripts/keys-client/VERSION');
  const out = await p.evaluate(async () => {
    const res = []; const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const gen = async () => { const kp = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveKey']); return btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.exportKey('raw', kp.publicKey)))); };
    const k1 = await gen(), k2 = await gen();
    // token whose payload needs base64url characters ('-' / '_'): sub is read correctly
    const b64u = o => btoa(unescape(encodeURIComponent(JSON.stringify(o)))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    let payload; for (let i = 0; i < 400; i++) { payload = { sub: 'me-' + i, pad: '>>>???~~~' + i }; if (/[-_]/.test(b64u(payload))) break; }
    window.Auth = { getMyId: () => payload.sub, hasSession: () => true, isRegistered: () => true };
    let profileKey = k1;
    const realFetch = window.fetch;
    window.fetch = async (url, o) => String(url).includes('/api/users/') && String(url).includes('/profile')
      ? new Response(JSON.stringify({ nickname: 'Bob', publicKey: profileKey }), { status: 200, headers: { 'content-type': 'application/json' } })
      : realFetch(url, o);
    const M = await import('/scripts/lib/messages.js');
    ok('getMyId reads a base64url token', M.getMyId() === payload.sub, M.getMyId());
    ok('first key is returned', (await M.getPublicKey('bob')) === k1);
    ok('pin was stored for me+bob', (localStorage.getItem('bbn-pin:' + payload.sub + ':bob') || '').startsWith('hk1:'));
    // swap: profile now serves another key; cache must be expired first
    profileKey = k2;
    // expire the cache entry by re-importing with a fresh module instance is not possible: wait for TTL through Date
    const realNow = Date.now; Date.now = () => realNow() + 6 * 60 * 1000;
    let err = null; try { await M.getPublicKey('bob'); } catch (e) { err = e; }
    ok('a swapped key is refused by getPublicKey', err && err.code === 'KEY_BLOCKED', err && err.message);
    window.BBNCrypto = { isUnlocked: () => true, decryptMessage: async () => 'SHOULD-NOT-BE-CALLED' };
    const txt = await M.decryptFrom({ cipher: {} }, 'bob', payload.sub);
    ok('decryptFrom shows the blocked text and never decrypts', txt === 'BLOCKED-TEXT', txt);
    let err2 = null; try { await M.getPublicKey('bob'); } catch (e) { err2 = e; }
    ok('the block is cached (no new profile fetch needed)', err2 && err2.code === 'KEY_BLOCKED');
    Date.now = realNow;
    return res;
  });
  let f = 0; for (const x of out) { console.log((x.c ? 'PASS ' : 'FAIL ') + x.n + (x.c ? '' : '  ' + x.x)); if (!x.c) f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
