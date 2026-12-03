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
import { verificationMode, getAppMode } from './app-state.js';
import { requireUnlocked } from './lock.js';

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
// Someone holding a phone needs time: all pauses of the live flow are named here (seconds, one tick per second).
const CAMERA_WAIT_MS = 8000;        // getUserMedia still pending after this long (a phone linked as a webcam): offer the other cameras
const NO_PICTURE_MS = 6000;         // a camera that delivers no picture for this long is given up (e.g. a phone linked as a webcam)
const GET_READY_SECONDS = 8;        // countdown after the pose text appears, before the 22 frames
const LOOK_STRAIGHT_SECONDS = 3;    // countdown before the headshot frame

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
  if (!bytes) return false;
  try {
    const sealed = await window.BBNCrypto.sealHeadshot(bytes);
    await Api.putHeadshot(sealed);
    return true;
  } catch {
    console.warn('[Verify] headshot not stored');
    return false;
  } finally {
    bytes.fill(0);
  }
}

// Verify later, from the own profile: a headshot is ALWAYS stored with a verification. It is sealed to the account's
// public sealing key (kept with the unlocked key), so it is stored even after a page change. When it cannot be stored
// (account locked, no sealing key, server refusal) this throws BEFORE the pass is handed in, so the pass stays unused
// and nothing is verified without its headshot. The attestation is never logged or stored here.
export async function completeAccountVerification(proof) {
  await window.BBNCrypto?.ready?.();   // the lock state is known only once the worker has answered
  if (!(await storeHeadshotAfterRegistration())) throw new Error('HEADSHOT_NOT_STORED');
  await Api.verifyAccount(proof);
}

// What the registration form needs, from the admin setting. Fail closed: "required" until the setting is read.
let regMode = 'required';
// The first admin registers with the setup code while the app is closed (mode "setup"): there are no guest tokens
// then, so the camera check cannot even start; the setup code is the proof. Everybody else follows the mode.
const checkNeeded = () => regMode === 'required' && getAppMode() !== 'setup';
export const verificationRequiredForRegistration = () => checkNeeded();

function applyRegistrationMode() {
  const submit = document.getElementById('regSubmitBtn');
  if (checkNeeded()) {
    if (submit) submit.disabled = !attestation;
    return;
  }
  document.getElementById('regVerifyBtn')?.classList.add('d-none');
  document.getElementById('regVerified')?.classList.add('d-none');
  if (submit) submit.disabled = false;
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
  applyRegistrationMode();
}

// ── The camera flow ──────────────────────────────────────

// accountMode: the modal was opened from the own profile (no register hand-over, the pass goes to the account).
const flow = { accountMode: false, onDone: null, ready: false };

