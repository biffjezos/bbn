// The live camera flow of the "Verify identity" modal (real server binary + stub gateway + fake camera).
// The verification service and the crypto module are stubbed with page.route: /api/verify/* answers are canned and
// verify-channel.js is replaced by a stub that records what it was asked to seal.
const { chromium } = require('playwright');
const http = require('http'), path = require('path'), crypto = require('crypto');
const { spawn } = require('child_process');
const ROOT = path.resolve(__dirname, '../..');
const BIN = process.env.SERVER_BIN || '/tmp/claude-0/target-c/debug/server';
const GW = 9107, SRV = 8097;
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');

const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
function jwt(claims) {
  const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' }), p = b64({ iat: now, exp: now + 600, tv: 1, ...claims });
  return `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), KP.privateKey).toString('base64url')}`;
}
const gw = http.createServer((q, r) => {
  q.resume(); q.on('end', () => {
    r.writeHead(200, { 'content-type': 'application/json' });
    const u = q.url.split('?')[0];
    r.end(JSON.stringify(u === '/api/auth/status' ? { mode: global.APP_MODE || 'open' }
      : u === '/api/auth/login/finish' ? { token: jwt({ sub: '65f000000000000000000001', role: 'user', tier: 'regular', account_type: 'user' }), nickname: 'Biff', sex: 'm' }
      : { ok: true }));
  });
}).listen(GW);

const STUB = `
export const MIN_FRAMES = 5, MAX_FRAMES = 24;
export async function openChannel(answer) {
  if (window.__openThrow) throw new Error(window.__openThrow);
  return { sessionId: answer.sessionId, challenge: answer.challenge, publicKey: answer.publicKey };
}
export async function sealFrames(channel, jpegs) {
  const info = { count: jpegs.length, sizes: [], magic: [], dims: [], hashes: [], last: Array.from(jpegs[jpegs.length - 1]), at: performance.now() };
  for (const j of jpegs) {
    info.sizes.push(j.length);
    let h = 2166136261; for (const x of j) h = Math.imul(h ^ x, 16777619) >>> 0; info.hashes.push(h);
    info.magic.push(j[0] === 0xFF && j[1] === 0xD8);
    const bmp = await createImageBitmap(new Blob([j], { type: 'image/jpeg' }));
    info.dims.push([bmp.width, bmp.height]); bmp.close();
  }
  window.__sealed = info;
  return jpegs.map(() => 'AAAA');
}`;

const MSG = {
  denied: 'Camera access was denied', unsupported: 'cannot access a camera', unavailable: 'not available right now',
  expired: 'check expired', generic: 'did not work', wait: 'Please wait', tryAgain: 'Try again',
  no_hand: 'could not see your hand', wrong_pose: 'not the requested pose', no_face: 'could not see your face',
  no_blink: 'did not see you blink', static: 'picture did not change',
};

