// ============================================================
// bOOmbOOm.NOW! — Profile page module (ES6)
// Handles /profile/ (own profile) and /profile/view/ (public profile)
// ============================================================

import { Api } from './api.js';
import { Auth } from './auth.js';
import { promptBlock } from './blocks.js';
import { t } from './i18n.js';
import { openVerifyForAccount } from './verify.js';
import { verificationMode } from './app-state.js';
import { PASSWORD_MIN_LENGTH, validateNewPassword } from './password-policy.js';

// ── Utilities ─────────────────────────────────────────────

// The avatar with its corner badge. state: 'verified' (check badge), 'button' (the avatar opens the verify modal,
// camera badge) or 'none'. Bootstrap classes only.
function avatarHtml(cls, inner, state, id) {
  const circle = `<div class="bbn-pub-avatar ${cls} mb-0">${inner}</div>`;
  if (state === 'button') {
    const label = escHtml(t('profile.verify_avatar.aria'));
    return `<div class="position-relative d-inline-block mb-3" id="${id}">
      <button type="button" class="btn p-0 border-0 rounded-circle" id="verifyAvatarBtn" aria-label="${label}" title="${escHtml(t('profile.verify_avatar.tooltip'))}">${circle}</button>
      <span class="position-absolute bottom-0 end-0 badge rounded-circle bg-secondary p-2" aria-hidden="true"><i class="bi bi-camera-fill"></i></span>
    </div>`;
  }
  const badge = state === 'verified'
    ? `<span class="position-absolute bottom-0 end-0 badge rounded-circle bg-success p-2" role="img" aria-label="${escHtml(t('profile.verified.aria'))}" title="${escHtml(t('profile.verified.tooltip'))}"><i class="bi bi-patch-check-fill"></i></span>`
    : '';
  return `<div class="position-relative d-inline-block mb-3" id="${id}">${circle}${badge}</div>`;
}
function escHtml(str) {
  return String(str || '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

function getJwtRole() { return Auth.getRole() || 'user'; }

const ROLE_BADGE = {
  admin:         { cls: 'bg-danger', icon: 'bi-shield-lock-fill', label: () => t('profile.role_admin.label') },
  venue_manager: { cls: 'bg-info',   icon: 'bi-house-fill',       label: () => t('profile.role_venue_manager.label') },
  'api-user':    { cls: 'bg-secondary', icon: 'bi-terminal-fill', label: () => t('profile.role_api_user.label') },
};

function roleBadgesHtml(roles) {
  return roles
    .filter(r => r !== 'user' && ROLE_BADGE[r])
    .map(r => {
      const b = ROLE_BADGE[r];
      return `<span class="badge ${b.cls} d-inline-flex align-items-center gap-1 u-fs-0-8rem"><i class="bi ${b.icon}"></i>&nbsp;${b.label()}</span>`;
    })
    .join('');
}

function sexClass(sex) { return sex === 'f' ? 'female' : sex === 'm' ? 'male' : 'unknown'; }
function sexEmoji(sex)  { return sex === 'f' ? '👌' : sex === 'm' ? '👆' : '👊'; }
function sexLabel(sex)  { return sex === 'f' ? t('profile.sex_female.label') : sex === 'm' ? t('profile.sex_male.label') : '—'; }
// Bootstrap only: a centred column with the Bootstrap spinner (its colour is the app's pink, see .spinner-border).
function loadingHtml(text = t('profile.loading.text')) {
  return `<div class="d-flex flex-column align-items-center justify-content-center gap-3 py-5 text-center" role="status">
    <div class="spinner-border" aria-hidden="true"></div>
    <p class="mb-0 small text-uppercase text-muted-bb">${escHtml(text)}</p></div>`;
}

// The own-profile form sits in a half-width column on wide screens. While loading, the column spans the full width
// (Bootstrap grid classes) so the spinner is centred on the page, then the column goes back to half width.
function setWideColumn(wrap, wide) {
  const col = wrap.parentElement;
  col?.classList.toggle('col-lg-12', wide);
  col?.classList.toggle('col-lg-6', !wide);
}

// ── My Profile ────────────────────────────────────────────

function tierFeatureHtml(tierInfo) {
  const nearbyM = tierInfo?.nearbyRadiusM;
  const nearbyLabel = nearbyM == null ? '—'
    : nearbyM >= 1_000 ? (nearbyM / 1_000).toLocaleString() + ' km'
    : nearbyM + ' m';
  const isGuest = tierInfo?.name === 'guest';
  const items = [
    `<li>${t('profile.tier_map.text')}</li>`,
    `<li>${t('profile.tier_nearby.text', { radius: nearbyLabel })}</li>`,
  ];
  if (isGuest) {
    items.push(`<li class="text-muted">${t('profile.tier_messaging_locked.text')}</li>`);
    items.push(`<li class="text-muted">${t('profile.tier_favourites_locked.text')}</li>`);
  } else {
    items.push(`<li>${t('profile.tier_manage_favourites.text')}</li>`);
    items.push(`<li>${t('profile.tier_message_mutual.text')}</li>`);
    items.push(`<li class="u-x34">${t('profile.tier_messaging_rule.text')}</li>`);
  }
  return `<ul class="mb-0 ps-3 text-start u-fs-0-85rem">${items.join('')}</ul>`;
}

async function renderMyProfile() {
  const wrap = document.getElementById('profileFormWrap');
  if (!wrap) return;

  if (!Auth.isRegistered()) {
    wrap.innerHTML = `<div class="bbn-empty"><i class="bi bi-person-circle"></i>
      <p>${t('profile.login_prompt.text')}</p>
      <button class="btn btn-bbn-primary mt-3" data-bs-toggle="modal" data-bs-target="#loginModal">${t('profile.login.button')}</button></div>`;
    return;
  }

  setWideColumn(wrap, true);
  wrap.innerHTML = loadingHtml(t('profile.loading_profile.text'));

  const tier = Auth.getTier() === 'guest' ? 'regular' : Auth.getTier();
  let tierInfo = null;
  try { tierInfo = await Api.getTierInfo(tier); } catch { /* use fallback */ }
  const tierLabel = tierInfo?.label || tier.charAt(0).toUpperCase() + tier.slice(1);
  const tierCls   = tierInfo?.cls   || 'primary';

  let current = {};
  try {
    current = await Api.getMe();
  } catch (err) {
    console.warn('[Profile] getMe failed:', err.message);
    const p = Auth.getProfile?.();
    current = {
      nickname: p?.nickname || null,
      sex:      p?.sex      || null,
      age:      null,
    };
  }

  const isVenue = current.accountType === 'venue';

  // Own avatar: verified badge, or a button to verify later (not when the admin switched the feature off).
  const myAvatarCls   = isVenue ? 'venue' : sexClass(current.sex);
  const myAvatarInner = isVenue ? '<i class="bi bi-house-fill"></i>' : sexEmoji(current.sex);
  const vMode = await verificationMode();
  const avatarState = vMode === 'off' ? 'none' : current.verified === true ? 'verified' : 'button';

  const editableFields = isVenue ? `
      <div class="mb-3">
        <label class="form-label">${t('profile.venue_name.label')}</label>
        <input type="text" class="form-control" id="editNickname"
          value="${escHtml(current.venueName || current.nickname || '')}" minlength="2" maxlength="64" placeholder="${t('profile.venue_name.placeholder')}" />
        <div class="mt-1 u-x33">${t('profile.venue_name.hint')}</div>
      </div>
      <div class="mb-4">
        <label class="form-label">${t('profile.address.label')}</label>
        <div class="form-control-plaintext text-muted-bb small u-pl-0">${escHtml(current.address || '—')}</div>
        <div class="mt-1 u-x33">${t('profile.address_fixed.hint')}</div>
      </div>` : `
      <div class="mb-3">
        <label class="form-label" for="editNickname">${t('profile.nickname.label')}</label>
        <input type="text" class="form-control" id="editNickname"
          value="${escHtml(current.nickname || '')}" minlength="2" maxlength="32" placeholder="${t('profile.nickname.placeholder')}" />
        <div class="mt-1 u-x33">${t('profile.nickname.hint')}</div>
      </div>
      <div class="row g-3 mb-4">
        <div class="col-6">
          <label class="form-label" for="editAge">${t('profile.age.label')}</label>
          <input type="number" class="form-control" id="editAge"
            value="${escHtml(String(current.age || ''))}" min="18" max="120" />
        </div>
        <div class="col-6">
          <label class="form-label" for="editSex">${t('profile.sex.label')}</label>
          <select class="form-select" id="editSex">
            <option value="m" ${current.sex === 'm' ? 'selected' : ''}>${t('profile.sex_male.label')}</option>
            <option value="f" ${current.sex === 'f' ? 'selected' : ''}>${t('profile.sex_female.label')}</option>
          </select>
        </div>
      </div>`;

  setWideColumn(wrap, false);
  wrap.innerHTML = `
    <div class="bbn-profile-form">
      ${avatarHtml(myAvatarCls, myAvatarInner, avatarState, 'myAvatar')}
      <div id="profileAlert" class="d-none mb-4"></div>
      <div class="mb-4 d-flex align-items-center gap-2 flex-wrap">
        <span id="tierBadge"
          class="badge bg-${escHtml(tierCls)} d-inline-flex align-items-center gap-1 u-x32"
         
          tabindex="0" role="button" aria-label="${t('profile.tier_badge.aria')}">
          ${escHtml(tierLabel)}&nbsp;<i class="bi bi-info-circle"></i>
        </span>
        ${roleBadgesHtml([getJwtRole()])}
      </div>
      ${editableFields}
      <div class="d-flex gap-3 flex-wrap mb-4">
        <button class="btn btn-bbn-primary" id="saveProfileBtn">
          <i class="bi bi-check2 me-2"></i>${t('profile.save.button')}
        </button>
        <button class="btn btn-bbn-ghost" id="changePasswordBtn">
          <i class="bi bi-key me-2"></i>${t('profile.change_password.button')}
        </button>
      </div>
    </div>`;

  document.getElementById('verifyAvatarBtn')?.addEventListener('click', () => {
    // On a pass the avatar turns into the verified badge (the modal shows its own success state).
    openVerifyForAccount(() => {
      const el = document.getElementById('myAvatar');
      if (el) el.outerHTML = avatarHtml(myAvatarCls, myAvatarInner, 'verified', 'myAvatar');
    });
  });

  const tierBadgeEl = document.getElementById('tierBadge');
  if (tierBadgeEl && window.bootstrap?.Popover) {
    new bootstrap.Popover(tierBadgeEl, {
      trigger: 'click', html: true, sanitize: false,
      title: escHtml(t('profile.tier_plan.title', { tier: tierLabel })),
      content: tierFeatureHtml(tierInfo),
      placement: 'bottom',
    });
    document.addEventListener('click', function hidePop(e) {
      if (!tierBadgeEl.contains(e.target)) bootstrap.Popover.getInstance(tierBadgeEl)?.hide();
    }, { capture: true, passive: true });
  }

  document.getElementById('saveProfileBtn').addEventListener('click', async () => {
    const alertEl  = document.getElementById('profileAlert');
    const nickname = document.getElementById('editNickname').value.trim();
    alertEl.classList.add('d-none');
    let payload;
    if (isVenue) {
      payload = { venueName: nickname };
    } else {
      const age = parseInt(document.getElementById('editAge').value, 10);
      const sex = document.getElementById('editSex').value;
      payload = { nickname, age, sex };
    }
    try {
      await Api.updateMe(payload);
      if (!isVenue) Auth.updateProfile?.({ nickname: payload.nickname, sex: payload.sex });
      alertEl.className = 'alert alert-success';
      alertEl.textContent = t('profile.saved.status');
      alertEl.classList.remove('d-none');
      setTimeout(() => alertEl.classList.add('d-none'), 3000);
    } catch (err) {
      alertEl.className = 'alert alert-danger';
      alertEl.textContent = err.message;
      alertEl.classList.remove('d-none');
    }
  });

  if (Auth.isVenueManager()) {
    renderManagerVenueSection(wrap);
  }

  document.getElementById('changePasswordBtn').addEventListener('click', () => {
    const existing = document.getElementById('changePasswordSection');
    if (existing) { existing.remove(); return; }
    const section = document.createElement('div');
    section.id = 'changePasswordSection';
    section.className = 'bbn-profile-form mt-4 pt-4';
    section.style.borderTop = '1px solid var(--bbn-border)';
    section.innerHTML = `
      <h5 class="heading-serif mb-3 u-fs-1-1rem">${t('profile.change_password.heading')}</h5>
      <div id="pwAlert" class="d-none mb-3"></div>
      <div class="mb-3"><label class="form-label" for="currentPw">${t('profile.current_password.label')}</label>
        <input type="password" class="form-control" id="currentPw" autocomplete="current-password" /></div>
      <div class="mb-3"><label class="form-label" for="newPw">${t('profile.new_password.label')}</label>
        <input type="password" class="form-control" id="newPw" autocomplete="new-password" minlength="${PASSWORD_MIN_LENGTH ?? ''}" placeholder="${t('profile.new_password.placeholder', { min: PASSWORD_MIN_LENGTH })}" /></div>
      <div class="mb-4"><label class="form-label" for="confirmPw">${t('profile.confirm_password.label')}</label>
        <input type="password" class="form-control" id="confirmPw" autocomplete="new-password" /></div>
      <button class="btn btn-bbn-primary" id="savePwBtn"><i class="bi bi-check2 me-2"></i>${t('profile.update_password.button')}</button>`;
    wrap.appendChild(section);

    document.getElementById('savePwBtn').addEventListener('click', async () => {
      const alertEl = document.getElementById('pwAlert');
      const curr    = document.getElementById('currentPw').value;
      const nw      = document.getElementById('newPw').value;
      const conf    = document.getElementById('confirmPw').value;
      alertEl.classList.add('d-none');
      if (nw !== conf) {
        alertEl.className = 'alert alert-danger';
        alertEl.textContent = t('profile.password_mismatch.error');
        alertEl.classList.remove('d-none');
        return;
      }
      try {
        validateNewPassword(nw); // same rule as registration; nothing is re-encrypted or sent before it passes
        // The stored private key is re-wrapped for the new password inside Api.changePassword and stored in the
        // same request as the new OPAQUE record (curr/nw never leave the browser).
        await Api.changePassword({ currentPassword: curr, password: nw });
        alertEl.className = 'alert alert-success';
        alertEl.textContent = t('profile.password_updated.status');
        alertEl.classList.remove('d-none');
        ['currentPw', 'newPw', 'confirmPw'].forEach(id => { document.getElementById(id).value = ''; });
        // Logging out after a password change is intentional.
        setTimeout(() => window.Auth?.logout?.(), 1500);
      } catch (err) {
        alertEl.className = 'alert alert-danger';
        alertEl.textContent = err.message || t('profile.password_failed.error');
        alertEl.classList.remove('d-none');
      }
    });
  });
}

// ── Manager — My Venues ───────────────────────────────────

async function renderManagerVenueSection(profileWrap) {
  const existing = document.getElementById('managerVenueSection');
  if (existing) existing.remove();

  const section = document.createElement('div');
  section.id = 'managerVenueSection';
  section.className = 'bbn-profile-form mt-5 pt-4';
  section.style.borderTop = '1px solid var(--bbn-border)';
  section.innerHTML = `<h5 class="heading-serif mb-3 u-fs-1-1rem"><i class="bi bi-house-fill me-2"></i>${t('profile.my_venues.heading')}</h5>
    <div id="venueLoading" class="text-muted-bb small">${t('profile.loading.text')}</div>`;

  const forms = profileWrap.querySelectorAll('.bbn-profile-form');
  forms[forms.length - 1].before(section);

  let venues = [];
  try {
    const data = await Api.getMyVenues();
    venues = data.venues || [];
  } catch (err) {
    section.querySelector('#venueLoading').textContent = t('profile.venues_load_failed.error', { message: err.message });
    return;
  }
  section.querySelector('#venueLoading').remove();

  const createWrap = document.createElement('div');
  createWrap.className = 'mb-4';
  createWrap.innerHTML = `
    <button class="btn btn-bbn-secondary btn-sm" id="vcToggleBtn">
      <i class="bi bi-plus-lg me-1"></i>${t('profile.add_venue.button')}
    </button>
    <div id="venueCreatePanel" class="d-none mt-3 bbn-section">
      <div id="venueCreateAlert" class="d-none mb-3"></div>
      <div class="row g-3 mb-3">
        <div class="col-12 col-sm-6">
          <label class="form-label">${t('profile.venue_create_name.label')} <span class="text-danger">*</span></label>
          <input type="text" class="form-control" id="vcName" placeholder="${t('profile.venue_create_name.placeholder')}" maxlength="64" />
        </div>
        <div class="col-12 col-sm-6">
          <label class="form-label">${t('profile.address.label')} <span class="text-muted-bb u-fs-0-78rem">${t('profile.venue_address_display_only.hint')}</span></label>
          <input type="text" class="form-control" id="vcAddress" placeholder="${t('profile.venue_address.placeholder')}" maxlength="128" />
        </div>
        <div class="col-6 col-sm-3">
          <label class="form-label">${t('profile.latitude.label')} <span class="text-danger">*</span></label>
          <input type="number" class="form-control" id="vcLat" placeholder="${t('profile.latitude.placeholder')}" step="any" />
        </div>
        <div class="col-6 col-sm-3">
          <label class="form-label">${t('profile.longitude.label')} <span class="text-danger">*</span></label>
          <input type="number" class="form-control" id="vcLon" placeholder="${t('profile.longitude.placeholder')}" step="any" />
        </div>
        <div class="col-12">
          <div class="form-check form-switch">
            <input class="form-check-input" type="checkbox" id="vcCanMsg" checked />
            <label class="form-check-label" for="vcCanMsg">${t('profile.can_receive_messages.label')}</label>
          </div>
        </div>
      </div>
      <p class="text-muted-bb small mb-3">${t('profile.venue_immutable.notice')}</p>
      <div class="d-flex gap-2 flex-wrap">
        <button class="btn btn-bbn-primary btn-sm" id="vcSubmitBtn"><i class="bi bi-house-check me-1"></i>${t('profile.create_venue.button')}</button>
        <button class="btn btn-secondary btn-sm" id="vcCancelBtn">${t('profile.cancel.button')}</button>
      </div>
    </div>`;
  section.appendChild(createWrap);

  const toggleBtn   = createWrap.querySelector('#vcToggleBtn');
  const createPanel = createWrap.querySelector('#venueCreatePanel');

  toggleBtn.addEventListener('click', () => {
    const opening = createPanel.classList.toggle('d-none');
    toggleBtn.innerHTML = opening
      ? '<i class="bi bi-plus-lg me-1"></i>' + t('profile.add_venue.button')
      : '<i class="bi bi-x-lg me-1"></i>' + t('profile.cancel.button');
  });

  createWrap.querySelector('#vcCancelBtn').addEventListener('click', () => {
    createPanel.classList.add('d-none');
    toggleBtn.innerHTML = '<i class="bi bi-plus-lg me-1"></i>' + t('profile.add_venue.button');
  });

  createWrap.querySelector('#vcSubmitBtn').addEventListener('click', async () => {
    const alertEl = createWrap.querySelector('#venueCreateAlert');
    const name    = createWrap.querySelector('#vcName').value.trim();
    const address = createWrap.querySelector('#vcAddress').value.trim();
    const lat     = parseFloat(createWrap.querySelector('#vcLat').value);
    const lon     = parseFloat(createWrap.querySelector('#vcLon').value);
    const canMsg  = createWrap.querySelector('#vcCanMsg').checked;
    alertEl.classList.add('d-none');
    if (name.length < 2) { alertEl.className = 'alert alert-danger'; alertEl.textContent = t('profile.venue_name_short.error'); alertEl.classList.remove('d-none'); return; }
    if (isNaN(lat) || isNaN(lon)) { alertEl.className = 'alert alert-danger'; alertEl.textContent = t('profile.venue_coords.error'); alertEl.classList.remove('d-none'); return; }
    try {
      await Api.createVenue({ venueName: name, address, fixedLat: lat, fixedLon: lon, canReceiveMessages: canMsg });
      renderManagerVenueSection(profileWrap);
    } catch (err) {
      alertEl.className = 'alert alert-danger'; alertEl.textContent = err.message; alertEl.classList.remove('d-none');
    }
  });

  if (venues.length === 0) {
    const empty = document.createElement('p');
    empty.className = 'text-muted-bb small';
    empty.textContent = t('profile.no_venues.text');
    section.appendChild(empty);
    return;
  }

  const list = document.createElement('div');
  list.id = 'venueList';
  section.appendChild(list);

  venues.forEach(function(venue) {
    const sid  = escHtml(venue.id);
    const card = document.createElement('div');
    card.className = 'bbn-section mb-3';
    card.id = 'venueCard-' + sid;
    card.innerHTML = `
      <div class="d-flex align-items-center gap-2 flex-wrap u-cur-pointer" id="venueCardHeader-${sid}">
        <strong>${escHtml(venue.venueName || '—')}</strong>
        <span class="badge bg-secondary u-fs-0-72rem">${escHtml(venue.tier || 'regular')}</span>
        <span class="text-muted-bb small"><i class="bi bi-geo-alt me-1"></i>${escHtml(venue.address || '—')}</span>
        <i class="bi bi-chevron-down ms-auto" id="venueCardChevron-${sid}"></i>
      </div>
      <div class="d-none mt-3" id="venueCardBody-${sid}">
        <div id="venueAlert-${sid}" class="d-none mb-2"></div>
        <div class="row g-3 mb-3">
          <div class="col-12">
            <label class="form-label">${t('profile.description.label')}</label>
            <textarea class="form-control" id="veDesc-${sid}" rows="3" maxlength="500">${escHtml(venue.description || '')}</textarea>
          </div>
          <div class="col-12 col-sm-6">
            <label class="form-label">${t('profile.opening_hours.label')}</label>
            <input type="text" class="form-control" id="veHours-${sid}" maxlength="128" value="${escHtml(venue.openingHours || '')}" />
          </div>
          <div class="col-12 col-sm-6">
            <label class="form-label">${t('profile.venue_type.label')}</label>
            <input type="text" class="form-control" id="veType-${sid}" maxlength="64" value="${escHtml(venue.locationType || '')}" />
          </div>
          <div class="col-12">
            <div class="form-check form-switch">
              <input class="form-check-input" type="checkbox" id="veCanMsg-${sid}" ${venue.canReceiveMessages !== false ? 'checked' : ''} />
              <label class="form-check-label" for="veCanMsg-${sid}">${t('profile.can_receive_messages.label')}</label>
            </div>
          </div>
        </div>
        <div class="d-flex gap-2 flex-wrap">
          <button class="btn btn-bbn-primary btn-sm" id="veSaveBtn-${sid}"><i class="bi bi-check2 me-1"></i>${t('profile.venue_save.button')}</button>
          <button class="btn btn-bbn-danger btn-sm" id="veDeleteBtn-${sid}"><i class="bi bi-trash3 me-1"></i>${t('profile.venue_delete.button')}</button>
        </div>
      </div>`;
    list.appendChild(card);

    card.querySelector('#venueCardHeader-' + sid).addEventListener('click', function() {
      const body    = card.querySelector('#venueCardBody-'    + sid);
      const chevron = card.querySelector('#venueCardChevron-' + sid);
      const opening = body.classList.toggle('d-none');
      chevron.className = 'bi ms-auto ' + (opening ? 'bi-chevron-down' : 'bi-chevron-up');
    });

    card.querySelector('#veSaveBtn-' + sid).addEventListener('click', async function() {
      const alertEl = card.querySelector('#venueAlert-' + sid);
      alertEl.classList.add('d-none');
      try {
        await Api.updateVenue(venue.id, {
          description:        card.querySelector('#veDesc-'   + sid).value.trim(),
          openingHours:       card.querySelector('#veHours-'  + sid).value.trim(),
          locationType:       card.querySelector('#veType-'   + sid).value.trim(),
          canReceiveMessages: card.querySelector('#veCanMsg-' + sid).checked,
        });
        alertEl.className = 'alert alert-success'; alertEl.textContent = t('profile.venue_saved.status'); alertEl.classList.remove('d-none');
        setTimeout(() => alertEl.classList.add('d-none'), 3000);
      } catch (err) {
        alertEl.className = 'alert alert-danger'; alertEl.textContent = err.message; alertEl.classList.remove('d-none');
      }
    });

    card.querySelector('#veDeleteBtn-' + sid).addEventListener('click', async function() {
      if (!confirm(t('profile.venue_delete.confirm', { name: venue.venueName || t('profile.this_venue.text') }))) return;
      const alertEl = card.querySelector('#venueAlert-' + sid);
      try {
        await Api.deleteVenue(venue.id);
        renderManagerVenueSection(profileWrap);
      } catch (err) {
        alertEl.className = 'alert alert-danger'; alertEl.textContent = err.message; alertEl.classList.remove('d-none');
      }
    });
  });
}

// ── Public Profile ────────────────────────────────────────

async function renderPublicProfile() {
  const page = document.getElementById('pubProfilePage');
  if (!page) return;

  const params      = new URLSearchParams(window.location.search);
  const userId      = params.get('uid');
  const displayName = params.get('name') || userId;

  if (!userId) { window.location.href = '/'; return; }

  page.innerHTML = loadingHtml(t('profile.loading_profile.text'));

  const viewerIsReg  = Auth.isRegistered();
  const isOwnProfile = viewerIsReg && userId === Auth.getMyId();

  try {
    const profile     = await Api.getProfile(userId);
    const isVenue     = profile.accountType === 'venue';
    const cls         = isVenue ? 'venue' : sexClass(profile.sex);
    const avatarInner = isVenue ? '<i class="bi bi-house-fill"></i>' : sexEmoji(profile.sex);
    const threadHref  = `/messages/thread/?uid=${encodeURIComponent(userId)}&name=${encodeURIComponent(profile.nickname || displayName)}`;

    let isFav = false;
    if (viewerIsReg) {
      try {
        const { favourites = [] } = await Api.getFavourites();
        isFav = favourites.some(f => f.userId === userId);
      } catch { /* ok */ }
    }

    const isBlocked = !!profile.blockedByViewer;
    const canMsg    = !(isVenue && profile.canReceiveMessages === false);
    const msgBtnHtml = !canMsg ? '' : isBlocked
      ? `<span class="btn btn-bbn-pink disabled u-op-0-5" aria-disabled="true"><i class="bi bi-chat-dots me-2"></i>${t('profile.message.button')}</span>`
      : `<a href="${threadHref}" class="btn btn-bbn-pink"><i class="bi bi-chat-dots me-2"></i>${t('profile.message.button')}</a>`;
    const blockToggleHtml = isBlocked
      ? `<button class="btn btn-link text-muted p-0 u-x31" id="unblockUserBtn"><i class="bi bi-slash-circle me-1"></i>${t('profile.unblock.button')}</button>`
      : `<button class="btn btn-link text-danger p-0 u-x31" id="blockUserBtn"><i class="bi bi-slash-circle me-1"></i>${t('profile.block_user.button')}</button>`;

    const actionBlock = !viewerIsReg ? `
      <div class="mt-4">
        <p class="text-muted-bb mb-3">${t('profile.guest_cta.text')}</p>
        <div class="d-flex gap-3 flex-wrap">
          <button class="btn btn-bbn-primary" data-bs-toggle="modal" data-bs-target="#registerModal"><i class="bi bi-person-plus me-2"></i>${t('profile.create_account.button')}</button>
          <button class="btn btn-bbn-ghost" data-bs-toggle="modal" data-bs-target="#loginModal">${t('profile.login.button')}</button>
        </div>
      </div>`
    : isOwnProfile ? `
      <div class="d-flex gap-3 flex-wrap mt-4 align-items-center">
        <a href="${threadHref}" class="btn btn-bbn-pink"><i class="bi bi-chat-dots me-2"></i>${t('profile.message_self.button')}</a>
      </div>`
    : `
      <div class="d-flex gap-3 flex-wrap mt-4 align-items-center">
        ${msgBtnHtml}
        <button class="btn ${isFav ? 'btn-bbn-outline-pink' : 'btn-bbn-ghost'}" id="favToggleBtn"
          data-userid="${escHtml(userId)}" data-fav="${isFav}">
          <i class="bi bi-star${isFav ? '-fill text-pink' : ''} me-2"></i>${isFav ? t('profile.favourited.button') : t('profile.add_favourite.button')}
        </button>
        ${isBlocked ? '<span class="badge bg-secondary u-fs-0-75rem">' + t('profile.blocked.status') + '</span>' : ''}
      </div>
      <div class="mt-3">${blockToggleHtml}</div>`;

    page.innerHTML = `
      <div class="bbn-pub-profile-hero">
        <div class="container-fluid px-4 px-md-5">
          ${avatarHtml(cls, avatarInner, profile.verified === true ? 'verified' : 'none', 'pubAvatar')}
          <h1 class="bbn-pub-name">${escHtml(profile.nickname || displayName)}</h1>
          ${isVenue
            ? `<p class="bbn-pub-meta"><i class="bi bi-house-fill me-1"></i>${t('profile.venue.text')}</p>`
            : `<p class="bbn-pub-meta">${profile.age ? escHtml(String(profile.age)) + ' · ' : ''}${sexLabel(profile.sex)}</p>`
          }
          ${actionBlock}
        </div>
      </div>
      <div class="container-fluid px-4 px-md-5 py-4">
        ${isVenue ? `
          ${profile.locationType ? `<p class="text-muted-bb small mb-1"><i class="bi bi-tag me-1"></i>${escHtml(profile.locationType)}</p>` : ''}
          ${profile.address      ? `<p class="text-muted-bb small mb-1"><i class="bi bi-geo-alt me-1"></i>${escHtml(profile.address)}</p>` : ''}
          ${profile.openingHours ? `<p class="text-muted-bb small mb-1"><i class="bi bi-clock me-1"></i>${escHtml(profile.openingHours)}</p>` : ''}
          ${profile.description  ? `<p class="mt-3">${escHtml(profile.description)}</p>` : ''}
        ` : `<p class="text-faint small">${t('profile.more_details.text')}</p>`}
      </div>`;

    document.getElementById('blockUserBtn')?.addEventListener('click', () => {
      promptBlock(userId, profile.nickname || displayName);
    });

    document.getElementById('unblockUserBtn')?.addEventListener('click', async () => {
      try { await Api.unblockUser(userId); renderPublicProfile(); }
      catch (err) { alert(t('profile.action_failed.error', { message: err.message })); }
    });

    document.getElementById('favToggleBtn')?.addEventListener('click', async () => {
      const btn    = document.getElementById('favToggleBtn');
      const wasFav = btn.dataset.fav === 'true';
      try {
        if (wasFav) {
          await Api.removeFavourite(userId);
          btn.dataset.fav = 'false';
          btn.className = 'btn btn-bbn-ghost';
          btn.innerHTML = '<i class="bi bi-star me-2"></i>' + t('profile.add_favourite.button');
        } else {
          await Api.addFavourite(userId);
          btn.dataset.fav = 'true';
          btn.className = 'btn btn-bbn-outline-pink';
          btn.innerHTML = '<i class="bi bi-star-fill text-pink me-2"></i>' + t('profile.favourited.button');
        }
      } catch (err) { alert(t('profile.action_failed.error', { message: err.message })); }
    });

  } catch (err) {
    page.innerHTML = `<div class="container-fluid px-4 px-md-5 py-5">
      <div class="alert alert-danger">${escHtml(err.message)}</div>
      <a href="/" class="btn btn-bbn-ghost mt-2"><i class="bi bi-arrow-left me-2"></i>${t('profile.back_to_map.button')}</a>
    </div>`;
  }
}

// ── Exports ───────────────────────────────────────────────

export function initMyProfile() {
  // Re-render on block events (block modal dispatches bbn:user-blocked)
  document.addEventListener('bbn:user-blocked', () => {
    if (document.getElementById('profileFormWrap')) renderMyProfile();
  });
  renderMyProfile();
}

export function initPublicProfile() {
  document.addEventListener('bbn:user-blocked', () => {
    if (document.getElementById('pubProfilePage')) renderPublicProfile();
  });
  renderPublicProfile();
}
