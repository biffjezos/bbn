// ============================================================
// verify.js — "Verify identity" step of the registration form
//
// Live flow: camera -> session from the verification service -> countdown -> 22 JPEG frames + 1 headshot frame -> camera OFF ->
// frames sealed to the service's key -> upload -> attestation. Nothing from the camera is logged, stored, shown as
// an image or kept in a global; the frames live only in local variables and are dropped once sealed.
// States: idle, starting, countdown, capturing, uploading, passed, failed.
// ============================================================

import { t } from './i18n.js';
import { Api } from './api.js';

// The verification service chooses the challenge; this only maps its id to the text.
const CHALLENGES = {
  fingers_4:     () => t('verify.pose_fingers_4.text'),
  fist_and_palm: () => t('verify.pose_fist_and_palm.text'),
  both_palms:    () => t('verify.pose_both_palms.text'),
  blink:         () => t('verify.pose_blink.text'),
};

// Why a check failed (HTTP 200, passed:false). Anything else (bad image, too few frames, ...) is a generic failure.
const REASONS = {
  no_hand:    () => t('verify.no_hand.error'),
  wrong_pose: () => t('verify.wrong_pose.error'),
  no_face:    () => t('verify.no_face.error'),
  no_blink:   () => t('verify.no_blink.error'),
  static:     () => t('verify.static.error'),
};

const FRAME_COUNT = 22;
const FRAME_INTERVAL_MS = 100;
const MAX_FRAME_WIDTH = 640;
const MAX_FRAME_BYTES = 150 * 1024;
const LOOK_STRAIGHT_MS = 1000;

// The headshot (the last frame) is kept in memory only until registration has stored it sealed. This module-level
// variable is the one place it lives; it is zero-filled and dropped whenever it is no longer needed.
let pendingHeadshot = null;

export function clearHeadshot() {
  if (pendingHeadshot) pendingHeadshot.fill(0);
  pendingHeadshot = null;
}

// Hands the bytes over once; the caller must zero-fill them when done.
export function takeHeadshot() {
  const bytes = pendingHeadshot;
  pendingHeadshot = null;
  return bytes;
}

// Called by Auth.register once the account key exists. A failed headshot must never fail the registration,
// so every error ends in one bare warning (no error object: it could carry data).
export async function storeHeadshotAfterRegistration() {
  const bytes = takeHeadshot();
  if (!bytes) return;
  try {
    const sealed = await window.BBNCrypto.sealHeadshot(bytes);
    await Api.putHeadshot(sealed);
  } catch {
    console.warn('[Verify] headshot not stored');
  } finally {
    bytes.fill(0);
  }
}

// Opaque proof from the verification service. Kept in memory only.
let attestation = '';

// A passed check is valid for a short while only, and the headshot must not wait in memory for someone who walked
// away: after this long both are dropped and the form is locked again (verify once more).
export const HOLD_MS = 15 * 60 * 1000;
let holdTimer = null;

export function getAttestation() { return attestation; }

export function setVerified(value) {
  attestation = String(value || '');
  clearTimeout(holdTimer);
  holdTimer = attestation ? setTimeout(resetVerified, HOLD_MS) : null;
  document.getElementById('regVerifyBtn')?.classList.add('d-none');
  document.getElementById('regVerified')?.classList.remove('d-none');
  const submit = document.getElementById('regSubmitBtn');
  if (submit) submit.disabled = !attestation;
}

export function resetVerified() {
  attestation = '';
  clearTimeout(holdTimer);
  holdTimer = null;
  clearHeadshot();
  document.getElementById('regVerifyBtn')?.classList.remove('d-none');
  document.getElementById('regVerified')?.classList.add('d-none');
  const submit = document.getElementById('regSubmitBtn');
  if (submit) submit.disabled = true;
}

// ── The camera flow ──────────────────────────────────────

