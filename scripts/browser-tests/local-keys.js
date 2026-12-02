// A throwaway Ed25519 pair for the local test server: `node local-keys.js` makes a new one (private key in a 0600
// file under the temp dir, never in the repo) and prints the public key for USER_TOKEN_PUBLIC_KEYS;
// `sign(claims)` makes a login token the local server accepts.
const crypto = require('crypto'), fs = require('fs'), os = require('os'), path = require('path');
const FILE = path.join(process.env.TMPDIR || os.tmpdir(), 'bbn-local-keys.json');
const b64 = o => Buffer.from(JSON.stringify(o)).toString('base64url');
function make() {
  const kp = crypto.generateKeyPairSync('ed25519');
  const rec = { public: kp.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64'), private: kp.privateKey.export({ type: 'pkcs8', format: 'pem' }) };
  fs.writeFileSync(FILE, JSON.stringify(rec), { mode: 0o600 });
  return rec;
}
const load = () => JSON.parse(fs.readFileSync(FILE, 'utf8'));
function sign(claims) {
  const now = Math.floor(Date.now() / 1000), h = b64({ alg: 'EdDSA', typ: 'JWT', kid: 'k1' }), p = b64({ iat: now, exp: now + 3600, ...claims });
  return `${h}.${p}.${crypto.sign(null, Buffer.from(`${h}.${p}`), crypto.createPrivateKey(load().private)).toString('base64url')}`;
}
module.exports = { sign };
if (require.main === module) console.log(make().public);
