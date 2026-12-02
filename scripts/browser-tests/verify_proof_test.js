// Browser test of the key proof check in ui/scripts/lib/verify-channel.js: REAL attestation tokens made by the real
// issuer (cargo example attest_fixture, regenerated on every run, nothing committed), checked with WebCrypto Ed25519
// against the pinned public key. A valid proof opens the channel; every other kind of token or mismatch is refused.
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path'), { execSync } = require('child_process');
const ROOT = path.resolve(__dirname, '../../ui');
const fx = JSON.parse(execSync('cargo run -q -p bbn-auth --example attest_fixture', { cwd: path.resolve(__dirname, '../../services'), encoding: 'utf8', maxBuffer: 1 << 24 }));
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8771);

(async () => {
  const b = await chromium.launch(); const page = await (await b.newContext()).newPage();
  page.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await page.goto('http://127.0.0.1:8771/scripts/keys-client/VERSION');
  const payloadOf = (t) => JSON.parse(Buffer.from(t.split('.')[1], 'base64url').toString());
  const { iat, exp } = payloadOf(fx.tokens.valid);
  const res = await page.evaluate(async ({ fx }) => {
    const out = []; const ok = (n, c, x = '') => out.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const V = await import('/scripts/lib/verify-channel.js');
    const setPin = (content) => { document.querySelectorAll('meta[name="verification-keys"]').forEach(m => m.remove()); if (content !== null) { const m = document.createElement('meta'); m.name = 'verification-keys'; m.content = content; document.head.append(m); } };
    const answer = (token, over = {}) => ({ sessionId: fx.sessionId, challenge: fx.challenge, publicKey: fx.publicKey, keyProof: token, expiresIn: 120, ...over });
    const msg = async (a) => { try { await V.openChannel(a); return 'OPENED'; } catch (e) { return e.message; } };
    const flip = (t, part) => { const p = t.split('.'); const c = p[part]; p[part] = c.slice(0, 5) + (c[5] === 'A' ? 'B' : 'A') + c.slice(6); return p.join('.'); };

    setPin(null);
    ok('no pinned key: no channel (KEY_PROOF_UNAVAILABLE)', (await msg(answer(fx.tokens.valid))) === 'KEY_PROOF_UNAVAILABLE');
    setPin(fx.publicKeys);
    const ch = await V.openChannel(answer(fx.tokens.valid));
    ok('a valid proof opens the channel', ch.sessionId === fx.sessionId && ch.challenge === 'blink' && ch.publicKey.length === 65);

    ok('a proof for ANOTHER session is refused', (await msg(answer(fx.tokens.otherSession))) === 'BAD_KEY_PROOF');
    ok('a proof for another challenge is refused', (await msg(answer(fx.tokens.otherChallenge))) === 'BAD_KEY_PROOF');
    ok('a proof for another KEY is refused (the substituted key attack)', (await msg(answer(fx.tokens.otherKey))) === 'BAD_KEY_PROOF');
    ok('a proof made for the authority is no key proof', (await msg(answer(fx.tokens.forAuthority))) === 'BAD_KEY_PROOF');
    ok('a pass is no key proof', (await msg(answer(fx.tokens.pass))) === 'BAD_KEY_PROOF');
    ok('a proof signed by somebody else is refused', (await msg(answer(fx.tokens.strangerSigned))) === 'BAD_KEY_PROOF');
    ok('a tampered payload is refused', (await msg(answer(flip(fx.tokens.valid, 1)))) === 'BAD_KEY_PROOF');
    ok('a tampered signature is refused', (await msg(answer(flip(fx.tokens.valid, 2)))) === 'BAD_KEY_PROOF');
    ok('a tampered header is refused', (await msg(answer(flip(fx.tokens.valid, 0)))) === 'BAD_KEY_PROOF');
    const [h, p] = fx.tokens.valid.split('.');
    const none = btoa(JSON.stringify({ alg: 'none', typ: 'hmmly-attestation+jwt', kid: 'verification' })).replace(/=+$/, '');
    ok('alg none without a signature is refused', (await msg(answer(`${none}.${p}.`))) === 'BAD_KEY_PROOF');
    ok('a missing or malformed proof is refused', (await msg(answer(''))) === 'BAD_KEY_PROOF' && (await msg(answer('a.b'))) === 'BAD_KEY_PROOF' && (await msg(answer('not a token at all'))) === 'BAD_KEY_PROOF');

    // the ANSWER must agree with what the proof names
    ok('another session id in the answer is refused', (await msg(answer(fx.tokens.valid, { sessionId: '0f1e2d3c4b5a69788796a5b4c3d2e1f0' }))) === 'BAD_KEY_PROOF');
    ok('another challenge in the answer is refused', (await msg(answer(fx.tokens.valid, { challenge: 'both_palms' }))) === 'BAD_KEY_PROOF');
    ok('another public key in the answer is refused', (await msg(answer(fx.tokens.valid, { publicKey: fx.otherPublicKey }))) === 'BAD_KEY_PROOF');

    // pins
    const stranger = fx.publicKeys.replace(/:.*/, ':' + btoa(String.fromCharCode(...new Uint8Array(32).fill(5))));
    setPin(stranger);
    ok('a different pinned key refuses the proof', (await msg(answer(fx.tokens.valid))) === 'BAD_KEY_PROOF');
    setPin('other:' + fx.publicKeys.split(':')[1]);
    ok('a key pinned under another key id does not verify', (await msg(answer(fx.tokens.valid))) === 'BAD_KEY_PROOF');
    setPin(fx.publicKeys);
    return out;
  }, { fx });
  // time: the proof is valid between iat and exp (5 s leeway)
  const timed = async (seconds) => {
    await page.clock.install();
    await page.clock.setFixedTime(new Date(seconds * 1000));
    return page.evaluate(async ({ fx }) => {
      const V = await import('/scripts/lib/verify-channel.js');
      try { await V.openChannel({ sessionId: fx.sessionId, challenge: fx.challenge, publicKey: fx.publicKey, keyProof: fx.tokens.valid, expiresIn: 120 }); return 'OPENED'; } catch (e) { return e.message; }
    }, { fx });
  };
  res.push({ n: 'valid right after it was issued', c: (await timed(iat + 1)) === 'OPENED', x: '' });
  res.push({ n: 'valid until it expires', c: (await timed(exp - 1)) === 'OPENED', x: '' });
  res.push({ n: 'refused once it has expired', c: (await timed(exp + 30)) === 'BAD_KEY_PROOF', x: '' });
  res.push({ n: 'refused when issued in the future', c: (await timed(iat - 120)) === 'BAD_KEY_PROOF', x: '' });
  let fail = 0;
  for (const r of res) { console.log(r.c ? 'PASS' : 'FAIL', r.n, r.c ? '' : '— ' + r.x); if (!r.c) fail++; }
  await b.close(); srv.close();
  process.exit(fail ? 1 : 0);
})();