function initCameraFlow(verifyEl) {
  const $ = (id) => document.getElementById(id);
  const startBtn = $('verifyStartBtn');
  const statusEl = $('verifyStatus');
  const poseBox = $('verifyPose');
  const poseText = $('verifyPoseText');
  const preview = $('verifyPreview');
  const video = $('verifyVideo');
  const success = $('verifySuccess');
  const actions = $('verifyActions');
  const supported = !!navigator.mediaDevices?.getUserMedia;

  const canvas = document.createElement('canvas');   // never attached to the page
  let state = 'idle';
  let runId = 0;              // a late answer of an older run is ignored
  let stream = null;
  let aborter = null;
  let timers = new Set();

  const setStatus = (text, isError = false) => {
    statusEl.textContent = text;
    statusEl.classList.toggle('text-danger', isError);
  };
  const setStart = (enabled, label) => {
    startBtn.disabled = !enabled;
    startBtn.textContent = label;
  };
  const later = (fn, ms) => {
    const id = setTimeout(() => { timers.delete(id); fn(); }, ms);
    timers.add(id);
  };
  const sleep = (ms) => new Promise((resolve) => later(resolve, Math.max(0, ms)));

  // The camera light must be off as soon as capturing ends, so this is called before anything is uploaded.
  function stopCamera() {
    if (stream) stream.getTracks().forEach((track) => track.stop());
    stream = null;
    video.srcObject = null;
    preview.classList.add('d-none');
    // The off-screen canvas still holds the last frame: wipe it, nothing of the face may stay in memory.
    canvas.width = 0;
    canvas.height = 0;
  }

  // Back to a clean idle state; also cancels everything still running.
  function reset() {
    // Closing the modal after a pass also lands here: registration still needs the headshot then.
    if (state !== 'passed') clearHeadshot();
    runId++;
    timers.forEach(clearTimeout);
    timers = new Set();
    aborter?.abort();
    aborter = null;
    stopCamera();
    state = 'idle';
    poseBox.classList.add('d-none');
    poseText.textContent = '';
    success.classList.add('d-none');
    actions.classList.remove('d-none');
    if (supported) {
      setStatus('');
      setStart(true, t('verify.start.button'));
    } else {
      setStatus(t('verify.unsupported.error'), true);
      setStart(false, t('verify.start.button'));
    }
  }

  function fail(message) {
    clearHeadshot();
    stopCamera();
    state = 'failed';
    poseBox.classList.add('d-none');
    setStatus(message, true);
    setStart(true, t('verify.retry.button'));
  }

  // 429 / 503 with a Retry-After: keep Start disabled until the wait is over.
  function waitThenRetry(seconds, myRun) {
    clearHeadshot();
    stopCamera();
    state = 'failed';
    poseBox.classList.add('d-none');
    setStart(false, t('verify.retry.button'));
    let left = seconds;
    const tick = () => {
      if (myRun !== runId) return;
      if (left <= 0) { setStatus(''); setStart(true, t('verify.retry.button')); return; }
      setStatus(t('verify.wait.notice', { seconds: left }), true);
      left--;
      later(tick, 1000);
    };
    tick();
  }

  function failFromError(err, myRun) {
    if (myRun !== runId || err?.name === 'AbortError') return;
    if ((err?.status === 429 || err?.status === 503) && err.retryAfter) return waitThenRetry(err.retryAfter, myRun);
    if (err?.status === 429 || err?.status === 503 || err?.message === 'KEY_PROOF_UNAVAILABLE' || err?.message === 'BAD_KEY_PROOF') return fail(t('verify.unavailable.error'));
    if (err?.data?.code === 'SESSION_GONE') return fail(t('verify.expired.error'));
    fail(t('verify.failed.error'));
  }

  async function openCamera() {
    try {
      return await navigator.mediaDevices.getUserMedia({
        video: { width: { ideal: 640 }, height: { ideal: 480 }, facingMode: 'user' },
        audio: false,
      });
    } catch (err) {
      const name = err?.name;
      if (name === 'NotAllowedError') throw new Error(t('verify.camera_denied.error'));
      if (name === 'NotFoundError' || name === 'OverconstrainedError') throw new Error(t('verify.camera_missing.error'));
      throw new Error(t('verify.camera_failed.error'));
    }
  }

  const toJpeg = (quality) => new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', quality));

  // One frame, not mirrored, at most 640 px wide.
  async function grabFrame(quality = 0.7, retryQuality = 0.5) {
    const width = Math.min(MAX_FRAME_WIDTH, video.videoWidth);
    const height = Math.round(video.videoHeight * width / video.videoWidth);
    canvas.width = width;
    canvas.height = height;
    canvas.getContext('2d').drawImage(video, 0, 0, width, height);
    let blob = await toJpeg(quality);
    if (blob && blob.size > MAX_FRAME_BYTES) blob = await toJpeg(retryQuality);
    if (!blob) throw new Error('frame');
    return new Uint8Array(await blob.arrayBuffer());
  }

  async function capture(myRun) {
    const frames = [];
    const begin = performance.now();
    for (let i = 0; i < FRAME_COUNT; i++) {
      // Absolute targets, so a slow frame does not push every later one back.
      await sleep(begin + i * FRAME_INTERVAL_MS - performance.now());
      if (myRun !== runId) return null;
      frames.push(await grabFrame());
      if (myRun !== runId) return null;
    }
    return frames;
  }

  async function run() {
    clearHeadshot();
    const myRun = ++runId;
    state = 'starting';
    setStart(false, t('verify.start.button'));
    success.classList.add('d-none');
    setStatus(t('verify.starting.status'));
    aborter = new AbortController();
    const signal = aborter.signal;
    let frames = null;
    try {
      stream = await openCamera();
      if (myRun !== runId) { stopCamera(); return; }
      video.muted = true;
      video.srcObject = stream;
      preview.classList.remove('d-none');
      await video.play().catch(() => {});

      const answer = await Api.verifySession(signal);
      if (myRun !== runId) return;
      // Loaded on demand: the key library is only needed once somebody really starts the check.
      const { openChannel, sealFrames, MIN_FRAMES, MAX_FRAMES } = await import('./verify-channel.js');
      const channel = await openChannel(answer);
      if (myRun !== runId) return;
      poseText.textContent = (CHALLENGES[channel.challenge] || CHALLENGES.blink)();
      poseBox.classList.remove('d-none');

      state = 'countdown';
      for (let n = 3; n >= 1; n--) {
        setStatus(`${t('verify.get_ready.status')} ${n}`);
        await sleep(1000);
        if (myRun !== runId) return;
      }
      for (let waited = 0; !(video.videoWidth > 0); waited++) {
        if (waited >= 100) throw new Error('camera not ready'); // 5 s: do not wait for a stuck camera forever
        await sleep(50);
        if (myRun !== runId) return;
      }

      state = 'capturing';
      setStatus(t('verify.hold_pose.status'));
      frames = await capture(myRun);
      if (!frames || myRun !== runId) return;

      // One more frame, looking straight at the camera: it is verified with the others and kept for the account.
      setStatus(t('verify.look_straight.status'));
      await sleep(LOOK_STRAIGHT_MS);
      if (myRun !== runId) return;
      const headshot = await grabFrame(0.85, 0.6);
      if (myRun !== runId) return;
      frames.push(headshot);
      clearHeadshot();
      pendingHeadshot = new Uint8Array(headshot);   // a copy: the frames array is emptied after sealing
      if (frames.length < MIN_FRAMES || frames.length > MAX_FRAMES) throw new Error('frame count');

      stopCamera();
      state = 'uploading';
      setStatus(t('verify.checking.status'));
      const sealed = await sealFrames(channel, frames);
      frames.length = 0;
      frames = null;
      if (myRun !== runId) return;
      const result = await Api.verifyFrames(channel.sessionId, sealed, signal);
      sealed.length = 0;
      if (myRun !== runId) return;

      if (result?.passed === true && result.attestation) {
        stopCamera();
        state = 'passed';
        setStatus('');
        poseBox.classList.add('d-none');
        actions.classList.add('d-none');
        success.classList.remove('d-none');
        setVerified(result.attestation);
      } else {
        fail((REASONS[result?.reason] || (() => t('verify.failed.error')))());
      }
    } catch (err) {
      if (myRun !== runId) return;
      if (err?.name === 'AbortError') return;
      // Camera errors already carry their translated text; API errors carry a status.
      if (state === 'starting' && !stream && !err?.status) fail(err.message);
      else failFromError(err, myRun);
    } finally {
      if (frames) frames.length = 0;
    }
  }

  startBtn.addEventListener('click', () => {
    if (state === 'idle' || state === 'failed') run();
  });
  verifyEl.addEventListener('show.bs.modal', reset);
  verifyEl.addEventListener('hide.bs.modal', reset);
  // A hidden page must not keep the camera running.
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && ['starting', 'countdown', 'capturing'].includes(state)) reset();
  });
  reset();
}

