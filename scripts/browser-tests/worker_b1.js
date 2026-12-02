// Browser test of ui/scripts/lib/crypto-worker.js (module worker, real hmmly-keys wasm): wrap, unlock, NFC/NFD,
// legacy PBKDF2 migration, missing session, account binding, password-change rewrap, message round trip.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = require('path').resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8766);
(async () => {
  const b = await chromium.launch();
  const p = await (await b.newContext()).newPage();
  p.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await p.goto('http://127.0.0.1:8766/scripts/keys-client/VERSION');
  const out = await p.evaluate(async () => {
    const res = [];
    const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 120) });
    const w = new Worker('/scripts/lib/crypto-worker.js', { type: 'module' });
    let id = 0; const pend = new Map();
    w.onmessage = ({ data }) => { const q = pend.get(data.id); pend.delete(data.id); data.ok ? q.res(data.result) : q.rej(new Error(data.error)); };
    const send = (cmd, args = {}) => new Promise((res, rej) => { const i = ++id; pend.set(i, { res, rej }); w.postMessage({ id: i, cmd, args }); });
    const rnd = () => { const a = crypto.getRandomValues(new Uint8Array(64)); let s = ''; for (const x of a) s += String.fromCharCode(x); return btoa(s); };
    const ek1 = rnd(), ek2 = rnd();
    const NFC = 'café-pässwörd', NFD = 'café-pässwörd';

    // 1. no session: setup refuses
    let e1 = ''; try { await send('setup', { password: NFC }); } catch (e) { e1 = e.message; }
    ok('setup without session refuses (NEEDS_LOGIN)', e1 === 'NEEDS_LOGIN', e1);

    // 2. setup + unlock
    await send('setSession', { exportKeyB64: ek1, account: 'acct-1' });
    const s = await send('setup', { password: NFD });          // typed as NFD
    ok('setup returns an hw1: blob', s.encBlob.startsWith('hw1:'), s.encBlob.slice(0, 8));
    await send('lock');
    ok('locked after lock', (await send('isUnlocked')).unlocked === false);
    let r = await send('unlock', { encBlob: s.encBlob, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('NFD-typed setup opens with NFC-typed password', r.ok && !r.newBlob, JSON.stringify(r));
    // message round trip with own key, bound to sender and recipient ids
    const m = await send('encryptMessage', { plaintext: 'hallo ✓', theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-9' });
    ok('message envelope carries v: 1', m.v === 1 && !!m.ivB64 && !!m.cipherB64);
    ok('message round trip after unlock', (await send('decryptMessage', { payload: m, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-9' })).plaintext === 'hallo ✓');
    const fails = async (args) => { try { await send('decryptMessage', args); return false; } catch { return true; } };
    ok('reflected message (from/to swapped by the server) is refused', await fails({ payload: m, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-9', toId: 'acct-1' }));
    ok('relabelled sender is refused', await fails({ payload: m, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-2', toId: 'acct-9' }));
    ok('relabelled recipient is refused', await fails({ payload: m, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-8' }));
    const { v, ...noV } = m;
    ok('an envelope without v (downgrade) is refused', await fails({ payload: noV, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-9' }));
    ok('an envelope with another version is refused', await fails({ payload: { ...m, v: 2 }, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-9' }));
    ok('a tampered ciphertext is refused', await fails({ payload: { ...m, cipherB64: m.cipherB64.slice(0, -4) + 'AAAA' }, theirPublicKeyB64: s.publicKeyB64, fromId: 'acct-1', toId: 'acct-9' }));
    let noIds = false; try { await send('encryptMessage', { plaintext: 'x', theirPublicKeyB64: s.publicKeyB64 }); } catch { noIds = true; }
    ok('encrypting without ids is refused', noIds);
    await send('lock');
    r = await send('unlock', { encBlob: s.encBlob, password: NFC + '!', publicKeyB64: s.publicKeyB64 });
    ok('wrong password refused', !r.ok && r.reason === 'wrong_password' && !(await send('isUnlocked')).unlocked, JSON.stringify(r));

    // 3. account binding / session export key
    await send('setSession', { exportKeyB64: ek1, account: 'acct-2' });
    r = await send('unlock', { encBlob: s.encBlob, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('other account id cannot open the blob', !r.ok && r.reason === 'wrong_password', JSON.stringify(r));
    await send('setSession', { exportKeyB64: ek2, account: 'acct-1' });
    r = await send('unlock', { encBlob: s.encBlob, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('other export key cannot open the blob', !r.ok && r.reason === 'wrong_password', JSON.stringify(r));
    await send('endSession');
    r = await send('unlock', { encBlob: s.encBlob, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('no session: needs_login', !r.ok && r.reason === 'needs_login', JSON.stringify(r));

    // 4. rewrap for a password change (old key+password -> new key+password)
    const nb = (await send('rewrap', { encBlob: s.encBlob, oldPassword: NFC, oldExportKeyB64: ek1, newPassword: 'neues passwort 99', newExportKeyB64: ek2, account: 'acct-1' })).encBlob;
    ok('rewrap gives a new hw1 blob', nb.startsWith('hw1:') && nb !== s.encBlob);
    await send('setSession', { exportKeyB64: ek2, account: 'acct-1' });
    r = await send('unlock', { encBlob: nb, password: 'neues passwort 99', publicKeyB64: s.publicKeyB64 });
    ok('new blob opens with the new password and key', r.ok, JSON.stringify(r));
    await send('lock');
    r = await send('unlock', { encBlob: nb, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('new blob does not open with the old password', !r.ok);
    let e2 = ''; try { await send('rewrap', { encBlob: s.encBlob, oldPassword: 'wrong', oldExportKeyB64: ek1, newPassword: 'x'.repeat(10), newExportKeyB64: ek2, account: 'acct-1' }); } catch (e) { e2 = e.message; }
    ok('rewrap with a wrong old password throws', e2 === 'wrong_password', e2);

    // garbage and legacy-format blobs are refused (no legacy path any more)
    r = await send('unlock', { encBlob: { saltB64: 'x', ivB64: 'y', encryptedB64: 'z' }, password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('legacy-format blob refused (bad_blob)', !r.ok && r.reason === 'bad_blob', JSON.stringify(r));
    await send('lock');
    await send('setSession', { exportKeyB64: ek1, account: 'acct-3' });
    r = await send('unlock', { encBlob: 'hw1:AAAA', password: NFC, publicKeyB64: s.publicKeyB64 });
    ok('garbage hw1 blob refused (bad_blob)', !r.ok && r.reason === 'bad_blob', JSON.stringify(r));
    return res;
  });
  let f = 0; for (const x of out) { console.log((x.c ? 'PASS ' : 'FAIL ') + x.n + (x.c ? '' : '  ' + x.x)); if (!x.c) f++; }
  console.log(f ? f + ' FAILED' : 'ALL PASSED');
  await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
