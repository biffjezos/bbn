// Live checks of the app's gate on https://boom.up.railway.app, one operation per run. Prints ONLY outcomes (state, HTTP
// status, error code), never credentials. The test account's password is generated here and kept in CREDS_FILE (0600).
//   OP=status                       state of the app + what a guest gets
//   OP=register NICK="..."          register (full key flow if it succeeds); optional ADMIN_CODE
//   OP=login                        log in with the account from CREDS_FILE
//   OP=befriend NAMES="Biff,Emily"  log in, add each name as a favourite when exactly ONE account has that nickname
//   OP=apitest                      log in, then call the API the way a SCRIPT would (bearer token, cookie without browser headers) and say what is accepted
//   OP=session                      is the stored session still accepted (needs a previous successful login in this run)
const { chromium } = require('playwright');
const fs = require('fs'), crypto = require('crypto');
const ORIGIN = 'https://boom.up.railway.app';
const OP = process.env.OP || 'status', CREDS = process.env.CREDS_FILE, NICK = process.env.NICK || 'boom claude code';
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
(async () => {
  const browser = await chromium.launch();
  const ctx = await browser.newContext();
  await ctx.route('**/*', r => r.request().url().startsWith(ORIGIN) ? r.continue() : r.abort());
  const page = await ctx.newPage();
  await page.goto(ORIGIN + '/health');
  await page.evaluate(async () => {
    const m = document.createElement('meta'); m.name = 'bbn-password-min'; m.content = '8'; document.head.appendChild(m);
    const [{ OpaqueClient }, { BBNCrypto }, { Api }] = await Promise.all([
      import('/scripts/lib/opaque-client.js'), import('/scripts/lib/crypto.js'), import('/scripts/lib/api.js')]);
    window.OpaqueClient = OpaqueClient; window.Api = Api; window.BBNCrypto = BBNCrypto;
    window.__me = null;
    window.Auth = { getMyId: () => window.__me, hasSession: () => !!window.__me, getRole: () => 'user', isRegistered: () => !!window.__me, logout() {} };
  });
  const outcome = (fn, arg) => page.evaluate(fn, arg).catch(e => ({ harness: String(e).slice(0, 120) }));
  if (OP === 'status') {
    log('status', JSON.stringify(await outcome(async () => { try { return await window.Api.authStatus(); } catch (e) { return { error: e.status, code: e.data?.code }; } })));
    log('guest', JSON.stringify(await outcome(async () => { try { await window.Api.guestAuth('live-gate-check'); return { ok: true }; } catch (e) { return { error: e.status, code: e.data?.code }; } })));
  } else if (OP === 'register') {
    const creds = fs.existsSync(CREDS) ? JSON.parse(fs.readFileSync(CREDS, 'utf8')) : { email: `boom.claude.code.${crypto.randomBytes(4).toString('hex')}@example.invalid`, password: crypto.randomBytes(12).toString('base64url') + 'aA1!' };
    fs.writeFileSync(CREDS, JSON.stringify(creds), { mode: 0o600 });
    const r = await outcome(async (a) => {
      try {
        const { exportKey, ...data } = await window.Api.register({ email: a.c.email, password: a.c.password, nickname: a.nick, age: 30, sex: 'm', adminSetupCode: a.code || undefined });
        window.__me = data.userId;
        await window.BBNCrypto.setSession(exportKey, data.userId);
        const { publicKeyB64, encBlob } = await window.BBNCrypto.setup(a.c.password);
        await window.Api.saveKeys(publicKeyB64, encBlob);
        return { ok: true, role: data.role || 'user' };
      } catch (e) { return { ok: false, status: e.status, code: e.data?.code, message: String(e.message).slice(0, 80) }; }
    }, { c: creds, nick: NICK, code: process.env.ADMIN_CODE });
    log('register', JSON.stringify(r));
  } else if (OP === 'login') {
    const creds = JSON.parse(fs.readFileSync(CREDS, 'utf8'));
    const r = await outcome(async (c) => {
      try { const d = await window.Api.login({ email: c.email, password: c.password, guestId: 'live-gate-check' }); return { ok: true, role: d.role }; }
      catch (e) { return { ok: false, status: e.status, code: e.data?.code, message: String(e.message).slice(0, 80) }; }
    }, creds);
    log('login', JSON.stringify(r));
    if (r.ok) log('session', JSON.stringify(await outcome(async () => { try { return { ok: true, me: !!(await window.Api.getMe()) }; } catch (e) { return { ok: false, status: e.status, code: e.data?.code }; } })));
  }
  if (OP === 'befriend') {
    const creds = JSON.parse(fs.readFileSync(CREDS, 'utf8'));
    const r = await outcome(async (a) => {
      const out = [];
      try { await window.Api.login({ email: a.c.email, password: a.c.password, guestId: 'live-gate-check' }); } catch (e) { return [{ login: 'failed', status: e.status, code: e.data?.code }]; }
      const me = await window.Api.getMe();
      for (const name of a.names) {
        try {
          const res = await window.Api.searchUsers({ nickname: name });
          const hits = (res.users || []).filter(u => String(u.nickname).toLowerCase() === name.toLowerCase() && u.userId !== me.userId);
          if (hits.length !== 1) { out.push({ name, matches: hits.length, added: false }); continue; }
          await window.Api.addFavourite(hits[0].userId);
          out.push({ name, matches: 1, added: true });
        } catch (e) { out.push({ name, added: false, status: e.status, code: e.data?.code, message: String(e.message).slice(0, 80) }); }
      }
      const favs = await window.Api.getFavourites().catch(() => null);
      out.push({ favouritesNow: favs ? (favs.favourites || []).length : null });
      return out;
    }, { c: creds, names: (process.env.NAMES || '').split(',').map(x => x.trim()).filter(Boolean) });
    log('befriend', JSON.stringify(r));
  }
  if (OP === 'apitest') {
    const creds = JSON.parse(fs.readFileSync(CREDS, 'utf8'));
    const login = await outcome(async (c) => {
      try { const d = await window.Api.login({ email: c.email, password: c.password, guestId: 'live-gate-check' }); window.__tok = d.token || null; return { ok: true, tokenInAnswer: typeof d.token === 'string' }; }
      catch (e) { return { ok: false, status: e.status, code: e.data?.code }; }
    }, creds);
    log('login', JSON.stringify(login));
    if (login.ok) {
      const inPage = await outcome(async () => { try { return { status: 200, me: !!(await window.Api.getMe()) }; } catch (e) { return { status: e.status, code: e.data?.code }; } });
      log('in the browser page (the website itself)', JSON.stringify(inPage));
      const cookie = (await ctx.cookies()).find(c => c.name === 'bbn_tok');
      const bodyToken = await page.evaluate(() => window.__tok);
      const token = bodyToken || cookie?.value;
      const call = async (label, headers) => {
        const r = await fetch(ORIGIN + '/api/users/me', { headers });
        let code; try { code = (await r.json()).code; } catch { /* no json */ }
        log(label, JSON.stringify({ status: r.status, code }));
      };
      await call('script, bearer token, no browser headers', { Authorization: `Bearer ${token}` });
      await call('script, cookie only, no browser headers', { Cookie: `bbn_tok=${cookie?.value}` });
      await call('script, cookie + faked browser header (shows the limit)', { Cookie: `bbn_tok=${cookie?.value}`, 'Sec-Fetch-Site': 'same-origin' });
    }
  }
  await browser.close();
})().catch(e => { console.error('HARNESS ERROR', String(e).slice(0, 200)); process.exit(2); });
