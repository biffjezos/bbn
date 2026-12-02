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

const gw = http.createServer((q, r) => {
  q.resume(); q.on('end', () => {
    r.writeHead(200, { 'content-type': 'application/json' });
    r.end(JSON.stringify(q.url.startsWith('/api/auth/status') ? { mode: 'open' } : { ok: true }));
  });
}).listen(GW);

const STUB = `
export const MIN_FRAMES = 5, MAX_FRAMES = 24;
export async function openChannel(answer) {
  if (window.__openThrow) throw new Error(window.__openThrow);
  return { sessionId: answer.sessionId, challenge: answer.challenge, publicKey: answer.publicKey };
}
export async function sealFrames(channel, jpegs) {
  const info = { count: jpegs.length, sizes: [], magic: [], dims: [], at: performance.now() };
  for (const j of jpegs) {
    info.sizes.push(j.length);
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
      frames: { status: 200, body: { passed: false, reason: 'no_hand' } }, logs: [], csp: [] };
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
    {
      const { ctx, page, s } = await open();
      s.frames.body = { passed: true, reason: 'passed', challenge: 'both_palms', attestation: 'ATTEST-1' };
      await openModal(page);
      await page.click('#verifyStartBtn');
      await waitStatus(page, 'Get ready');
      const gum = await page.evaluate(() => window.__gum);
      check('camera asked with video only, user-facing, 640x480 ideal', gum.length === 1 && /"audio":false/.test(gum[0]) && /"facingMode":"user"/.test(gum[0]) && /"ideal":640/.test(gum[0]) && /"ideal":480/.test(gum[0]), gum[0]);
      check('pose text is the one of the server challenge', (await page.locator('#verifyPoseText').innerText()).includes('both open palms'));
      const vis = await page.evaluate(() => ({ preview: !document.getElementById('verifyPreview').classList.contains('d-none'), mirror: document.getElementById('verifyVideo').classList.contains('u-mirror'), muted: document.getElementById('verifyVideo').muted, stream: !!document.getElementById('verifyVideo').srcObject }));
      check('preview visible, mirrored by class, muted', vis.preview && vis.mirror && vis.muted && vis.stream);
      const seen = new Set();
      const t0 = Date.now();
      while (Date.now() - t0 < 5000 && !(await status(page)).includes('Hold the pose')) { seen.add((await status(page)).trim()); await page.waitForTimeout(100); }
      check('countdown 3, 2, 1 shown', ['Get ready… 3', 'Get ready… 2', 'Get ready… 1'].every(x => seen.has(x)), [...seen].join(' | '));
      const tHold = Date.now();
      await page.waitForFunction(() => window.__sealed, null, { timeout: 8000 });
      const capMs = Date.now() - tHold;
      const sealed = await page.evaluate(() => window.__sealed);
      check('22 frames sealed', sealed.count === 22, String(sealed.count));
      check('all frames are JPEGs (FF D8)', sealed.magic.every(Boolean));
      check('frames <= 150 KB', Math.max(...sealed.sizes) <= 150 * 1024, 'max ' + Math.max(...sealed.sizes));
      check('frames <= 640 px wide, < 1.1 MP, < 2048 a side', sealed.dims.every(([w, h]) => w > 0 && h > 0 && w <= 640 && w * h < 1.1e6 && w < 2048 && h < 2048), JSON.stringify(sealed.dims[0]));
      check('capture takes <= 3.2 s (>= 8 frames per second)', capMs <= 3200, capMs + ' ms');
      await page.waitForFunction(() => !document.getElementById('verifySuccess').classList.contains('d-none'), null, { timeout: 5000 });
      check('camera track ended BEFORE the frames request', s.trackStateAtFrames && s.trackStateAtFrames.length > 0 && s.trackStateAtFrames.every(x => x === 'ended'), JSON.stringify(s.trackStateAtFrames));
      check('frames request carries the session and 22 sealed frames', s.frameBody && s.frameBody.sessionId === 'a'.repeat(32) && s.frameBody.frames.length === 22);
      const ok = await page.evaluate(() => ({ submit: !document.getElementById('regSubmitBtn').disabled, verified: !document.getElementById('regVerified').classList.contains('d-none'),
        success: getComputedStyle(document.getElementById('verifySuccess')).display !== 'none', actionsHidden: document.getElementById('verifyActions').classList.contains('d-none'),
        poseHidden: document.getElementById('verifyPose').classList.contains('d-none'), previewHidden: document.getElementById('verifyPreview').classList.contains('d-none'), src: !!document.getElementById('verifyVideo').srcObject,
        storage: localStorage.length + sessionStorage.length, imgs: document.querySelectorAll('#verifyModal img').length }));
      check('pass: setVerified called (Create Account enabled), green alert visible, start area hidden', ok.submit && ok.verified && ok.success && ok.actionsHidden && ok.poseHidden);
      check('pass: preview hidden, no stream, nothing in storage, no images in the DOM', ok.previewHidden && !ok.src && ok.imgs === 0, JSON.stringify(ok));
      check('no log mentions the attestation or frames', !s.logs.some(l => /ATTEST-1|AAAA|verify\/(session|frames)/.test(l)), s.logs.filter(l => /verify/.test(l)).join(' | '));
      check('no CSP violations', (await page.evaluate(() => window.__csp)).length === 0 && !s.logs.some(l => /Content Security Policy/i.test(l)));
      await ctx.close();
    }
    // 4. failures by reason, one page: each shows its message, a new Start opens a new session
    {
      const { ctx, page, s } = await open();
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
      const { ctx, page, s } = await open();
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
  } catch (e) {
    console.log('FAIL exception', e.stack || e); f++;
  } finally {
    await b.close(); srv.kill(); gw.close();
  }
  console.log(f ? `${f} FAILED` : 'ALL PASSED');
  process.exit(f ? 1 : 0);
})();