// Bootstrap does not stack modals, so the register modal is hidden while the
// verify modal is open and shown again afterwards. The form is never reset.
export function initVerify() {
  const registerEl = document.getElementById('registerModal');
  const verifyEl = document.getElementById('verifyModal');
  const verifyBtn = document.getElementById('regVerifyBtn');
  if (!registerEl || !verifyEl || !verifyBtn) return;

  initCameraFlow(verifyEl);

  let openVerifyAfterHide = false;
  let reopenRegisterAfterHide = false;

  verifyBtn.addEventListener('click', () => {
    openVerifyAfterHide = true;
    bootstrap.Modal.getOrCreateInstance(registerEl).hide();
  });
  registerEl.addEventListener('hidden.bs.modal', () => {
    if (!openVerifyAfterHide) return;
    openVerifyAfterHide = false;
    reopenRegisterAfterHide = true;
    bootstrap.Modal.getOrCreateInstance(verifyEl).show();
  });
  verifyEl.addEventListener('hidden.bs.modal', () => {
    if (!reopenRegisterAfterHide) return;
    reopenRegisterAfterHide = false;
    bootstrap.Modal.getOrCreateInstance(registerEl).show();
  });
  // Without a held attestation the form must start locked every time it opens.
  registerEl.addEventListener('show.bs.modal', () => {
    if (!attestation) resetVerified();
  });
}
