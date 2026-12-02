// Browser test of ui/scripts/lib/key-pins.js with the real hmmly-keys wasm and real localStorage.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = require('path').resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8768);
(async () => {
  const b = await chromium.launch(); const p = await (await b.newContext()).newPage();
  p.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await p.goto('http://127.0.0.1:8768/scripts/keys-client/VERSION');
  const out = await p.evaluate(async () => {
    const res = []; const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const K = await import('/scripts/lib/key-pins.js');
    const gen = async () => { const kp = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveKey']); return btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.exportKey('raw', kp.publicKey)))); };
    const throws = async (f) => { try { await f(); return null; } catch (e) { return e; } };
    const kA = await gen(), kB = await gen(), kB2 = await gen();
    const slot = 'bbn-pin:alice:bob';

    let r = await K.checkContactKey('alice', 'bob', kB);
    ok('first key is pinned', r.outcome === 'first' && /^hk1:[0-9a-f]{64}:u$/.test(localStorage.getItem(slot)), localStorage.getItem(slot));
    ok('the pin does not contain the key', !localStorage.getItem(slot).includes(kB.slice(0, 20)));
    r = await K.checkContactKey('alice', 'bob', kB);
    ok('same key again is accepted', r.outcome === 'same' && !r.verified);
    const before = localStorage.getItem(slot);
    let e = await throws(() => K.checkContactKey('alice', 'bob', kB2));
    ok('a different key for the same contact is BLOCKED', e && e.code === 'KEY_BLOCKED' && e.reason === 'changed' && !e.wasVerified, e && e.reason);
    ok('the blocked key does not replace the pin', localStorage.getItem(slot) === before);
    ok('the original key still works after a block', (await K.checkContactKey('alice', 'bob', kB)).outcome === 'same');
    ok('another contact is independent', (await K.checkContactKey('alice', 'carol', kB2)).outcome === 'first');
    ok('another viewer is independent (own pin)', (await K.checkContactKey('dave', 'bob', kB2)).outcome === 'first');

    // verified
    ok('not verified yet', !K.isVerified('alice', 'bob'));
    e = await throws(() => K.markVerified('alice', 'bob', kB2));
    ok('mark_verified for a key that is not pinned fails', !!e);
    await K.markVerified('alice', 'bob', kB);
    ok('verified after marking', K.isVerified('alice', 'bob') && localStorage.getItem(slot).endsWith(':v'));
    e = await throws(() => K.checkContactKey('alice', 'bob', kB2));
    ok('a changed key on a verified contact is blocked and says it was verified', e && e.code === 'KEY_BLOCKED' && e.wasVerified === true);
    ok('same key still accepted and reported verified', (await K.checkContactKey('alice', 'bob', kB)).verified === true);

    // malformed keys and pins
    for (const [n, v] of [['not base64', '***'], ['empty', ''], ['too short', btoa('abc')], ['wrong prefix (0x02, 65 bytes)', btoa('\x02' + 'a'.repeat(64))], ['64 bytes', btoa('\x04' + 'a'.repeat(63))]]) {
      e = await throws(() => K.checkContactKey('alice', 'dora', v));
      ok('invalid key refused: ' + n, e && e.code === 'KEY_BLOCKED' && e.reason === 'invalid', e && e.reason);
    }
    localStorage.setItem('bbn-pin:alice:eve', 'hk1:zz:u');
    e = await throws(() => K.checkContactKey('alice', 'eve', kB));
    ok('a corrupt stored pin blocks (BAD_PIN treated as changed)', e && e.code === 'KEY_BLOCKED' && e.reason === 'changed');

    // fingerprint
    const f1 = await K.contactFingerprint('alice', kA, 'bob', kB), f2 = await K.contactFingerprint('bob', kB, 'alice', kA);
    ok('fingerprint is 8 groups of 4 digits', /^(\d{4} ){7}\d{4}$/.test(f1), f1);
    ok('both sides compute the same number', f1 === f2);
    ok('another key gives another number', f1 !== await K.contactFingerprint('alice', kA, 'bob', kB2));
    // option switch
    ok('fingerprint option on without a meta tag (default)', K.fingerprintEnabled() === true);
    const m = document.createElement('meta'); m.name = 'bbn-key-fingerprint'; m.content = 'off'; document.head.appendChild(m);
    ok('fingerprint option off via the meta tag', K.fingerprintEnabled() === false);
    m.content = 'on';
    ok('fingerprint option on via the meta tag', K.fingerprintEnabled() === true);
    return res;
  });
  let f = 0; for (const x of out) { console.log((x.c ? 'PASS ' : 'FAIL ') + x.n + (x.c ? '' : '  ' + x.x)); if (!x.c) f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
