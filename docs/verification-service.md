# Verification service (live human check): design notes

> **Review status:** designed and written by AI agents only; no independent human cryptographic or security review.

## Purpose and flow (owner-approved 2026-12-02)

A guest proves a live person is present before registration. Footage is never stored.

1. The browser opens a verification session. The service creates an ephemeral P-256 key pair in RAM, signs the public
   key with its long-lived Ed25519 key (public half pinned in the client) and returns both plus a random challenge and
   a single-use registration nonce.
2. The browser seals each captured JPEG frame to that public key (hmmly-keys sealed box, HPKE RFC 9180, `context`
   contains the session nonce) and sends the ciphertext through server -> gateway -> verification-service.
3. The service opens the frames in memory, checks the pose, drops the private key and all frames, and returns an
   Ed25519-signed attestation (pass, challenge, time, registration nonce). Registration accepts only an account that
   carries a valid, unused attestation.
4. Headshot (step 3): after registration the browser seals ONE frame to the user's own public key; only ciphertext is
   stored, in a separate `verification` collection (own `VERIFICATION_MONGO_URI`), deleted with the account. Nobody
   else can open it; the owner may later decrypt it for an age check, with their consent. Pending: hmmly-keys' analysis
   of sealing to the account key (message encryption derives its AES key from the raw ECDH output without a KDF).

Service identity: `bbn_auth::Role::VERIFICATION` (a SERVICE role with its own Ed25519 key, like `Role::LOCATION`;
template: `location-service`, which accepts guests). Rate limits live in the gateway.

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