(async () => {
  const srv = spawn(BIN, [], { env: { ...process.env, USER_TOKEN_PUBLIC_KEYS: `k1:${PUB}`, GATEWAY_URL: `http://127.0.0.1:${GW}`, GATEWAY_ALLOWED_HOST: '127.0.0.1', PORT: String(SRV), CSP_MODE: 'enforce',
    STATIC_DIR: `${ROOT}/ui`, TEMPLATES_DIR: `${ROOT}/services/server/templates`, I18N_DIR: `${ROOT}/i18n` }, stdio: 'ignore' });
  await new Promise(r => setTimeout(r, 2500));
  const base = `http://127.0.0.1:${SRV}`;
  const b = await chromium.launch({ args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] });
  let f = 0;
  const check = (n, ok, info = '') => { console.log((ok ? 'PASS ' : 'FAIL ') + n + (info ? '  ' + info : '')); if (!ok) f++; };

  // Opens a page with canned answers; `canned` can be changed between runs.
  async function open(opts = {}) {
    const ctx = await b.newContext({ serviceWorkers: 'block', permissions: opts.noCamera ? [] : ['camera'] });
    const page = await ctx.newPage();
    const s = { sessions: 0, frameRequests: 0, trackStateAtFrames: null, frameBody: null, session: { status: 200, body: { sessionId: 'a'.repeat(32), challenge: 'both_palms', publicKey: 'k', keyProof: 'p', expiresIn: 60 } },
      frames: { status: 200, body: { passed: false, reason: 'no_hand' } }, logs: [], csp: [], mode: opts.mode, verifyCalls: [], verification: { status: 200, body: { verified: true } }, me: opts.me || { nickname: 'Biff', sex: 'm', age: 30, accountType: 'user', verified: false } };
    let pump = null;
    if (opts.fast) {
      // Playwright's clock: the 8 s / 3 s countdowns run 5x faster, with no hook in the production code.
      await page.clock.install();
      await page.clock.resume();
      pump = setInterval(() => page.clock.fastForward(500).catch(() => {}), 100);
      ctx.on('close', () => clearInterval(pump));
    }
    await page.route('**/api/config/client', r => s.mode ? r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ipLocationFallback: false, verificationMode: s.mode }) }) : r.fallback());
    await page.route('**/api/users/me', r => r.request().method() === 'GET' ? r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(s.me) }) : r.fallback());
    await page.route('**/api/auth/verification', r => { s.verifyCalls.push(r.request().postDataJSON()); r.fulfill({ status: s.verification.status, contentType: 'application/json', body: JSON.stringify(s.verification.body) }); });
    page.on('console', m => s.logs.push(m.text()));
    await page.addInitScript(() => {
      window.__csp = [];
      document.addEventListener('securitypolicyviolation', e => window.__csp.push(e.violatedDirective));
      window.__gum = [];
      window.__tracks = [];
      if (navigator.mediaDevices?.getUserMedia) {
        const orig = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
        navigator.mediaDevices.getUserMedia = async (c) => { window.__gum.push(JSON.stringify(c)); const st = await orig(c); window.__tracks.push(...st.getTracks()); return st; };
      }
    });
    if (opts.noGum) await page.addInitScript(() => { Object.defineProperty(navigator, 'mediaDevices', { value: undefined, configurable: true }); });
    if (opts.gumError) await page.addInitScript((name) => { navigator.mediaDevices.getUserMedia = async () => { throw new DOMException('x', name); }; }, opts.gumError);
    // Several cameras: a dead one delivers no picture at all (a track generator nobody writes to), like a phone
    // that is linked as a webcam but not connected.
    if (opts.cams) await page.addInitScript((cams) => {
      const md = navigator.mediaDevices, orig = md.getUserMedia.bind(md);
      window.__gumCalls = [];
      md.enumerateDevices = async () => cams.map(c => ({ kind: 'videoinput', deviceId: c.id, label: c.label || '' }));
      md.getUserMedia = async (c) => {
        window.__gumCalls.push(JSON.stringify(c));
        const cam = cams.find(x => x.id === (c.video.deviceId?.exact || cams[0].id));
        if (cam.hang) {   // never answers on its own; the test resolves it late, like Windows after the phone app is closed
          return new Promise((resolve) => { window.__resolveHung = async () => { const st = await orig({ video: true, audio: false }); resolve(st); return st.getTracks(); }; });
        }
        if (cam.dead) { const tr = new MediaStreamTrackGenerator({ kind: 'video' }); window.__tracks.push(tr); return new MediaStream([tr]); }
        return orig({ video: true, audio: false });
      };
    }, opts.cams);
    await page.route('**/scripts/lib/verify-channel.js', r => r.fulfill({ contentType: 'text/javascript', body: STUB }));
    await page.route('**/api/verify/session', r => {
      s.sessions++;
      const h = s.session.retryAfter ? { 'Retry-After': String(s.session.retryAfter) } : {};
      r.fulfill({ status: s.session.status, contentType: 'application/json', headers: h, body: JSON.stringify(s.session.body) });
    });
    await page.route('**/api/verify/frames', async r => {
      s.frameRequests++;
      s.frameBody = r.request().postDataJSON();
      s.trackStateAtFrames = await page.evaluate(() => window.__tracks.map(t => t.readyState));
      r.fulfill({ status: s.frames.status, contentType: 'application/json', body: JSON.stringify(s.frames.body) });
    });
    await page.goto(base + '/');
    await page.waitForFunction(() => window.bootstrap && document.getElementById('verifyStartBtn'), null, { timeout: 15000 });
    await page.waitForTimeout(800);
    return { ctx, page, s };
  }
  const openModal = async (page) => {
    await page.evaluate(() => bootstrap.Modal.getOrCreateInstance(document.getElementById('verifyModal')).show());
    await page.waitForSelector('#verifyModal.show');
  };
  const closeModal = async (page) => {
    await page.evaluate(() => bootstrap.Modal.getOrCreateInstance(document.getElementById('verifyModal')).hide());
    await page.waitForSelector('#verifyModal:not(.show)', { state: 'attached' });
    await page.waitForTimeout(600);   // Bootstrap ignores show() while the fade-out is still running
  };
  const status = (page) => page.locator('#verifyStatus').innerText();
  const startState = (page) => page.evaluate(() => { const b = document.getElementById('verifyStartBtn'); return { disabled: b.disabled, text: b.textContent.trim() }; });
  const waitStatus = (page, text, timeout = 20000) => page.waitForFunction((x) => document.getElementById('verifyStatus').textContent.includes(x), text, { timeout })
    .catch(async (e) => { console.log('  (waiting for "' + text + '", status is "' + await status(page) + '")'); throw e; });

  try {
    // 1. no getUserMedia: unsupported message, Start stays disabled
    {
      const { ctx, page, s } = await open({ noGum: true });
      await openModal(page);
      const st = await startState(page);
      check('no getUserMedia: Start disabled with the unsupported message', st.disabled && (await status(page)).includes(MSG.unsupported));
      await page.locator('#verifyStartBtn').click({ force: true }).catch(() => {});
      check('no getUserMedia: no session requested', s.sessions === 0);
      await ctx.close();
    }
    // 2. camera errors
    for (const [name, text] of [['NotAllowedError', MSG.denied], ['NotFoundError', 'No camera was found'], ['OverconstrainedError', 'No camera was found'], ['AbortError', 'camera could not be started']]) {
      const { ctx, page, s } = await open({ gumError: name });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, text, 5000).catch(() => {});
      const st = await startState(page);
      check(`${name}: message shown, Try again offered, no session`, (await status(page)).includes(text) && !st.disabled && st.text === MSG.tryAgain && s.sessions === 0, await status(page));
      await ctx.close();
    }
    // 3. pass path, with the capture checks
    let lookStraightSeen = null;
    {
      const { ctx, page, s } = await open();
      s.frames.body = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATTEST-1' };
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      lookStraightSeen = null;
      page.waitForFunction(() => document.getElementById('verifyStatus').textContent.includes('look straight at the camera'), null, { timeout: 30000, polling: 20 })
        .then(async () => { lookStraightSeen = await page.evaluate(() => window.__tracks.map(t => t.readyState)); }).catch(() => {});
      const gum = await page.evaluate(() => window.__gum);
      check('camera asked with video only, user-facing, 640x480 ideal', gum.length === 1 && /"audio":false/.test(gum[0]) && /"facingMode":"user"/.test(gum[0]) && /"ideal":640/.test(gum[0]) && /"ideal":480/.test(gum[0]), gum[0]);
      check('pose text is the one of the server challenge', (await page.locator('#verifyPoseText').innerText()).includes('both open palms'));
      const vis = await page.evaluate(() => ({ preview: !document.getElementById('verifyPreview').classList.contains('d-none'), mirror: document.getElementById('verifyVideo').classList.contains('u-mirror'), muted: document.getElementById('verifyVideo').muted, stream: !!document.getElementById('verifyVideo').srcObject }));
      check('preview visible, mirrored by class, muted', vis.preview && vis.mirror && vis.muted && vis.stream);
      const seen = new Set();
      const t0 = Date.now();
      while (Date.now() - t0 < 12000 && !(await status(page)).includes('Hold the pose')) { seen.add((await status(page)).trim()); await page.waitForTimeout(100); }
      check('countdown 8 ... 1 shown (about 8 s)', [8, 7, 6, 5, 4, 3, 2, 1].every(n => seen.has('Get ready… ' + n)) && Date.now() - t0 >= 7000, [...seen].join(' | '));
      check('pose text still visible during the capture, privacy text hidden', !(await page.locator('#verifyPose').evaluate(e => e.classList.contains('d-none'))) && (await page.locator('#verifyPoseText').innerText()).includes('both open palms') && await page.locator('#verifyPrivacy').evaluate(e => e.classList.contains('d-none')));
      const seen2 = new Set();
      const tHold = Date.now();
      while (Date.now() - tHold < 8000 && !(await page.evaluate(() => window.__sealed))) { seen2.add((await status(page)).trim()); await page.waitForTimeout(100); }
      check('look-straight countdown 3, 2, 1 shown', [3, 2, 1].every(n => seen2.has('Now look straight at the camera ' + n)), [...seen2].join(' | '));
      await page.waitForFunction(() => window.__sealed, null, { timeout: 8000 });
      const capMs = Date.now() - tHold;
      const sealed = await page.evaluate(() => window.__sealed);
      check('23 frames sealed (22 + headshot)', sealed.count === 23, String(sealed.count));
      check('last frame is a real JPEG, distinct from the others', sealed.magic[22] === true && !sealed.hashes.slice(0, 22).includes(sealed.hashes[22]), String(sealed.hashes[22]));
      check('"look straight" status shown while the camera was still running', !!lookStraightSeen && lookStraightSeen.length > 0 && lookStraightSeen.every(x => x === 'live'), JSON.stringify(lookStraightSeen));
      check('all frames are JPEGs (FF D8)', sealed.magic.every(Boolean));
      check('frames <= 150 KB', Math.max(...sealed.sizes) <= 150 * 1024, 'max ' + Math.max(...sealed.sizes));
      check('frames <= 640 px wide, < 1.1 MP, < 2048 a side', sealed.dims.every(([w, h]) => w > 0 && h > 0 && w <= 640 && w * h < 1.1e6 && w < 2048 && h < 2048), JSON.stringify(sealed.dims[0]));
      check('capture (22 frames at 100 ms) plus the countdown: at least the 2.2 s of the capture itself, and not absurdly long (the test pumps the clock 5x)', capMs >= 2200 && capMs <= 9000, capMs + ' ms');
      await page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 5000 });
      check('camera track ended BEFORE the frames request', s.trackStateAtFrames && s.trackStateAtFrames.length > 0 && s.trackStateAtFrames.every(x => x === 'ended'), JSON.stringify(s.trackStateAtFrames));
      check('frames request carries the session and 23 sealed frames', s.frameBody && s.frameBody.sessionId === 'a'.repeat(32) && s.frameBody.frames.length === 23);
      const ok = await page.evaluate(() => ({ submit: !document.getElementById('regSubmitBtn').disabled, verified: !document.getElementById('regVerified').classList.contains('d-none'),
        success: getComputedStyle(document.getElementById('verifySuccess')).display !== 'none', actionsHidden: document.getElementById('verifyActions').classList.contains('d-none'),
        poseHidden: document.getElementById('verifyPose').classList.contains('d-none'), previewHidden: document.getElementById('verifyPreview').classList.contains('d-none'), src: !!document.getElementById('verifyVideo').srcObject,
        storage: localStorage.length + sessionStorage.length, imgs: document.querySelectorAll('#verifyModal img').length }));
      check('pass: setVerified called (Create Account enabled), green alert visible, start area hidden', ok.submit && ok.verified && ok.success && ok.actionsHidden && ok.poseHidden);
      check('pass: preview hidden, no stream, nothing in storage, no images in the DOM', ok.previewHidden && !ok.src && ok.imgs === 0, JSON.stringify(ok));
      check('no log mentions the attestation or frames', !s.logs.some(l => /ATTEST-1|AAAA|verify\/(session|frames)/.test(l)), s.logs.filter(l => /verify/.test(l)).join(' | '));
      check('no CSP violations', (await page.evaluate(() => window.__csp)).length === 0 && !s.logs.some(l => /Content Security Policy/i.test(l)));
      // headshot: handed over once, equals the last sealed frame, survives closing the modal after the pass
      await closeModal(page);
      await page.waitForTimeout(300);
      const hs = await page.evaluate(async () => {
        const v = await import('/scripts/lib/verify.js');
        const a = v.takeHeadshot(), b = v.takeHeadshot();
        return { a: a && Array.from(a), b };
      });
      check('headshot survives closing the modal after a pass and equals the last sealed frame', !!hs.a && JSON.stringify(hs.a) === JSON.stringify(sealed.last));
      check('second takeHeadshot() returns null', hs.b === null);
      await ctx.close();
    }
    // 3b. the headshot is cleared by a failed check, an aborted run and resetVerified()
    {
      const pending = (page) => page.evaluate(async () => { const v = await import('/scripts/lib/verify.js'); const x = v.takeHeadshot(); return !!x; });
      // failed check
      let { ctx, page, s } = await open({ fast: true });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, MSG.no_hand, 15000);
      check('headshot cleared after a failed check', !(await pending(page)));
      await ctx.close();
      // aborted run: closed right after the headshot was captured, before the answer arrives
      ({ ctx, page, s } = await open({ fast: true }));
      await page.route('**/api/verify/frames', async r => { await new Promise(x => setTimeout(x, 2500)); r.fulfill({ status: 200, contentType: 'application/json', body: '{"passed":false,"reason":"no_hand"}' }); });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Checking', 15000);
      await closeModal(page);
      check('headshot cleared after an aborted run', !(await pending(page)));
      await ctx.close();
      // resetVerified()
      ({ ctx, page, s } = await open({ fast: true }));
      s.frames.body = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATTEST-2' };
      await openModal(page);
      await page.click('#verifyStartBtn');
      await page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 20000 });
      await page.evaluate(async () => { (await import('/scripts/lib/verify.js')).resetVerified(); });
      check('headshot cleared by resetVerified()', !(await pending(page)));
      await ctx.close();
    }
    // 3d. a passed check is held for 15 minutes only: then the proof and the headshot are dropped and the form locks again
    {
      const pending = (pg) => pg.evaluate(async () => { const v = await import('/scripts/lib/verify.js'); return !!v.takeHeadshot(); });
      const { ctx, page, s } = await open();
      await page.clock.install();
      await page.clock.resume();     // time flows as usual; fastForward jumps ahead later
      s.frames.body = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATTEST-HOLD' };
      await openModal(page);
      await page.click('#verifyStartBtn');
      await page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 20000 });
      const held = () => page.evaluate(async () => { const v = await import('/scripts/lib/verify.js'); return { attestation: v.getAttestation(), submitDisabled: document.getElementById('regSubmitBtn').disabled }; });
      check('a pass unlocks registration', (await held()).attestation === 'ATTEST-HOLD' && (await held()).submitDisabled === false);
      await page.clock.fastForward(14 * 60 * 1000);
      check('after 14 minutes the pass is still held', (await held()).attestation === 'ATTEST-HOLD');
      await page.clock.fastForward(2 * 60 * 1000);
      const after = await held();
      check('after 16 minutes the proof is dropped and registration is locked again', after.attestation === '' && after.submitDisabled === true);
      check('after 16 minutes the headshot is gone too', !(await pending(page)));
      await ctx.close();
    }
    // 3c. storeHeadshotAfterRegistration
    {
      const SEALED = 'SEALED-TEXT-XYZ123';
      const run = async (label, { putStatus = 200, stubThrows = false, withHeadshot = true }) => {
        const { ctx, page, s } = await open({ fast: true });
        const puts = [];
        await page.route('**/api/verify/headshot', r => { puts.push(r.request().postDataJSON()); r.fulfill({ status: putStatus, contentType: 'application/json', body: '{}' }); });
        s.frames.body = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATTEST-3' };
        if (withHeadshot) {
          await openModal(page);
          await page.click('#verifyStartBtn');
          await page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 20000 });
          await closeModal(page);
        }
        await page.evaluate((throws) => {
          window.__stubSeen = null;
          window.BBNCrypto = { sealHeadshot: async (bytes) => { window.__stubSeen = { bytes, copy: Array.from(bytes) }; if (throws) throw new Error('stub boom ' + Array.from(bytes.slice(0, 4)).join(',')); return 'SEALED-TEXT-XYZ123'; } };
        }, stubThrows);
        s.logs.length = 0;
        const res = await page.evaluate(async () => { try { await (await import('/scripts/lib/verify.js')).storeHeadshotAfterRegistration(); return 'ok'; } catch (e) { return 'threw'; } });
        await page.waitForTimeout(200);
        const seen = await page.evaluate(() => window.__stubSeen && { copy: window.__stubSeen.copy.length, zero: Array.from(window.__stubSeen.bytes).every(x => x === 0), jpeg: window.__stubSeen.copy[0] === 0xFF && window.__stubSeen.copy[1] === 0xD8 });
        return { res, puts, seen, logs: s.logs.slice(), ctx };
      };
      let r = await run('ok', {});
      check('store: PUT body is exactly {sealed} with the stub text', r.puts.length === 1 && JSON.stringify(r.puts[0]) === JSON.stringify({ sealed: SEALED }), JSON.stringify(r.puts));
      check('store: sealed bytes were a JPEG and are zero-filled afterwards', r.seen && r.seen.jpeg && r.seen.zero);
      check('store: nothing logged on success', !r.logs.some(l => /headshot|SEALED/.test(l)));
      await r.ctx.close();
      r = await run('put500', { putStatus: 500 });
      check('store: PUT 500 -> resolves, only the bare warning logged, bytes zero-filled', r.res === 'ok' && r.seen && r.seen.zero && r.logs.filter(l => /headshot/.test(l)).join('|') === '[Verify] headshot not stored' && !r.logs.some(l => /SEALED|255,216|stub boom/.test(l)), r.logs.join(' | '));
      await r.ctx.close();
      r = await run('throws', { stubThrows: true });
      check('store: stub throws -> resolves, only the bare warning logged, no PUT, bytes zero-filled', r.res === 'ok' && r.puts.length === 0 && r.seen && r.seen.zero && r.logs.filter(l => /headshot|boom/.test(l)).join('|') === '[Verify] headshot not stored' && !r.logs.some(l => /SEALED|255,216|stub boom/.test(l)), r.logs.join(' | '));
      await r.ctx.close();
      r = await run('none', { withHeadshot: false });
      check('store: no pending headshot -> no seal, no request', r.res === 'ok' && r.puts.length === 0 && r.seen === null);
      await r.ctx.close();
    }
    // 4. failures by reason, one page: each shows its message, a new Start opens a new session
    {
      const { ctx, page, s } = await open({ fast: true });
      await openModal(page);
      let starts = 0;
      for (const [reason, text] of [['no_hand', MSG.no_hand], ['wrong_pose', MSG.wrong_pose], ['no_face', MSG.no_face], ['no_blink', MSG.no_blink], ['static', MSG.static], ['bad_image', MSG.generic], ['too_few_frames', MSG.generic]]) {
        s.frames.body = { passed: false, reason };
        await page.evaluate(() => { window.__sealed = null; });
        await page.click('#verifyStartBtn'); starts++;
        await waitStatus(page, text, 15000).catch(() => {});
        const st = await startState(page);
        check(`reason ${reason}: message, Try again enabled, new session (${s.sessions}/${starts})`, (await status(page)).includes(text) && !st.disabled && st.text === MSG.tryAgain && s.sessions === starts, await status(page));
      }
      await ctx.close();
    }
    // 5. errors from the session and frames calls
    for (const [label, where, answer, text, waits] of [
      ['429 on session', 'session', { status: 429, body: { error: 'Too many requests.' }, retryAfter: 3 }, MSG.wait, true],
      ['503 BUSY on session', 'session', { status: 503, body: { code: 'BUSY', retryAfter: 3 } }, MSG.wait, true],
      ['SESSION_GONE on frames', 'frames', { status: 404, body: { code: 'SESSION_GONE', error: 'gone' } }, MSG.expired, false],
      ['FRAMES_REJECTED on frames', 'frames', { status: 400, body: { code: 'FRAMES_REJECTED', error: 'no' } }, MSG.generic, false],
      ['500 on frames', 'frames', { status: 500, body: { error: 'boom' } }, MSG.generic, false],
    ]) {
      const { ctx, page, s } = await open({ fast: !waits });
      s[where] = answer;
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, text, 15000).catch(() => {});
      const st = await startState(page);
      if (waits) {
        check(`${label}: wait message, Start disabled during the wait, no frames`, (await status(page)).includes(MSG.wait) && st.disabled && s.frameRequests === 0, await status(page));
        const tracks = await page.evaluate(() => window.__tracks.map(t => t.readyState));
        check(`${label}: camera stopped`, tracks.every(x => x === 'ended'));
        await page.waitForFunction(() => !document.getElementById('verifyStartBtn').disabled, null, { timeout: 8000 });
        check(`${label}: Start enabled after the wait as Try again`, (await startState(page)).text === MSG.tryAgain);
      } else {
        check(`${label}: message and Try again`, (await status(page)).includes(text) && !st.disabled && st.text === MSG.tryAgain, await status(page));
      }
      await ctx.close();
    }
    // 5b. an hourly allowance that is used up: the REAL wait is told (in minutes), not the app's capped 120 seconds
    {
      const { ctx, page, s } = await open({ fast: true });
      s.session = { status: 429, body: { error: 'Too many requests.' }, retryAfter: 3000 };
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Too many tries', 15000).catch(() => {});
      const text = await status(page), st = await startState(page);
      check('429 with a 50 minute wait: says about 50 minutes (not 120 seconds), Try again enabled', text.includes('50 minutes') && !text.includes('120') && !st.disabled && st.text === MSG.tryAgain && s.frameRequests === 0, text);
      check('429 with a long wait: camera stopped', (await page.evaluate(() => window.__tracks.map(t => t.readyState))).every(x => x === 'ended'));
      await ctx.close();
    }
    // 6. key authentication pending
    {
      const { ctx, page, s } = await open();
      await page.addInitScript(() => { window.__openThrow = 'KEY_PROOF_UNAVAILABLE'; });
      await page.evaluate(() => { window.__openThrow = 'KEY_PROOF_UNAVAILABLE'; });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, MSG.unavailable, 8000).catch(() => {});
      const tracks = await page.evaluate(() => window.__tracks.map(t => t.readyState));
      check('KEY_PROOF_UNAVAILABLE: "not available right now", camera stopped, no frames', (await status(page)).includes(MSG.unavailable) && tracks.every(x => x === 'ended') && s.frameRequests === 0, await status(page));
      await ctx.close();
    }
    // 7. closing the modal during capture: camera off, nothing sent, clean idle on reopen
    {
      const { ctx, page, s } = await open();
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Hold the pose');
      await page.waitForTimeout(600);
      await closeModal(page);
      const tracks = await page.evaluate(() => window.__tracks.map(t => t.readyState));
      check('close during capture: camera tracks ended', tracks.length > 0 && tracks.every(x => x === 'ended'), JSON.stringify(tracks));
      await page.waitForTimeout(4000);
      check('close during capture: nothing sealed, no frames request', s.frameRequests === 0 && !(await page.evaluate(() => window.__sealed)));
      await openModal(page);
      const st = await startState(page);
      const clean = await page.evaluate(() => ({ preview: document.getElementById('verifyPreview').classList.contains('d-none'), pose: document.getElementById('verifyPose').classList.contains('d-none'), src: !!document.getElementById('verifyVideo').srcObject }));
      check('reopened modal is a clean idle state', !st.disabled && st.text === 'Start' && (await status(page)).trim() === '' && clean.preview && clean.pose && !clean.src);
      await ctx.close();
    }
    // 8. closing during the countdown, and a page that becomes hidden
    {
      const { ctx, page, s } = await open();
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      await closeModal(page);
      await page.waitForTimeout(4500);
      const tracks = await page.evaluate(() => window.__tracks.map(t => t.readyState));
      check('close during countdown: camera off, nothing sent', tracks.every(x => x === 'ended') && s.frameRequests === 0 && !(await page.evaluate(() => window.__sealed)));
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      await page.evaluate(() => { Object.defineProperty(document, 'hidden', { value: true, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); });
      await page.waitForTimeout(300);
      const tracks2 = await page.evaluate(() => window.__tracks.map(t => t.readyState));
      const st = await startState(page);
      check('page hidden during countdown: camera off, reset to idle', tracks2.every(x => x === 'ended') && !st.disabled && st.text === 'Start' && (await status(page)).trim() === '');
      await ctx.close();
    }
    // 9. phone layout: with the camera on, the privacy text is gone and feed, pose and status fit 390x800 without scrolling
    {
      const { ctx, page, s } = await open({ fast: true });
      await page.setViewportSize({ width: 390, height: 800 });
      await openModal(page);
      const hidden = (sel) => page.locator(sel).evaluate(e => e.classList.contains('d-none'));
      check('phone: privacy text shown before the start', !(await hidden('#verifyPrivacy')));
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      const inView = (sel) => page.locator(sel).evaluate(e => { const r = e.getBoundingClientRect(); return r.height > 0 && r.top >= 0 && r.bottom <= window.innerHeight; });
      check('phone: privacy text hidden while the camera is on', await hidden('#verifyPrivacy'));
      check('phone: video, pose text and status are all visible without scrolling', await inView('#verifyVideo') && await inView('#verifyPoseText') && await inView('#verifyStatus'));
      await waitStatus(page, MSG.no_hand, 20000);
      check('phone: privacy text back after a failed check', !(await hidden('#verifyPrivacy')));
      await ctx.close();
    }
    // 10. mode off / required / later in the registration form (read again every time the form opens)
    {
      const { ctx, page, s } = await open({ mode: 'required' });
      const reqs = [];
      page.on('request', q => { if (/auth\/register/.test(q.url())) reqs.push(q.url()); });
      const regState = () => page.evaluate(() => ({ verifyBtnHidden: document.getElementById('regVerifyBtn').classList.contains('d-none'), submitDisabled: document.getElementById('regSubmitBtn').disabled }));
      const submit = async () => {
        reqs.length = 0;
        await page.evaluate(() => { document.getElementById('registerError').classList.add('d-none'); document.getElementById('registerForm').dispatchEvent(new Event('submit', { cancelable: true })); });
        await page.waitForTimeout(500);
        return page.evaluate(() => { const e = document.getElementById('registerError'); return { shown: !e.classList.contains('d-none'), text: e.textContent }; });
      };
      const REQUIRED_TEXT = 'verify your identity before';
      for (const [mode, locked] of [['required', true], ['off', false], ['later', false], ['required', true]]) {
        s.mode = mode;
        await page.evaluate(() => bootstrap.Modal.getOrCreateInstance(document.getElementById('registerModal')).show());
        await page.waitForSelector('#registerModal.show');
        await page.waitForTimeout(700);
        const st = await regState();
        check(`mode ${mode}: Verify button ${locked ? 'shown' : 'hidden'}, Create Account ${locked ? 'locked' : 'enabled'}`, st.verifyBtnHidden === !locked && st.submitDisabled === locked, JSON.stringify(st));
        const r = await submit();
        if (locked) check(`mode ${mode}: submit without attestation is refused, nothing sent`, r.shown && r.text.includes(REQUIRED_TEXT) && reqs.length === 0, JSON.stringify(r));
        else check(`mode ${mode}: submit is not refused for a missing attestation`, !r.text.includes(REQUIRED_TEXT), JSON.stringify(r));
        await page.evaluate(() => bootstrap.Modal.getInstance(document.getElementById('registerModal')).hide());
        await page.waitForSelector('#registerModal:not(.show)', { state: 'attached' });
        await page.waitForTimeout(600);   // let the fade-out end: Bootstrap ignores show() during a transition
      }
      // the app is closed and waits for its first admin (mode "setup", no guest tokens): no camera check is asked for
      global.APP_MODE = 'setup'; s.mode = 'required';
      await page.evaluate(async () => { await (await import('/scripts/lib/app-state.js')).loadAppState(); });
      await page.evaluate(() => bootstrap.Modal.getOrCreateInstance(document.getElementById('registerModal')).show());
      await page.waitForSelector('#registerModal.show');
      await page.waitForTimeout(700);
      { const st = await regState();
        check('app in setup mode (first admin): Verify hidden, Create Account enabled, even with mode required', st.verifyBtnHidden && !st.submitDisabled, JSON.stringify(st)); }
      await page.evaluate(() => bootstrap.Modal.getInstance(document.getElementById('registerModal')).hide());
      await page.waitForSelector('#registerModal:not(.show)', { state: 'attached' });
      await page.waitForTimeout(600);
      global.APP_MODE = 'open';
      await page.evaluate(async () => { await (await import('/scripts/lib/app-state.js')).loadAppState(); });
      // the setting cannot be read: fail closed
      await page.route('**/api/config/client', r => r.fulfill({ status: 500, contentType: 'application/json', body: '{}' }));
      await page.evaluate(() => bootstrap.Modal.getOrCreateInstance(document.getElementById('registerModal')).show());
      await page.waitForSelector('#registerModal.show');
      await page.waitForTimeout(700);
      const st = await regState();
      check('config unreadable: treated as required (Verify shown, Create Account locked)', !st.verifyBtnHidden && st.submitDisabled, JSON.stringify(st));
      await ctx.close();
    }
    // 11. verify later, from the own profile page
    {
      const SEALED = 'SEALED-PROFILE';
      const PASS = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATT-PROFILE' };
      const profilePage = async (opts) => {
        const o = await open({ fast: true, ...opts });
        o.puts = [];
        await o.page.route('**/api/verify/headshot', r => { o.puts.push(r.request().postDataJSON()); r.fulfill({ status: 200, contentType: 'application/json', body: '{}' }); });
        await o.page.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
        await o.page.goto(base + (opts.url || '/profile/'));
        await o.page.waitForSelector(opts.url ? '#pubProfilePage .bbn-pub-name' : '#editNickname', { timeout: 10000 });
        await o.page.waitForFunction(() => window.bootstrap && document.getElementById('verifyStartBtn'));
        return o;
      };
      const avatar = (page) => page.evaluate(() => ({ btn: !!document.getElementById('verifyAvatarBtn'), badge: !!document.querySelector('#myAvatar [role=img], #pubAvatar [role=img]'), any: !!document.querySelector('#myAvatar') }));
      const successShown = (page) => page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 20000 });

      // a) locked account: pass -> verifyAccount, no headshot, badge, no register modal
      let { ctx, page, s, puts } = await profilePage({ mode: 'later' });
      let a = await avatar(page);
      check('profile: unverified + mode later -> avatar button, no badge', a.btn && !a.badge, JSON.stringify(a));
      check('profile: avatar button is a real button with an aria-label and a title', await page.locator('#verifyAvatarBtn').evaluate(e => e.tagName === 'BUTTON' && !!e.getAttribute('aria-label') && !!e.title));
      s.frames.body = PASS;
      // a locked account (no sealing key) cannot store the headshot, and a headshot is ALWAYS stored: so the camera
      // check does not even start; the password dialog opens instead, and the check opens once the key is unlocked
      await page.click('#verifyAvatarBtn');
      await page.waitForSelector('#lockModal.show', { timeout: 10000 });
      await page.waitForTimeout(500);
      a = await avatar(page);
      check('profile (locked account): the unlock dialog opens, not the camera; nothing handed in, no headshot', await page.evaluate(() => !document.getElementById('verifyModal').classList.contains('show')) && s.verifyCalls.length === 0 && puts.length === 0 && a.btn && !a.badge, JSON.stringify({ calls: s.verifyCalls.length, puts: puts.length, a }));
      check('profile (locked account): the dialog says the password is needed to encrypt the camera picture, not "Session Locked"', await page.evaluate(() => /Password needed/.test(document.getElementById('lockHeading').textContent) && /camera/.test(document.getElementById('lockIntro').textContent) && !/locked/i.test(document.getElementById('lockHeading').textContent)));
      await page.evaluate(() => { window.BBNCrypto = { ready: async () => {}, isUnlocked: () => true, sealHeadshot: async () => 'SEALED-PROFILE' }; bootstrap.Modal.getInstance(document.getElementById('lockModal'))?.hide(); window.dispatchEvent(new CustomEvent('bbn:unlocked')); });
      await page.waitForTimeout(600);   // the real unlock() hides the dialog first
      await page.waitForSelector('#verifyModal.show', { timeout: 10000 });
      check('profile (locked account): once unlocked the camera dialog opens by itself', true);
      await closeModal(page);
      await page.waitForTimeout(800);
      // the same page with a sealing key (as after a page change): stored, then verified
      await page.evaluate(() => { window.BBNCrypto = { ready: async () => {}, isUnlocked: () => true, sealHeadshot: async () => 'SEALED-PROFILE' }; });
      await page.click('#verifyAvatarBtn');
      await page.waitForSelector('#verifyModal.show');
      await page.click('#verifyStartBtn');
      await successShown(page);
      await page.waitForTimeout(300);
      check('profile pass: POST /auth/verification with exactly {attestation}', s.verifyCalls.length === 1 && JSON.stringify(s.verifyCalls[0]) === JSON.stringify({ attestation: 'ATT-PROFILE' }), JSON.stringify(s.verifyCalls));
      check('profile pass: the headshot was stored before the pass was handed in', puts.length === 1 && puts[0].sealed === SEALED);
      a = await avatar(page);
      check('profile pass: avatar is now the verified badge, no button', !a.btn && a.badge, JSON.stringify(a));
      check('profile pass: registration state untouched (no attestation held)', await page.evaluate(async () => (await import('/scripts/lib/verify.js')).getAttestation() === ''));
      await closeModal(page);
      await page.waitForTimeout(800);
      check('profile pass: closing does not reopen the register modal', await page.evaluate(() => !document.getElementById('registerModal')?.classList.contains('show')));
      check('profile: no log mentions the attestation, no CSP violations', !s.logs.some(l => /ATT-PROFILE/.test(l)) && (await page.evaluate(() => window.__csp)).length === 0);
      await ctx.close();

      // b) unlocked account: headshot is sealed and stored too
      ({ ctx, page, s, puts } = await profilePage({ mode: 'required' }));
      await page.evaluate(() => { window.BBNCrypto = { ready: async () => {}, isUnlocked: () => true, sealHeadshot: async () => 'SEALED-PROFILE' }; });
      s.frames.body = PASS;
      await page.click('#verifyAvatarBtn');
      await page.waitForSelector('#verifyModal.show');
      await page.click('#verifyStartBtn');
      await successShown(page);
      check('profile pass (unlocked account): headshot PUT {sealed} and then verifyAccount', puts.length === 1 && puts[0].sealed === SEALED && s.verifyCalls.length === 1, JSON.stringify(puts));
      await ctx.close();

      // c) 401: error shown, Try again starts a new session and can succeed
      ({ ctx, page, s, puts } = await profilePage({ mode: 'later' }));
      await page.evaluate(() => { window.BBNCrypto = { ready: async () => {}, isUnlocked: () => true, sealHeadshot: async () => 'SEALED-PROFILE' }; });
      s.frames.body = PASS;
      s.verification = { status: 401, body: { code: 'ATTESTATION_INVALID', error: 'invalid' } };
      await page.click('#verifyAvatarBtn');
      await page.waitForSelector('#verifyModal.show');
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'could not be saved', 20000);
      let st = await startState(page);
      a = await avatar(page);
      check('profile 401: translated error, Try again enabled, still the button, success not shown', !st.disabled && st.text === MSG.tryAgain && a.btn && !a.badge && await page.locator('#verifySuccess').evaluate(e => e.classList.contains('d-none')));
      check('profile 401: camera is off', (await page.evaluate(() => window.__tracks.map(t => t.readyState))).every(x => x === 'ended'));
      s.verification = { status: 200, body: { verified: true } };
      await page.click('#verifyStartBtn');
      await successShown(page);
      a = await avatar(page);
      check('profile 401 then retry: a new session was used and the badge shows', s.sessions === 2 && s.verifyCalls.length === 2 && !a.btn && a.badge, `sessions ${s.sessions}`);
      await ctx.close();

      // d) verified account / mode off
      for (const [label, mode, verified, want] of [['verified + required', 'required', true, { btn: false, badge: true }], ['verified + later', 'later', true, { btn: false, badge: true }], ['unverified + required', 'required', false, { btn: true, badge: false }], ['unverified + off', 'off', false, { btn: false, badge: false }], ['verified + off', 'off', true, { btn: false, badge: false }]]) {
        const o = await profilePage({ mode, me: { nickname: 'Biff', sex: 'm', age: 30, accountType: 'user', verified } });
        const got = await avatar(o.page);
        check(`profile ${label}: button ${want.btn}, badge ${want.badge}`, got.btn === want.btn && got.badge === want.badge, JSON.stringify(got));
        // a session restored by the cookie in a fresh tab (nothing in sessionStorage): the menu must still know who is signed in
        const nick = ((await o.page.locator('#menuNickname').textContent()) || '').trim();   // textContent: the menu is a hidden offcanvas, innerText of it is always empty
        check(`profile ${label}: the menu shows the nickname of a restored session, not a dash`, nick === 'Biff', JSON.stringify(nick));
        await o.ctx.close();
      }
      // e) another user's profile: badge only when verified, never a button
      for (const v of [true, false]) {
        const o = await open({ mode: 'later', fast: true });
        await o.page.route('**/api/users/*/profile', r => r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ nickname: 'Bob', sex: 'f', age: 28, accountType: 'user', verified: v }) }));
        // the page guard needs a session cookie, as for the own profile
        await o.page.evaluate(() => fetch('/api/auth/login/finish', { method: 'POST', headers: { 'X-Requested-With': 'bbn' }, body: '{}' }));
        await o.page.goto(base + '/profile/view/?uid=65f0000000000000000000a2&name=Bob');
        await o.page.waitForSelector('#pubProfilePage .bbn-pub-name', { timeout: 10000 });
        const got = await avatar(o.page);
        check(`other profile (verified ${v}): badge ${v}, no button`, got.badge === v && !got.btn, JSON.stringify(got));
        await o.ctx.close();
      }
    }
    // 12. camera choice and the no-picture rule (a phone linked as a webcam that delivers nothing)
    {
      const camState = (page) => page.evaluate(() => ({ hidden: document.getElementById('verifyCameraWrap').classList.contains('d-none'), labels: [...document.querySelectorAll('#verifyCameraSelect option')].map(o => o.textContent), value: document.getElementById('verifyCameraSelect').value }));
      // one camera: no select
      let { ctx, page, s } = await open({ cams: [{ id: 'a', label: 'Cam A' }] });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      check('one camera: the select stays hidden', (await camState(page)).hidden);
      await ctx.close();
      // dead default camera: gives up after 6 s, offers the other camera, which restarts the flow
      ({ ctx, page, s } = await open({ cams: [{ id: 'phone', label: 'Phone Link', dead: true }, { id: 'real', label: '' }] }));
      await openModal(page);
      await page.click('#verifyStartBtn');
      const t0 = Date.now();
      await waitStatus(page, 'did not deliver a picture', 12000);
      const ms = Date.now() - t0;
      check('no picture: gives up after about 6 s (not before 5 s, not after 8 s)', ms >= 5000 && ms <= 8000, ms + ' ms');
      let cs = await camState(page), st = await startState(page);
      check('no picture: message, select shown with the labels (fallback "Camera 2"), Try again enabled, no session', !cs.hidden && cs.labels.join('|') === 'Phone Link|Camera 2' && !st.disabled && st.text === MSG.tryAgain && s.sessions === 0, JSON.stringify(cs));
      check('no picture: tracks stopped', (await page.evaluate(() => window.__tracks.map(t => t.readyState))).every(x => x === 'ended'));
      await page.selectOption('#verifyCameraSelect', 'real');
      await waitStatus(page, 'Get ready', 12000);
      const calls = await page.evaluate(() => window.__gumCalls);
      check('choosing a camera restarts with deviceId exact, audio off, 640x480 ideal', /"deviceId":\{"exact":"real"\}/.test(calls[1]) && /"audio":false/.test(calls[1]) && /"ideal":640/.test(calls[1]) && /"ideal":480/.test(calls[1]), calls[1]);
      check('chosen camera delivers: a session was requested, pose shown', s.sessions === 1 && !(await page.locator('#verifyPose').evaluate(e => e.classList.contains('d-none'))));
      await closeModal(page);
      await openModal(page);
      cs = await camState(page);
      check('reopened modal forgot the choice (select hidden and empty), nothing in storage', cs.hidden && cs.labels.length === 0 && (await page.evaluate(() => [...Object.keys(localStorage), ...Object.keys(sessionStorage)].some(k => /phone|real|deviceId|camera/i.test(k + '=' + (localStorage.getItem(k) ?? sessionStorage.getItem(k)))))) === false);
      await ctx.close();
    }
    // 13. getUserMedia of the default camera never resolves (phone linked as webcam): after 8 s the list appears
    {
      const camState = (page) => page.evaluate(() => ({ hidden: document.getElementById('verifyCameraWrap').classList.contains('d-none'), labels: [...document.querySelectorAll('#verifyCameraSelect option')].map(o => o.textContent) }));
      // two devices, the default hangs
      let { ctx, page, s } = await open({ fast: true, cams: [{ id: 'phone', label: '', hang: true }, { id: 'real', label: '' }] });
      await openModal(page);
      await page.click('#verifyStartBtn');
      await page.waitForTimeout(500);
      check('hanging camera: no select and no waiting message before the wait is over', (await camState(page)).hidden && !(await status(page)).includes('Waiting for the camera'));
      await waitStatus(page, 'Waiting for the camera', 12000);
      await page.waitForFunction(() => !document.getElementById('verifyCameraWrap').classList.contains('d-none'), null, { timeout: 5000 });
      const cs = await camState(page);
      check('hanging camera: after the wait the message and the select (Camera 1 | Camera 2) appear', cs.labels.join('|') === 'Camera 1|Camera 2', JSON.stringify(cs));
      await page.selectOption('#verifyCameraSelect', 'real');
      await waitStatus(page, 'Get ready', 12000);
      // now the abandoned request finally answers: its stream must be stopped at once and never used
      const late = await page.evaluate(async () => { const tracks = await window.__resolveHung(); await new Promise(r => setTimeout(r, 300)); return tracks.map(t => t.readyState); });
      check('late stream of the abandoned request is stopped immediately', late.length > 0 && late.every(x => x === 'ended'), JSON.stringify(late));
      check('the chosen camera is used: capture runs and the frames are sealed (23)', await page.waitForFunction(() => window.__sealed, null, { timeout: 30000 }).then(() => true, () => false) && (await page.evaluate(() => window.__sealed.count)) === 23);
      await ctx.close();
      // one device only: keep waiting, message without select; closing aborts
      ({ ctx, page, s } = await open({ fast: true, cams: [{ id: 'phone', label: 'Phone', hang: true }] }));
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Waiting for the camera', 12000);
      check('one hanging device: message without a select', (await camState(page)).hidden);
      await closeModal(page);
      const late2 = await page.evaluate(async () => { const tracks = await window.__resolveHung(); await new Promise(r => setTimeout(r, 300)); return tracks.map(t => t.readyState); });
      check('closing the modal aborts: the late stream is stopped and nothing is requested', late2.every(x => x === 'ended') && s.sessions === 0);
      await ctx.close();
    }
  } catch (e) {
    console.log('FAIL exception', e.stack || e); f++;
  } finally {
    await b.close(); srv.kill(); gw.close();
  }
  console.log(f ? `${f} FAILED` : 'ALL PASSED');
  process.exit(f ? 1 : 0);
})();
