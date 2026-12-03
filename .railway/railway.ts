// Railway Infrastructure as Code — whole project in one file.
// Plan:  railway config plan     Apply:  railway config apply
// See docs/deploy/railway.md for the first-deploy walkthrough.
import { defineRailway, github, mongo, preserve, project, service } from "railway/iac";

// Named partial: this file only manages what it declares (leaves other services alone).
export const partial = "bbn-iac";

const REPO = "biffjezos/bbn";
const BRANCH = "dev";
// Region of the database (EU West, Amsterdam, Netherlands). Service regions are NOT
// set here: `config apply` cannot change them. New services use the workspace's
// preferred region (Workspace settings), so set that to EU West before a fresh install.
const REGION = "europe-west4-drams3a";
const DB_NAME = "boomboom"; // must be identical across all backend services
const PUBLIC_ORIGIN = "https://boom.up.railway.app";

// Fixed ports so internal URLs are deterministic (each service reads PORT).
const PORT = {
  server: 8080,
  gateway: 3000,
  authority: 8081,
  users: 3002,
  location: 8083,
  messages: 8084,
  favourites: 8085,
  blocks: 8086,
  verification: 8087,
} as const;
type Name = keyof typeof PORT;

// Private-network URL + hostname allowlist entry (hostname only, no port).
const internal = (n: Name) => `http://${n}.railway.internal:${PORT[n]}`;
const host = (n: Name) => `${n}.railway.internal`;

