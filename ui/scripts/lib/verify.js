// ============================================================
// verify.js — "Verify identity" step of the registration form
//
// Step 1 is the UI shell only: nothing here touches the camera or the
// network, and nothing calls setVerified() yet. The registration form stays
// locked until a later step hands over an attestation.
// ============================================================

import { t } from './i18n.js';

// TODO(step 2): the verification service chooses the challenge, not the client.
const CHALLENGES = {
  fingers_4:     'verify.pose_fingers_4.text',
  fist_and_palm: 'verify.pose_fist_and_palm.text',
  both_palms:    'verify.pose_both_palms.text',
  blink:         'verify.pose_blink.text',
};

// Opaque proof from the verification service. Kept in memory only.
let attestation = '';

export function getAttestation() { return attestation; }

export function setVerified(value) {
  attestation = String(value || '');
  document.getElementById('regVerifyBtn')?.classList.add('d-none');
  document.getElementById('regVerified')?.classList.remove('d-none');
  const submit = document.getElementById('regSubmitBtn');
  if (submit) submit.disabled = !attestation;
}

export function resetVerified() {
  attestation = '';
  document.getElementById('regVerifyBtn')?.classList.remove('d-none');
  document.getElementById('regVerified')?.classList.add('d-none');
  const submit = document.getElementById('regSubmitBtn');
  if (submit) submit.disabled = true;
}

function showRandomPose() {
  const ids = Object.keys(CHALLENGES);
  const id = ids[Math.floor(Math.random() * ids.length)];
  const el = document.getElementById('verifyPoseText');
  if (el) el.textContent = t(CHALLENGES[id]);
}

// Bootstrap does not stack modals, so the register modal is hidden while the
// verify modal is open and shown again afterwards. The form is never reset.
export function initVerify() {
  const registerEl = document.getElementById('registerModal');
  const verifyEl = document.getElementById('verifyModal');
  const verifyBtn = document.getElementById('regVerifyBtn');
  if (!registerEl || !verifyEl || !verifyBtn) return;

  let openVerifyAfterHide = false;
  let reopenRegisterAfterHide = false;

  verifyBtn.addEventListener('click', () => {
    openVerifyAfterHide = true;
    bootstrap.Modal.getOrCreateInstance(registerEl).hide();
  });
  registerEl.addEventListener('hidden.bs.modal', () => {
    if (!openVerifyAfterHide) return;
    openVerifyAfterHide = false;
    showRandomPose();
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
