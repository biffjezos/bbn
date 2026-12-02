const { chromium } = require('playwright');
(async () => { const b = await chromium.launch(); const p = await (await b.newContext({ serviceWorkers: 'block' })).newPage();
  await p.route('**/api/**', r => r.fulfill({ status: 401, body: '{}' }));
  await p.goto('http://127.0.0.1:8099/donate/', { waitUntil: 'domcontentloaded' });
  const out = await p.evaluate(async () => { const v = []; document.addEventListener('securitypolicyviolation', e => v.push(e.effectiveDirective));
    const d = document.createElement('div'); d.innerHTML = '<span style="color:red">x</span>'; document.body.appendChild(d);
    const s = document.createElement('style'); s.textContent = 'body{color:red}'; document.head.appendChild(s);
    const e = document.createElement('div'); e.style.color = 'blue'; document.body.appendChild(e); // CSSOM: allowed
    await new Promise(r => setTimeout(r, 200)); return v; });
  console.log('violations from an injected style attribute and <style> element (expected 2):', JSON.stringify(out)); await b.close(); })();
