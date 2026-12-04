# Verification service (live human check): design notes

> **Review status:** designed and written by AI agents only; no independent human cryptographic or security review.

## Where the code lives (2026-12-04)

The check itself (sealed frames, sessions, pose detector with its four embedded models, key proof and pass) is the
owner's library **hmmly-verification** (`hmmly-verification-core`, git tag `v0.1.0`, contract: its `API.md`). This
service is the application around it and keeps what the library cannot enforce: the HTTP routes and JSON, the request
size bounds before any base64 decoding (3 MiB body, base64 length per frame), the bound on parallel checks (taken
before the library is called), the registered-account rule for the headshot, `VERIFICATION_MODE`, gateway-only
access, the MongoDB `HeadshotStore`, and the key pair (`bbn_auth::AttestationKeys`, from the env). The authority
accepts a pass once (`AttestationConsumer`). Guard tests: `http.rs` (order of the bounds, gateway-only routes) and
`bbn-auth` (library-signed tokens accepted by the consumer). Detector thresholds and models: change them in the
library, not here. Fixture check with the browser code: `scripts/browser-tests/README.md`.

## Purpose and flow (owner-approved 2026-12-02)

A guest proves a live person is present before registration. Footage is never stored.

1. **Session.** `POST /api/verify/session` (guest allowed; server -> gateway -> service). The service creates an ephemeral
   P-256 key pair in RAM, picks the challenge with the operating system's random source, and returns the public key,
   the challenge name, a session id and a signed key proof (an hmmly-auth `Attested` token, issuer and key id
   `verification`, audience `browser`, 150 s, naming session, challenge and exactly this key text). The page checks it
   with WebCrypto Ed25519 against the public key the server shows in `<meta name="verification-keys">`
   (`ATTESTATION_PUBLIC_KEYS`) and refuses to seal anything otherwise. One open session per account or guest; two
   minutes; one attempt.