export default defineRailway(() => {
  const db = mongo("MongoDB", { region: REGION });

  // Secrets are never stored in this file: preserve() keeps whatever value
  // Railway already holds. Set them with `railway variable set --stdin`.
  // Private Ed25519 keys, one per purpose (see docs/deploy/railway.md, "Keys"). Each is set on ONE service only.
  const USER_TOKEN_SIGNING_KEY = preserve();        // authority: signs login/guest tokens
  const GATEWAY_ASSERTION_SIGNING_KEY = preserve(); // gateway: signs the per-service identity assertions
  const SERVICE_KEY_GATEWAY = preserve();           // each calling service signs its service tokens with its own key
  const SERVICE_KEY_LOCATION = preserve();
  const SERVICE_KEY_MESSAGES = preserve();
  const SERVICE_KEY_FAVOURITES = preserve();
  const EMAIL_PEPPER = preserve();
  const OPAQUE_SERVER_SETUP = preserve();

  // Public keys: not secret, but set by scripts/generate-railway-keys.sh together with the private ones, so the file
  // keeps whatever Railway holds (never edit them here by hand). Key id = purpose or service name.
  const USER_TOKEN_PUBLIC_KEYS = preserve();
  const SERVICE_PUBLIC_KEYS = preserve();
  const GATEWAY_ASSERTION_PUBLIC_KEYS = preserve();
  // The live human check's attestation key pair (key id `verification`, one purpose only): the private key on the
  // verification service alone, the public key on it and on the public server (the page pins it). Set by
  // scripts/create-attestation-key.sh; never write a value here (an apply would replace the real key with it).
  const ATTESTATION_SIGNING_KEY = preserve();
  const ATTESTATION_PUBLIC_KEYS = preserve();
  // How the live human check is used: required (default when unset) / later / off. Set it in the Railway dashboard on the
  // verification service; preserve() keeps your value when this file is applied.
  const VERIFICATION_MODE = preserve();
  const verifyKeys = { USER_TOKEN_PUBLIC_KEYS, SERVICE_PUBLIC_KEYS, GATEWAY_ASSERTION_PUBLIC_KEYS };

  const svc = <E extends Record<string, any>>(n: Name, env: E) =>
    service(n, {
      source: github(REPO, { branch: BRANCH }),
      build: { builder: "DOCKERFILE", dockerfilePath: `services/Dockerfile.${n}` },
      deploy: {
        healthcheckPath: "/health",
        healthcheckTimeout: 120,
        restartPolicyType: "ON_FAILURE",
        restartPolicyMaxRetries: 5,
      },
      env: { PORT: String(PORT[n]), ...env },
    });

  const mongoEnv = {
    MONGO_URI: db.env.MONGO_URL,
    DB_NAME,
    ...verifyKeys,
  };

  const authority = svc("authority", {
    ...mongoEnv,
    ATTESTATION_PUBLIC_KEYS, // optional: accepts the live human check's pass once; without it that feature answers "not configured"
    USER_TOKEN_SIGNING_KEY,
    EMAIL_PEPPER,
    OPAQUE_SERVER_SETUP,
    // optional, no default: ADMIN_SETUP_CODE (>= 16 characters) for the first admin (see docs/deploy/railway.md, "First
    // admin"). It is a secret: set it with `railway variable set --stdin`, never write it here, and remove it again.
  });

  const users = svc("users", {
    ...mongoEnv,
    OPAQUE_SERVER_SETUP,
    SELF_PROMOTION_GUARD: "on", // default on; "off" lets admins change their own tier/role (any other value stops the service)
  });

  const blocks = svc("blocks", { ...mongoEnv });

  // Live human check: footage only in memory; the only thing it stores is each account's SEALED headshot (ciphertext
  // that only the owner can open), in its OWN database: the same MongoDB for now, but a separate database name and
  // connection variable, so it can move to a better protected database by changing VERIFICATION_MONGO_URI.
  // The key that signs its attestations is added with the attestation release (see docs/verification-service.md).
  const verification = svc("verification", {
    ...verifyKeys,
    VERIFICATION_MONGO_URI: db.env.MONGO_URL,
    VERIFICATION_DB_NAME: "verification",
    ATTESTATION_SIGNING_KEY,
    ATTESTATION_PUBLIC_KEYS,
    VERIFICATION_MODE,
    RUST_LOG: "info",
  });

  const favourites = svc("favourites", {
    ...mongoEnv,
    SERVICE_TOKEN_SIGNING_KEY: SERVICE_KEY_FAVOURITES,
    LOC_SERVICE_URL: internal("location"),
    LOC_SERVICE_ALLOWED_HOST: host("location"),
    AUTHORITY_SERVICE_URL: internal("authority"),
    AUTHORITY_SERVICE_ALLOWED_HOST: host("authority"),
  });

  const location = svc("location", {
    ...mongoEnv,
    SERVICE_TOKEN_SIGNING_KEY: SERVICE_KEY_LOCATION,
    FAV_SERVICE_URL: internal("favourites"),
    FAV_SERVICE_ALLOWED_HOST: host("favourites"),
    AUTHORITY_SERVICE_URL: internal("authority"),
    AUTHORITY_SERVICE_ALLOWED_HOST: host("authority"),
    // optional tuning — values are the code defaults
    LOCATION_STORE: "memory", // "db" persists live locations
    LOCATION_SHARD_SIZE_M: "2000.0",
    LOCATION_NEARBY_LIMIT: "200",
    LOCATION_TTL_SECS: "600",
    LOCATION_UPDATE_INTERVAL_SECS: "15",
    LOCATION_UPDATE_DISTANCE_M: "100.0",
    LOCATION_SWEEP_INTERVAL_SECS: "300",
  });

  const messages = svc("messages", {
    ...mongoEnv,
    SERVICE_TOKEN_SIGNING_KEY: SERVICE_KEY_MESSAGES,
    LOC_SERVICE_URL: internal("location"),
    LOC_SERVICE_ALLOWED_HOST: host("location"),
    AUTHORITY_SERVICE_URL: internal("authority"),
    AUTHORITY_SERVICE_ALLOWED_HOST: host("authority"),
    FAV_SERVICE_URL: internal("favourites"),
    FAV_SERVICE_ALLOWED_HOST: host("favourites"),
  });

  const gateway = svc("gateway", {
    USER_TOKEN_PUBLIC_KEYS,
    GATEWAY_ASSERTION_PUBLIC_KEYS,
    GATEWAY_ASSERTION_SIGNING_KEY,
    SERVICE_TOKEN_SIGNING_KEY: SERVICE_KEY_GATEWAY,
    CORS_ORIGINS: PUBLIC_ORIGIN, // exact public origin(s), comma separated
    AUTHORITY_SERVICE_URL: internal("authority"),
    AUTHORITY_SERVICE_ALLOWED_HOST: host("authority"),
    USER_SERVICE_URL: internal("users"),
    USER_SERVICE_ALLOWED_HOST: host("users"),
    LOC_SERVICE_URL: internal("location"),
    LOC_SERVICE_ALLOWED_HOST: host("location"),
    MSG_SERVICE_URL: internal("messages"),
    MSG_SERVICE_ALLOWED_HOST: host("messages"),
    FAV_SERVICE_URL: internal("favourites"),
    FAV_SERVICE_ALLOWED_HOST: host("favourites"),
    BLOCKS_SERVICE_URL: internal("blocks"),
    BLOCKS_SERVICE_ALLOWED_HOST: host("blocks"),
    VERIFY_SERVICE_URL: internal("verification"),
    VERIFY_SERVICE_ALLOWED_HOST: host("verification"),
    // Which X-Forwarded-For entry, counted from the right, is the client (services/gateway/src/proxy.rs).
    // Measured on Railway: the edge writes exactly [client, edge node], so 2. A wrong value lets clients dodge
    // the per-IP limits (too small a pick of an edge node = shared by everyone, too large = client-forgeable).
    TRUSTED_PROXY_HOPS: "2",
    // Diagnostic (leave unset): LOG_XFF_SHAPE=1 logs entry counts, =2 adds salted fingerprints, never addresses.
    RUST_LOG: "info",
  });

  // Only public service. Create its domain in the dashboard (Networking → Domain)
  // or with `railway domain`. ASSET_VERSION is intentionally unset: when absent
  // the server falls back to the git commit SHA (an empty value would NOT).
  const server = svc("server", {
    USER_TOKEN_PUBLIC_KEYS,
    ATTESTATION_PUBLIC_KEYS, // optional: without it the live human check cannot start (the page refuses an unpinned key)
    GATEWAY_URL: internal("gateway"),
    GATEWAY_ALLOWED_HOST: host("gateway"),
    // Map tiles (optional; values shown are the code defaults, https only)
    MAP_TILE_URL: "https://tile.openstreetmap.org/{z}/{x}/{y}.png",
    MAP_TILE_MAX_ZOOM: "19",
    MAP_TILE_DARK_FILTER: "0", // "1" darkens light tiles to fit the dark UI
    // Minimum length of a NEW password (8-128). Defined once here; registration and password change
    // both follow it. The server refuses to start with a value outside the range.
    PASSWORD_MIN_LENGTH: "8",
    // Optional fingerprint (safety number) panel in message threads: "on" or "off". Pinning a contact's key and
    // the block after an unexpected key change are always on.
    KEY_FINGERPRINT: "on",
    // Content-Security-Policy: "enforce" (blocks violations; enforced since 2026-12-01 after a clean
    // report phase). "report" only logs "[csp]" lines, "off" disables it.
    CSP_MODE: "enforce",
    // Credit line on the map (HTML allowed). Change it together with MAP_TILE_URL.
    MAP_TILE_ATTRIBUTION:
      '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors',
  });

  return project("bbn", {
    resources: [db, authority, users, blocks, verification, favourites, location, messages, gateway, server],
  });
});
