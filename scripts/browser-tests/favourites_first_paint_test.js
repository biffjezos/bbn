// The favourites page shows the loading circle first, never the "Log in" prompt before sign-in is known.
// Source checks (no browser): the page template starts with the loading element, and boomboom.js renders the list
// only AFTER auth is ready (an earlier render found nobody signed in and flashed the login button).
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..', '..');
const tpl = fs.readFileSync(path.join(root, 'services/server/templates/pages/favourites.html'), 'utf8');
const boot = fs.readFileSync(path.join(root, 'ui/scripts/boomboom.js'), 'utf8');
let failed = 0;
const check = (name, ok) => { console.log((ok ? 'PASS ' : 'FAIL ') + name); if (!ok) failed++; };

check('template: favListWrap starts with the loading element', /id="favListWrap"><div class="bbn-loading">/.test(tpl));
const authReady = boot.indexOf('Apply UI state AFTER auth is ready');
check('boomboom.js: the auth-ready marker exists', authReady > 0);
const calls = [...boot.matchAll(/renderFavourites\(/g)].map(m => m.index);
// the only render before the marker is the one inside Auth.onLogin (it runs after sign-in)
const beforeOutsideOnLogin = calls.filter(i => i < authReady).filter(i => {
  const seg = boot.slice(0, i);
  const start = seg.lastIndexOf('Auth.onLogin = ');
  return !(start >= 0 && !seg.slice(start).includes('\n  };'));
});
check('boomboom.js: no list render before auth is known (except inside onLogin)', beforeOutsideOnLogin.length === 0);
check('boomboom.js: the list is rendered once auth is known', calls.some(i => i > authReady));
process.exit(failed ? 1 : 0);