function initCameraFlow(verifyEl) {
  if (flow.ready) return;
  flow.ready = true;
  const $ = (id) => document.getElementById(id);
  const startBtn = $('verifyStartBtn');
  const statusEl = $('verifyStatus');
  const poseBox = $('verifyPose');
  const poseText = $('verifyPoseText');
  const preview = $('verifyPreview');
  const video = $('verifyVideo');
  const success = $('verifySuccess');
  const actions = $('verifyActions');
  const camWrap = $('verifyCameraWrap');
  const camSelect = $('verifyCameraSelect');
  const privacy = $('verifyPrivacy');
  const poseHeading = $('verifyPoseHeading');
  const supported = !!navigator.mediaDevices?.getUserMedia;

  const canvas = document.createElement('canvas');   // never attached to the page
  let state = 'idle';
  let runId = 0;              // a late answer of an older run is ignored
  let stream = null;
  let aborter = null;
  let timers = new Set();
  let chosenId = null;        // the camera picked in the list: in memory for this modal session only

  const setStatus = (text, isError = false) => {
    statusEl.textContent = text;
    statusEl.classList.toggle('text-danger', isError);
  };
  const setStart = (enabled, label) => {
    startBtn.disabled = !enabled;
    startBtn.textContent = label;
  };
  // While the camera is on, the long privacy text and the pose heading are hidden so the feed, the pose and the
  // status fit a phone screen without scrolling.
  const setCompact = (on) => {
    privacy?.classList.toggle('d-none', on);
    poseHeading?.classList.toggle('d-none', on);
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
  function reset(keepCamera = false) {
    // Closing the modal after a pass also lands here: registration still needs the headshot then.
    if (state !== 'passed') clearHeadshot();
    runId++;
    timers.forEach(clearTimeout);
    timers = new Set();
    aborter?.abort();
    aborter = null;
    stopCamera();
    if (!keepCamera) {
      chosenId = null;
      camSelect?.replaceChildren();
      camWrap?.classList.add('d-none');
    }
    state = 'idle';
    setCompact(false);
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
    setCompact(false);
    poseBox.classList.add('d-none');
    setStatus(message, true);
    setStart(true, t('verify.retry.button'));
  }

  // 429 / 503 with a Retry-After: keep Start disabled until the wait is over.
  function waitThenRetry(seconds, myRun) {
    clearHeadshot();
    stopCamera();
    state = 'failed';
    setCompact(false);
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
    // A 429 whose real wait is longer than the app's cap (an hourly allowance used up): say so in minutes instead of
    // counting down a capped number that would only lead to the same refusal again.
    if (err?.status === 429 && err.retryAfterRaw > 120) return fail(t('verify.too_many.error', { minutes: Math.ceil(err.retryAfterRaw / 60) }));
    if ((err?.status === 429 || err?.status === 503) && err.retryAfter) return waitThenRetry(err.retryAfter, myRun);
    if (err?.status === 429 || err?.status === 503 || err?.message === 'KEY_PROOF_UNAVAILABLE' || err?.message === 'BAD_KEY_PROOF') return fail(t('verify.unavailable.error'));
    if (err?.data?.code === 'SESSION_GONE') return fail(t('verify.expired.error'));
    fail(t('verify.failed.error'));
  }

  // Labels are only available after permission was granted, so the list is built after getUserMedia.
  // The select is shown only when there is a real choice.
  async function listCameras(activeId) {
    let cams = [];
    try { cams = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === 'videoinput'); } catch { /* no list */ }
    camSelect.replaceChildren(...cams.map((d, i) => {
      const opt = document.createElement('option');
      opt.value = d.deviceId;
      opt.textContent = d.label || t('verify.camera_n.option', { n: i + 1 });
      return opt;
    }));
    if (activeId) camSelect.value = activeId;
    camWrap.classList.toggle('d-none', cams.length < 2);
  }

  async function openCamera() {
    try {
      return await navigator.mediaDevices.getUserMedia({
        video: { ...(chosenId ? { deviceId: { exact: chosenId } } : { facingMode: 'user' }), width: { ideal: 640 }, height: { ideal: 480 } },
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
      // A camera that never answers: after CAMERA_WAIT_MS say so and, if there is a choice, list the cameras.
      // The pending request is abandoned by a new run; a late stream of it is stopped below, never used.
      later(async () => {
        if (myRun !== runId || stream) return;
        setStatus(t('verify.waiting_camera.status'));
        await listCameras(null);
      }, CAMERA_WAIT_MS);
      const opened = await openCamera();
      if (myRun !== runId) { opened.getTracks().forEach((track) => track.stop()); return; }
      stream = opened;
      video.muted = true;
      video.srcObject = stream;
      preview.classList.remove('d-none');
      setCompact(true);
      video.play().catch(() => {});   // not awaited: it never settles when no picture arrives
      await listCameras(stream.getVideoTracks()[0]?.getSettings?.().deviceId);
      if (myRun !== runId) return;

      // No picture for NO_PICTURE_MS (a phone linked as a webcam that is not connected): give up, offer another camera.
      for (let waited = 0; !(video.videoWidth > 0); waited += 100) {
        if (waited >= NO_PICTURE_MS) return fail(t('verify.no_picture.error'));
        await sleep(100);
        if (myRun !== runId) return;
      }

      const answer = await Api.verifySession(signal);
      if (myRun !== runId) return;
      // Loaded on demand: the key library is only needed once somebody really starts the check.
      const { openChannel, sealFrames, MIN_FRAMES, MAX_FRAMES } = await import('./verify-channel.js');
      const channel = await openChannel(answer);
      if (myRun !== runId) return;
      poseText.textContent = (CHALLENGES[channel.challenge] || CHALLENGES.blink)();
      poseBox.classList.remove('d-none');

      state = 'countdown';
      for (let n = GET_READY_SECONDS; n >= 1; n--) {
        setStatus(`${t('verify.get_ready.status')} ${n}`);
        await sleep(1000);
        if (myRun !== runId) return;
      }
      state = 'capturing';
      setStatus(t('verify.hold_pose.status'));
      frames = await capture(myRun);
      if (!frames || myRun !== runId) return;

      // One more frame, looking straight at the camera: it is verified with the others and kept for the account.
      // The pose text goes away here: it no longer applies.
      poseBox.classList.add('d-none');
      for (let n = LOOK_STRAIGHT_SECONDS; n >= 1; n--) {
        setStatus(`${t('verify.look_straight.status')} ${n}`);
        await sleep(1000);
        if (myRun !== runId) return;
      }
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
        if (flow.accountMode) {
          // Verify later: the proof goes to the account, not to the registration form. A refusal ends in the
          // normal failed state, so Try again still starts a new session.
          setStatus(t('verify.checking.status'));
          try {
            await completeAccountVerification(result.attestation);
          } catch (err) {
            if (myRun !== runId) return;
            return fail(err?.status === 503 ? t('verify.unavailable.error') : t('verify.account_failed.error'));
          }
          if (myRun !== runId) return;
        }
        state = 'passed';
        setCompact(false);
        setStatus('');
        poseBox.classList.add('d-none');
        actions.classList.add('d-none');
        success.classList.remove('d-none');
        if (flow.accountMode) flow.onDone?.();
        else setVerified(result.attestation);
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
  camSelect?.addEventListener('change', () => {
    if (state === 'uploading' || state === 'passed') return;
    chosenId = camSelect.value;
    reset(true);   // stops the old tracks, then the new camera starts
    run();
  });
  verifyEl.addEventListener('show.bs.modal', () => reset());
  verifyEl.addEventListener('hide.bs.modal', () => reset());
  // A hidden page must not keep the camera running.
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && ['starting', 'countdown', 'capturing'].includes(state)) reset();
  });
  reset();
}

let waitingForUnlock = false;

// Opens the modal from the own profile page: no hand-over to the registration modal, the pass verifies the account.
export async function openVerifyForAccount(onDone) {
  const verifyEl = document.getElementById('verifyModal');
  if (!verifyEl) return;
  // The headshot is sealed with a key only the unlocked account has. After a login the key is still locked: open the
  // password dialog first and continue once it is unlocked, instead of failing after the camera check.
  await window.BBNCrypto?.ready?.();
  let unlocked = true;
  try { unlocked = !window.BBNCrypto || requireUnlocked('camera'); } catch { /* the dialog could not open: carry on, the headshot step then refuses */ }
  if (!unlocked) {
    if (!waitingForUnlock) {
      waitingForUnlock = true;
      window.addEventListener('bbn:unlocked', () => { waitingForUnlock = false; openVerifyForAccount(onDone); }, { once: true });
    }
    return;
  }
  initCameraFlow(verifyEl);
  flow.accountMode = true;
  flow.onDone = onDone || null;
  bootstrap.Modal.getOrCreateInstance(verifyEl).show();
}

// Bootstrap does not stack modals, so the register modal is hidden while the
// verify modal is open and shown again afterwards. The form is never reset.
// The modal also exists on pages without a register modal (the profile page): then only the camera flow is set up.
export function initVerify() {
  const registerEl = document.getElementById('registerModal');
  const verifyEl = document.getElementById('verifyModal');
  const verifyBtn = document.getElementById('regVerifyBtn');
  if (!verifyEl) return;

  initCameraFlow(verifyEl);
  // Whatever opened the modal, the next opening starts from the registration default.
  verifyEl.addEventListener('hidden.bs.modal', () => { flow.accountMode = false; flow.onDone = null; });
  if (!registerEl || !verifyBtn) return;

  let openVerifyAfterHide = false;
  let reopenRegisterAfterHide = false;

  verifyBtn.addEventListener('click', () => {
    flow.accountMode = false;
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
  // The admin setting is read every time the form opens, so a change applies on the next open. Until it is
  // read the form is locked (fail closed); a held attestation is kept like before.
  registerEl.addEventListener('show.bs.modal', async () => {
    regMode = 'required';
    if (!attestation) resetVerified();
    const mode = await verificationMode({ refresh: true });
    regMode = mode;
    if (mode === 'required') {
      document.getElementById('regVerifyBtn')?.classList.toggle('d-none', !!attestation);
      applyRegistrationMode();
    } else {
      applyRegistrationMode();
    }
  });
}