2. **Capture.** The browser asks for the camera only after the user clicks Start, counts down, captures 22 JPEG frames
   at about 10 per second (not mirrored, at most 640 px wide) and one more frame for the headshot ("look straight at
   the camera"), switches the camera off, and only then seals and uploads.
3. **Channel.** Every frame is sealed to the session key (hmmly-keys sealed box = HPKE RFC 9180, P-256). The context
   binds session id, frame count and position, so frames cannot be moved, repeated, dropped or reordered. The server
   and the gateway carry ciphertext only. `POST /api/verify/frames` (at most 3 MB, 5-24 frames).
4. **Check.** The service opens the frames in memory (wiped when dropped), runs the detector, drops the private key,
   and answers pass/fail with a coarse reason. A pass carries an Ed25519-signed attestation (`Attested` token, audience
   `authority`, 15 minutes, a `jti`, the challenge and the SHA-256 of the headshot frame). The page holds it for 15
   minutes at most. Registration and, in step 4, the gate will require it; the authority will accept it once.
5. **Headshot.** After registration, in the same sequence as the key setup, the browser seals the headshot frame to a
   sealing key DERIVED from the account key (`derive_sealing_keypair`, label `headshot/v1`; one-way, never stored,
   recomputed in the crypto worker at setup and unlock, wiped on lock/logout) and stores the ciphertext with
   `PUT /api/verify/headshot`. The service keeps ONE ciphertext per account in its own database
   (`VERIFICATION_MONGO_URI`, `VERIFICATION_DB_NAME`, today the same MongoDB with another database name), deletes
   it when the account is deleted (the gateway asks first; a leftover is unreadable anyway because the wrapped key
   goes with the account) and nobody can open it but the owner (`openHeadshot` in the worker, for example for an age
   check, only when the owner chooses to).

Service identity: `bbn_auth::Role::VERIFICATION` (a SERVICE role; `FromGateway` needs the gateway's service token AND
its assertion made for this service; no database access through the auth layer). Rate limit: `verify_rate_*` admin
settings (per IP, a check is two requests; default 60 per hour, raise it while testing).

### Mode and verification after registration
The env variable **`VERIFICATION_MODE`** on the verification service decides how the check is used: **`required`** (the
default when unset: a person must pass it to register), **`later`** (registering needs no check; the person verifies
afterwards by clicking the avatar on their own profile page, the same pop-up) or **`off`** (nobody is asked). Any other
value stops the service at start with a clear message (a typo never switches the check on or off by accident).
That service is the single source of truth. The gateway asks it (`GET /verify/mode`, gateway service token only), keeps
the answer in memory and asks again every 60 seconds, so a registration never causes a lookup and a change reaches the
page within a minute of the service restarting with the new value. If the service cannot be reached, or answers
anything but one of the three words, the gateway keeps the last good value (before the first answer: `required`). The
page reads it as `verificationMode` from `GET /api/config/client`, which the gateway serves from that kept copy; the
register form reads it each time it opens, and anything unreadable counts as `required`. There is no admin setting for
it any more (two sources would disagree).
A pass obtained after registration goes to `POST /api/auth/verification` (gateway -> authority, registered accounts
only): the authority accepts it ONCE (`used_attestations`, one document per `jti`, unique `_id`, TTL index) and sets
`users.verifiedAt`; the page only ever sees `verified: true/false` (own account and public profiles). The headshot is
stored the same way as at registration (only while the account is unlocked). A pass proves a live person was present, not
that the account's owner passed it: it cannot be made without a live capture.

### Known limits (say them in the privacy text)
- The service must see the frames to check them: "only the verifier process sees the footage, in memory, never
  stored", not "nobody can see it". A malicious operator or a compromised service process can.
- The pinned key that authenticates the session key is delivered by the same origin as the page code.
- A virtual camera or a real-time avatar can pass the check: this raises the cost of a fake account, it is no wall.
- The stored headshot is provably the verified one only through the digest in the pass: a later age check compares
  the SHA-256 of the decrypted headshot with it (the comparison itself is not built yet).
- Nothing here was reviewed by a human; the libraries (hmmly-keys, hmmly-auth) are AI-reviewed only.

### Open
- Step 4: the authority consumes a pass once (`UsedTokens::first_use` as ONE atomic insert, e.g. a Mongo unique `_id` with a
  TTL) and the gate requires it for register, login and the API; existing accounts: decision pending.
- Accuracy of the detector on real webcams (thresholds live in the library: `core/src/detect/thresholds.rs`).
- The Mongo store is not integration-tested (no MongoDB in the development sandbox).

## Pose detection on the server (research result, 2026-12-02)

Runtime: **`tract-onnx` 0.23.x** (pure Rust, no native libraries, no build-time download). `ort` is not used: its
build downloads binaries from `cdn.pyke.io` and adds native libraries.

Models (Apache-2.0, Google MediaPipe; opencv_zoo conversions). Commit the files and ship a NOTICE with both
attributions; embed with `include_bytes!` (no runtime downloads):

| Model | Input | Source | SHA-256 |
|---|---|---|---|
| palm detection | 1x192x192x3 RGB /255 | opencv_zoo `palm_detection_mediapipe_2023feb.onnx` (3.9 MB) | `78ff51c38496b7fc8b8ebdb6cc8c1abb02fa6c38427c6848254cdaba57fcce7c` |
| hand landmarks (21 pts) | 1x224x224x3 RGB /255 | opencv_zoo `handpose_estimation_mediapipe_2023feb.onnx` (4.1 MB) | `db0898ae717b76b075d9bf563af315b29562e11f8df5027a1ef07b02bef6d81c` |
| face detector (BlazeFace short range) | 1x128x128x3, [-1,1] | converted from `face_detector.tflite` in Google's `face_landmarker.task` (sha256 `64184e22...c9ff`) with `tf2onnx --opset 15` | record when committed |
| face landmarks (478 pts incl. iris) | 1x256x256x3 RGB /255 (unverified) | converted from `face_landmarks_detector.tflite` (same task file) | record when committed |

Download host that works from the sandbox: `media.githubusercontent.com/media/opencv/opencv_zoo/main/models/...`
(pin the commit). Google's bucket: `storage.googleapis.com/mediapipe-models/...`. Hugging Face and the pyke CDN are blocked.

Measured (release build, 4-core CPU, single thread): palm 30 ms, hand landmarks 17 ms, face detector 5 ms, face mesh
21 ms; about 50-65 ms per frame for hands, 26 ms for the face. Load once at startup (50-270 ms per model).
Numeric parity with onnxruntime checked on synthetic input only. **Accuracy on real webcam frames is untested.**

Detector sketch: letterbox + anchors + NMS for palm/face; hand ROI = shifted, rotated (wrist -> middle-finger base up),
2.6x enlarged box warped to 224 (constants: copy from opencv_zoo `mp_handpose.py`); fingers extended when
dist(tip, wrist) > dist(pip, wrist) + margin (thumb: lateral); fist = 0, open palm = 4-5, "four fingers" = index..pinky
extended, thumb ignored; majority vote across frames; hand presence >= 0.8; handedness flips on mirrored images.
Blink = eye aspect ratio on indices right 33,160,158,133,153,144 and left 362,385,387,263,373,380 (closed < ~0.2,
open 0.25-0.35); needs about 8-10 frames per second so a blink is not missed; calibrate from min/max over the frames.
Estimated 600-900 lines of Rust. Run palm detection once per hand and re-detect on a miss; frames can be processed in
parallel.

Risks: tune thresholds on a labelled set of real frames (gloves, dark rooms, mirrored video, glasses); the face
landmark normalisation is an assumption; converted face ONNX hashes are only reproducible with pinned converter
versions (commit the file); supply chain for the zoo files (pin commit + hash).
