// hmmly-keys v0.3.0 in the browser: W1 (64 MiB, below current) and W7 (current) vectors straight from design-b1.md,
// needs_rewrap flags, and the time of a wrap / unwrap at 128 MiB in headless Chromium (desktop-class, NOT a phone).
const { chromium } = require('playwright');
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = require('path').resolve(__dirname, '../../ui');
const doc = fs.readFileSync(process.env.HMMLY_KEYS_DESIGN_B1 || 'hk3/docs/design-b1.md', 'utf8');
const blob = id => doc.match(new RegExp('\\| ' + id + ' \\|.*?`(hw1:[^`]+)` \\|'))[1];
const W1 = blob('W1'), W7 = blob('W7');
const srv = http.createServer((q, r) => {
  const f = path.join(ROOT, decodeURIComponent(q.url.split('?')[0]));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { r.writeHead(404); return r.end(); }
  const ext = path.extname(f);
  r.writeHead(200, { 'content-type': ext === '.wasm' ? 'application/wasm' : ext === '.js' ? 'application/javascript' : 'text/plain' });
  fs.createReadStream(f).pipe(r);
}).listen(8771);
(async () => {
  const b = await chromium.launch(); const p = await (await b.newContext()).newPage();
  p.on('pageerror', e => console.log('PAGEERROR', String(e).slice(0, 300)));
  await p.goto('http://127.0.0.1:8771/scripts/keys-client/VERSION');
  const out = await p.evaluate(async ({ W1, W7 }) => {
    const res = []; const ok = (n, c, x = '') => res.push({ n, c: !!c, x: String(x).slice(0, 140) });
    const K = await import('/scripts/keys-client/hmmly_keys_wasm.js'); await K.default();
    const enc = s => new TextEncoder().encode(s);
    const ek = new Uint8Array(64).map((_, i) => i), pk = new Uint8Array(138).map((_, i) => i + 1);
    const pw = enc('correct horse battery staple');
    ok('W1 (64 MiB, 3) needs a re-wrap', K.blob_needs_rewrap(W1) === true);
    ok('W7 (128 MiB, 3, current) needs no re-wrap', K.blob_needs_rewrap(W7) === false);
    const u1 = K.unwrap_private_key(W1, pw, ek, 'alice-id'), u7 = K.unwrap_private_key(W7, pw, ek, 'alice-id');
    ok('W1 still unwraps to the original key', u1.length === 138 && u1.every((v, i) => v === pk[i]));
    ok('W7 unwraps to the original key', u7.length === 138 && u7.every((v, i) => v === pk[i]));
    let t0 = performance.now(); const w = K.wrap_private_key(pk, pw, ek, 'alice-id'); const tw = performance.now() - t0;
    ok('a new wrap is current (no re-wrap needed)', K.blob_needs_rewrap(w) === false);
    t0 = performance.now(); K.unwrap_private_key(w, pw, ek, 'alice-id'); const tu = performance.now() - t0;
    return { res, tw: Math.round(tw), tu: Math.round(tu) };
  }, { W1, W7 });
  let f = 0; for (const x of out.res) { console.log((x.c ? 'PASS ' : 'FAIL ') + x.n + (x.c ? '' : '  ' + x.x)); if (!x.c) f++; }
  console.log(`time at 128 MiB / 3 passes in headless Chromium on this machine: wrap ${out.tw} ms, unwrap ${out.tu} ms`);
  console.log(f ? f + ' FAILED' : 'ALL PASSED'); await b.close(); srv.close(); process.exit(f ? 1 : 0);
})().catch(e => { console.error('HARNESS ERROR', e); srv.close(); process.exit(2); });
