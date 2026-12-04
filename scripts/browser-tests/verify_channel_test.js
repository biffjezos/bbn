// Browser test of ui/scripts/lib/verify-channel.js with the real hmmly-keys wasm (v0.4.1 sealed box).
// Seals frames the way the page does, opens them the way the verification service does (same context string),
// and checks the bindings. With FIXTURE_OUT=<file> it also writes the sealed frames as a fixture. The Rust side is
// the library hmmly-verification (core/tests/fixtures/js_sealed_frames.json, opened by its channel test): copy this
// output over that file in a checkout of the pinned tag and run `cargo test -p hmmly-verification-core channel` to
// prove the two implementations still agree (done for v0.1.0).
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = path.resolve(__dirname, '../../ui');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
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
    const throws = async (f) => { try { await f(); return null; } catch (e) { return e; } };
    const V = await import('/scripts/lib/verify-channel.js');
    const K = await import('/scripts/keys-client/hmmly_keys_wasm.js');
    await K.default();
    const enc = new TextEncoder();
    const hex = (u8) => [...u8].map(x => x.toString(16).padStart(2, '0')).join('');
    const sid = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';

    // what the service holds: a key pair in RAM
    const kp = K.generate_sealing_keypair();
    const channel = { sessionId: sid, challenge: 'blink', publicKey: new Uint8Array(kp.publicKey) };
    const frames = Array.from({ length: 6 }, (_, i) => enc.encode(`jpeg bytes of frame ${i}`));

    const sealed = await V.sealFrames(channel, frames);
    ok('six frames sealed to base64 text', sealed.length === 6 && sealed.every(s => typeof s === 'string' && s.length > 40));
    const open = (i, s, count, session = sid, key = kp.privateKey) =>
      K.open_sealed(key, V.b64decode(s), enc.encode(V.frameContext(session, count, i)));
    ok('the service opens every frame in order', sealed.every((s, i) => new TextDecoder().decode(open(i, s, 6)) === `jpeg bytes of frame ${i}`));
    ok('overhead is the 82 bytes of the sealed box', V.b64decode(sealed[0]).length === frames[0].length + 82);

    ok('the context string is the one the Rust service builds', V.frameContext('abc', 6, 3) === 'bbn/verify/frames/v1/abc/6/3');
    ok('a frame moved to another position does not open', !!(await throws(() => open(1, sealed[0], 6))));
    ok('a frame for another session does not open', !!(await throws(() => open(0, sealed[0], 6, 'f'.repeat(32)))));
    ok('a truncated set (other count) does not open', !!(await throws(() => open(0, sealed[0], 5))));
    const other = K.generate_sealing_keypair();
    ok('another key does not open', !!(await throws(() => open(0, sealed[0], 6, sid, other.privateKey))));
    const tampered = V.b64decode(sealed[2]); tampered[tampered.length - 1] ^= 1;
    ok('an altered frame does not open', !!(await throws(() => K.open_sealed(kp.privateKey, tampered, enc.encode(V.frameContext(sid, 6, 2))))));
    ok('every seal is fresh (same frame twice differs)', (await V.sealFrames(channel, frames))[0] !== sealed[0]);

    // bounds and shape
    ok('too few frames are refused', (await throws(() => V.sealFrames(channel, frames.slice(0, 4))))?.message === 'BAD_FRAME_COUNT');
    ok('too many frames are refused', (await throws(() => V.sealFrames(channel, Array(25).fill(frames[0]))))?.message === 'BAD_FRAME_COUNT');
    ok('24 frames are fine', (await V.sealFrames(channel, Array(24).fill(frames[0]))).length === 24);
    ok('a bad session id is refused', !!(await throws(() => V.sealFrames({ ...channel, sessionId: 'nope' }, frames))));
    ok('a short key is refused', !!(await throws(() => V.sealFrames({ ...channel, publicKey: new Uint8Array(64) }, frames))));

    // openChannel: no unauthenticated key may ever receive frames
    const answer = { sessionId: sid, challenge: 'blink', publicKey: V.b64encode(channel.publicKey), keyProof: 'x', expiresIn: 120 };
    ok('a channel is NOT opened while the key proof cannot be verified', (await throws(() => V.openChannel(answer)))?.message === 'KEY_PROOF_UNAVAILABLE');
    ok('malformed answers are refused first', (await throws(() => V.openChannel({ ...answer, sessionId: 'x' })))?.message === 'BAD_SESSION');
    ok('a public key that is not an uncompressed point is refused', (await throws(() => V.openChannel({ ...answer, publicKey: V.b64encode(new Uint8Array(65)) })))?.message === 'BAD_SESSION');

    return {
      res,
      fixture: { note: 'TEST FIXTURE ONLY: a throwaway key pair made inside the test; it protects nothing and is not used anywhere.', sessionId: sid, privateKeyPkcs8: V.b64encode(new Uint8Array(kp.privateKey)), publicKey: V.b64encode(channel.publicKey), sealedFrames: sealed, plaintextHex: frames.map(hex) },
    };
  });
  let fail = 0;
  for (const r of out.res) { console.log(r.c ? 'PASS' : 'FAIL', r.n, r.c ? '' : '— ' + r.x); if (!r.c) fail++; }
  if (process.env.FIXTURE_OUT) { fs.writeFileSync(process.env.FIXTURE_OUT, JSON.stringify(out.fixture, null, 2) + '\n'); console.log('fixture written'); }
  await b.close(); srv.close();
  process.exit(fail ? 1 : 0);
})();
