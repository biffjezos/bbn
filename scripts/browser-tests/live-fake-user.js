// Registers one fake test user on the live site with the NEW key-wrapping flow, verifies a fresh login + unlock in
// a second browser context, then keeps the user online (location socket) near LAT/LON for DURATION_MIN minutes.
// The password is generated here, written to CREDS_FILE (0600) and never printed.
const { chromium } = require('playwright');
const fs = require('fs'), crypto = require('crypto');
const ORIGIN = 'https://boom.up.railway.app';
const LAT = 48.1692948, LON = 11.6490740;
const DURATION_MIN = Number(process.env.DURATION_MIN || 60);
const CREDS = process.env.CREDS_FILE;
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
const sleep = ms => new Promise(r => setTimeout(r, ms));
const boot = async (browser) => {
  const ctx = await browser.newContext({ geolocation: { latitude: LAT, longitude: LON }, permissions: ['geolocation'] });
  await ctx.route('**/*', r => r.request().url().startsWith(ORIGIN) ? r.continue() : r.abort());
  const page = await ctx.newPage();
  page.on('pageerror', e => log('pageerror:', String(e).slice(0, 200)));
  await page.goto(ORIGIN + '/health');
  await page.evaluate(async () => {
    // the real pages carry the server's password rule in a meta tag; /health does not
    const m = document.createElement('meta'); m.name = 'bbn-password-min'; m.content = '8'; document.head.appendChild(m);
    const [{ OpaqueClient }, { BBNCrypto }, { Api }] = await Promise.all([
      import('/scripts/lib/opaque-client.js'), import('/scripts/lib/crypto.js'), import('/scripts/lib/api.js')]);
    window.OpaqueClient = OpaqueClient; window.Api = Api; window.BBNCrypto = BBNCrypto;
    window.__tok = null;
    window.Auth = { getToken: () => window.__tok, isRegistered: () => !!window.__tok, logout() {} };
    window.__sub = t => JSON.parse(atob(t.split('.')[1].replace(/-/g, '+').replace(/_/g, '/'))).sub;
  });
  return { ctx, page };
};
(async () => {
  const LOGIN_ONLY = !!process.env.LOGIN_ONLY;
  const rnd = crypto.randomBytes(4).toString('hex');
  const creds = LOGIN_ONLY ? JSON.parse(fs.readFileSync(CREDS, 'utf8')) : { email: `fake.tester.${rnd}@example.invalid`, password: crypto.randomBytes(12).toString('base64url') + 'aA1!',
    nickname: 'TestWalker', age: 30, sex: 'm', lat: LAT, lon: LON };
  if (!LOGIN_ONLY) fs.writeFileSync(CREDS, JSON.stringify(creds, null, 2), { mode: 0o600 });
  const browser = await chromium.launch();

  let reg = { ok: true, id: creds.userId };
  if (!LOGIN_ONLY) {
  // A: register with the new flow (export key from registration -> worker -> wrapped key -> saveKeys)
  const A = await boot(browser);
  reg = await A.page.evaluate(async (c) => {
    try {
      const { exportKey, ...data } = await Api.register({ email: c.email, password: c.password, nickname: c.nickname, age: c.age, sex: c.sex });
      window.__tok = data.token;
      await BBNCrypto.setSession(exportKey, window.__sub(data.token));
      const { publicKeyB64, encBlob } = await BBNCrypto.setup(c.password);
      await Api.saveKeys(publicKeyB64, encBlob);
      const keys = await Api.getMyKeys();
      return { ok: true, nickname: data.nickname, blobIsHw1: typeof keys.encryptedPrivateKey === 'string' && keys.encryptedPrivateKey.startsWith('hw1:'), id: window.__sub(data.token) };
    } catch (e) { return { ok: false, error: String(e.message || e), status: e.status }; }
  }, creds);
  log('REGISTER', JSON.stringify(reg));
  await A.ctx.close();
  if (!reg.ok) { await browser.close(); process.exit(2); }
  creds.userId = reg.id; fs.writeFileSync(CREDS, JSON.stringify(creds, null, 2), { mode: 0o600 });

  }
  // B: fresh browser context = what a real login does (login -> export key -> unlock)
  const B = await boot(browser);
  const page = B.page;
  const login = await page.evaluate(async (c) => {
    try {
      const { exportKey, ...data } = await Api.login({ email: c.email, password: c.password });
      window.__tok = data.token;
      await BBNCrypto.setSession(exportKey, window.__sub(data.token));
      const keys = await Api.getMyKeys();
      const r = await BBNCrypto.unlock(keys.encryptedPrivateKey, c.password, keys.publicKey);
      return { ok: true, unlocked: r.ok, reason: r.reason || null, newBlob: !!r.newBlob };
    } catch (e) { return { ok: false, error: String(e.message || e), status: e.status }; }
  }, creds);
  log('LOGIN+UNLOCK (fresh context)', JSON.stringify(login));
  if (!login.ok || !login.unlocked) { await browser.close(); process.exit(3); }

  await page.evaluate(({ lat, lon }) => {
    window.__nearby = null; window.__locState = 'connecting';
    const connect = () => {
      const ws = new WebSocket('wss://boom.up.railway.app/ws/location');
      ws.onopen = () => {
        ws.send(JSON.stringify({ type: 'auth', token: window.__tok }));
        const send = () => ws.readyState === 1 && ws.send(JSON.stringify({ type: 'position', lat, lon, accuracy: 'gps' }));
        setTimeout(send, 500); window.__iv = setInterval(send, 10000); window.__locState = 'open';
      };
      ws.onmessage = e => { try { const m = JSON.parse(e.data); if (m.type === 'nearby') window.__nearby = m.users; } catch {} };
      ws.onclose = ev => { clearInterval(window.__iv); window.__locState = 'closed:' + ev.code; setTimeout(connect, 3000); };
    };
    connect();
  }, { lat: LAT, lon: LON });
  log('ONLINE at', LAT, LON, 'for', DURATION_MIN, 'min');

  // Answer every new incoming message once (decrypt it, reply encrypted over the messages socket).
  const answered = new Set();
  const me = reg.id;
  const end = Date.now() + DURATION_MIN * 60000;
  let tick = 0;
  while (Date.now() < end) {
    await sleep(10000); tick++;
    if (tick % 12 === 1) log('STATE', JSON.stringify(await page.evaluate(() => ({ loc: window.__locState, nearby: (window.__nearby || []).length }))));
    const inbox = await page.evaluate(async () => {
      try { const r = await window.Api.getConversations(); return { ok: true, list: r.messages || [] }; }
      catch (e) { return { ok: false, error: String(e.message || e) }; }
    });
    if (!inbox.ok) { if (tick % 12 === 1) log('INBOX error', inbox.error); continue; }
    for (const m of inbox.list) {
      if (m.fromUserId === me || answered.has(m._id || m.id)) continue;
      answered.add(m._id || m.id);
      const res = await page.evaluate(async ({ id, text, me }) => {
        try {
          const prof = await window.Api.getProfile(id);
          let plain = '[could not decrypt]';
          try { const p = JSON.parse(text); if (p && p.cipher) plain = await window.BBNCrypto.decryptMessage(p.cipher, prof.publicKey, id, me); } catch {}
          const enc = await window.BBNCrypto.encryptMessage('Hi! TestWalker here (a fake test account). I received: "' + String(plain).slice(0, 80) + '"', prof.publicKey, me, id);
          const payload = JSON.stringify({ cipher: enc });
          const sent = await new Promise((resolve) => {
            const ws = new WebSocket('wss://boom.up.railway.app/ws/messages');
            let done = false; const finish = (v) => { if (!done) { done = true; resolve(v); try { ws.close(); } catch {} } };
            ws.onopen = () => {
              ws.send(JSON.stringify({ type: 'auth', token: window.__tok }));
              ws.send(JSON.stringify({ type: 'view', userId: id }));
              setTimeout(() => ws.send(JSON.stringify({ type: 'send', toUserId: id, text: payload })), 1500);
            };
            ws.onmessage = e => { try {
              const x = JSON.parse(e.data);
              if (x.type === 'send:error') finish({ ok: false, error: x.error });
              if (x.type === 'thread' && x.userId === id && (x.messages || []).some(y => y.fromUserId !== id && y.text === payload)) finish({ ok: true });
            } catch {} };
            ws.onclose = ev => finish({ ok: false, error: 'socket closed ' + ev.code });
            setTimeout(() => finish({ ok: false, error: 'no confirmation within 20 s' }), 20000);
          });
          return { decrypted: plain !== '[could not decrypt]', ...sent };
        } catch (e) { return { ok: false, error: String(e.message || e).slice(0, 120) }; }
      }, { id: m.fromUserId, text: m.text, me });
      log('INCOMING from', String(m.fromUserId).slice(0, 6) + '…', JSON.stringify(res));
    }
  }
  await browser.close();
})().catch(e => { console.error('ERR', e); process.exit(1); });
