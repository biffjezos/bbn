// Browser test of the headshot sealing in ui/scripts/lib/crypto-worker.js (real worker, real hmmly-keys v0.4.1 wasm):
// the sealing key is DERIVED from the account key (label headshot/v1), only the owner can open the headshot, it is
// bound to the account, kept apart from the account key, and gone after lock, failed unlock and logout.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
let breakDerive = false;   // second scenario: the derivation of the headshot key fails inside the worker
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (breakDerive && f.endsWith('/keys-client/hmmly_keys_wasm.js') && fs.existsSync(f)) {
    const js = fs.readFileSync(f, 'utf8').replace('export function derive_sealing_keypair(', "export function derive_sealing_keypair() { throw 'BAD_PRIVATE_KEY'; }\nfunction __unused_derive(");
    r.writeHead(200, { 'content-type': 'application/javascript' });
    return r.end(js);
  }
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8770);
(async () => {
  const b = await chromium.launch(); const p = await (await b.newContext()).newPage();
  p.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await p.goto('http://127.0.0.1:8770/scripts/keys-client/VERSION');
  const out = await p.evaluate(async () => {
    const res = []; const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const w = new Worker('/scripts/lib/crypto-worker.js', { type: 'module' });
    let id = 0; const pend = new Map();
    w.onmessage = ({ data }) => { const q = pend.get(data.id); pend.delete(data.id); data.ok ? q.res(data.result) : q.rej(new Error(data.error)); };
    const send = (cmd, args = {}) => new Promise((res, rej) => { const i = ++id; pend.set(i, { res, rej }); w.postMessage({ id: i, cmd, args }); });
    const fails = async (cmd, args) => { try { await send(cmd, args); return null; } catch (e) { return e.message; } };
    // hmmly-keys throws plain strings, so a refusal can come back with an EMPTY message: test for "threw", not for text
    const rejects = async (cmd, args) => (await fails(cmd, args)) !== null;
    const rnd = (n) => crypto.getRandomValues(new Uint8Array(n));
    const b64 = (u8) => { let s = ''; for (const x of u8) s += String.fromCharCode(x); return btoa(s); };
    const unb64 = (t) => Uint8Array.from(atob(t), c => c.charCodeAt(0));
    const ek1 = b64(rnd(64)), ek2 = b64(rnd(64));
    const jpeg = rnd(5000); jpeg[0] = 0xff; jpeg[1] = 0xd8;

    // no key yet: nothing to seal to
    ok('sealing without an account key refuses', (await fails('sealHeadshot', { jpegB64: b64(jpeg) })) === 'NO_SEALING_KEY');

    await send('setSession', { exportKeyB64: ek1, account: 'acct-1' });
    const s = await send('setup', { password: 'correct horse' });
    const sealed = (await send('sealHeadshot', { jpegB64: b64(jpeg) })).sealedB64;
    const raw = unb64(sealed);
    ok('the sealed headshot is a sealed box (version 1, +82 bytes)', raw[0] === 1 && raw.length === jpeg.length + 82, raw.length);
    ok('the JPEG does not appear in the ciphertext', !sealed.includes(b64(jpeg).slice(8, 40)));
    ok('every seal is fresh', (await send('sealHeadshot', { jpegB64: b64(jpeg) })).sealedB64 !== sealed);
    const back = unb64((await send('openHeadshot', { sealedB64: sealed })).jpegB64);
    ok('the owner opens it right after registration', back.length === jpeg.length && back.every((v, i) => v === jpeg[i]));

    // lock: the derived key is gone
    await send('lock');
    ok('locked: opening refuses', (await fails('openHeadshot', { sealedB64: sealed })) === 'NO_SEALING_KEY');
    ok('locked: sealing refuses', (await fails('sealHeadshot', { jpegB64: b64(jpeg) })) === 'NO_SEALING_KEY');
    const bad = await send('unlock', { encBlob: s.encBlob, password: 'wrong password', publicKeyB64: s.publicKeyB64 });
    ok('a wrong password unlocks nothing', bad.ok === false);
    ok('after a failed unlock there is still no sealing key', (await fails('openHeadshot', { sealedB64: sealed })) === 'NO_SEALING_KEY');
    const good = await send('unlock', { encBlob: s.encBlob, password: 'correct horse', publicKeyB64: s.publicKeyB64 });
    ok('the right password unlocks', good.ok === true);
    const again = unb64((await send('openHeadshot', { sealedB64: sealed })).jpegB64);
    ok('after unlock the same key opens the old headshot (derived, not stored)', again.length === jpeg.length && again.every((v, i) => v === jpeg[i]));

    // other people
    const tamper = unb64(sealed); tamper[tamper.length - 1] ^= 1;
    ok('an altered headshot does not open', (await rejects('openHeadshot', { sealedB64: b64(tamper) })));
    await send('endSession');
    ok('after logout nothing opens', (await fails('openHeadshot', { sealedB64: sealed })) === 'NO_SEALING_KEY');
    await send('setSession', { exportKeyB64: ek2, account: 'acct-2' });
    const s2 = await send('setup', { password: 'another one' });
    ok('another account cannot open it', (await rejects('openHeadshot', { sealedB64: sealed })));
    const sealed2 = (await send('sealHeadshot', { jpegB64: b64(jpeg) })).sealedB64;
    ok('another account has its own headshot', sealed2 !== sealed && (await send('openHeadshot', { sealedB64: sealed2 })).jpegB64 === b64(jpeg));

    // the sealing key is NOT the account key: something sealed straight to the account's public key does not open
    const K = await import('/scripts/keys-client/hmmly_keys_wasm.js'); await K.default();
    const direct = K.seal_to_key(unb64(s2.publicKeyB64), jpeg, new TextEncoder().encode('bbn/headshot/v1/acct-2'));
    ok('a box sealed to the account key itself does not open as a headshot', (await rejects('openHeadshot', { sealedB64: b64(direct) })));
    // The context also names the account (defence in depth: behaviour cannot show it, because each account's derived
    // key already differs). The worker source is fetched, so this test's own text cannot satisfy the check.
    const src = await (await fetch('/scripts/lib/crypto-worker.js')).text();
    ok('the headshot context names the account', src.includes('bbn/headshot/v1/' + '${_account}'));
    return res;
  });
  // The headshot is optional: when its key cannot be derived the account must still be created, unlock and message.
  breakDerive = true;
  const page2 = await (await b.newContext()).newPage();
  page2.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await page2.goto('http://127.0.0.1:8770/scripts/keys-client/VERSION');
  const out2 = await page2.evaluate(async () => {
    const res = []; const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const w = new Worker('/scripts/lib/crypto-worker.js', { type: 'module' });
    let id = 0; const pend = new Map();
    w.onmessage = ({ data }) => { const q = pend.get(data.id); pend.delete(data.id); data.ok ? q.res(data.result) : q.rej(new Error(data.error)); };
    const send = (cmd, args = {}) => new Promise((res, rej) => { const i = ++id; pend.set(i, { res, rej }); w.postMessage({ id: i, cmd, args }); });
    const ek = btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(64))));
    await send('setSession', { exportKeyB64: ek, account: 'acct-x' });
    const s = await send('setup', { password: 'pw one two' });
    ok('setup still works when the headshot key cannot be derived', !!s.encBlob && !!s.publicKeyB64);
    await send('lock');
    const u = await send('unlock', { encBlob: s.encBlob, password: 'pw one two', publicKeyB64: s.publicKeyB64 });
    ok('unlock still works with the right password', u.ok === true, JSON.stringify(u));
    const m = await send('encryptMessage', { plaintext: 'hallo', theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-x', toId: 'acct-x' });
    ok('messaging yourself still works', (await send('decryptMessage', { payload: m, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-x', toId: 'acct-x' })).plaintext === 'hallo');
    let e = ''; try { await send('sealHeadshot', { jpegB64: 'AAAA' }); } catch (x) { e = x.message; }
    ok('only the headshot is unavailable (NO_SEALING_KEY)', e === 'NO_SEALING_KEY', e);
    const bad = await send('unlock', { encBlob: s.encBlob, password: 'wrong', publicKeyB64: s.publicKeyB64 });
    ok('a wrong password is still refused', bad.ok === false);
    return res;
  });
  breakDerive = false;
  out.push(...out2);
  let fail = 0;
  for (const r of out) { console.log(r.c ? 'PASS' : 'FAIL', r.n, r.c ? '' : '— ' + r.x); if (!r.c) fail++; }
  await b.close(); srv.close();
  process.exit(fail ? 1 : 0);
})();
