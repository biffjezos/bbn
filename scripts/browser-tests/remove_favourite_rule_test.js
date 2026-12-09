// Source test (plain node, no browser): removing a favourite always goes through removeFavouriteAndTracking (meet.js),
// which also stops tracking it. The favourites page, the map popup and the profile page must not call Api.removeFavourite themselves.
// Run: node scripts/browser-tests/remove_favourite_rule_test.js
const fs = require('fs'), path = require('path');
const lib = path.resolve(__dirname, '../../ui/scripts/lib');
const read = (f) => fs.readFileSync(path.join(lib, f), 'utf8');
const checks = [];
const ok = (n, c) => { checks.push(c); console.log(c ? 'PASS' : 'FAIL', n); };
const meet = read('meet.js');
ok('meet.js defines the one function', /export async function removeFavouriteAndTracking\(/.test(meet));
ok('it stops tracking before it removes', meet.indexOf('removeMeet(uid);') > 0 && meet.indexOf('removeMeet(uid);') < meet.indexOf('Api.removeFavourite(uid)'));
ok('meet.js is the only caller of removeFavourite among meet/favourites/map', (meet.match(/removeFavourite\(/g) || []).length === 1);
for (const f of ['favourites.js', 'map.js', 'profile.js']) {
  const s = read(f);
  ok(f + ' calls removeFavouriteAndTracking', s.includes('removeFavouriteAndTracking('));
  ok(f + ' never calls Api.removeFavourite directly', !/Api\.removeFavourite\(/.test(s));
}
process.exit(checks.every(Boolean) ? 0 : 1);
