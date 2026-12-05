// ============================================================
// bOOmbOOm.NOW! — Admin Panel
// ============================================================

function escHtml(s) {
  return String(s == null ? '' : s)
    .replace(/&/g, '&amp;').replace(/</g, '&lt;')
    .replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

function getAdminSub() {
  return window.Auth.getMyId();
}

// ── Server config cache ───────────────────────────────────────

var _selfPromotionGuard = true; // safe default until loaded

async function _loadAdminConfig() {
  try {
    var data = await window.Api.adminGetConfig();
    _selfPromotionGuard = !!data.selfPromotionGuard;
  } catch (e) {
    _selfPromotionGuard = true; // fail safe
  }
}

// ── Tier cache (for user card dropdown) ──────────────────────

var _cachedTiers = [];

async function _loadTiers() {
  try {
    var data = await window.Api.adminListTiers();
    _cachedTiers = (data.tiers || []).slice().sort(function (a, b) { return (a.rank || 0) - (b.rank || 0); });
  } catch (e) {
    _cachedTiers = [];
  }
}

function _tierCls(tierName) {
  var t = _cachedTiers.find(function (t) { return t.name === tierName; });
  return t && t.cls ? t.cls : 'secondary';
}

function _buildTierSelect(uid, currentTier, disabled) {
  var dis = disabled ? ' disabled' : '';
  if (!_cachedTiers.length) {
    return '<input type="text" class="form-control form-control-sm" id="tier-' + escHtml(uid) + '"'
      + ' value="' + escHtml(currentTier) + '" placeholder="' + escHtml(bbnT('admin.tier_example.placeholder')) + '"' + dis + ' />';
  }
  var opts = _cachedTiers.map(function (t) {
    return '<option value="' + escHtml(t.name) + '"' + (t.name === currentTier ? ' selected' : '') + '>'
      + escHtml(t.label || t.name) + '</option>';
  });
  if (!_cachedTiers.some(function (t) { return t.name === currentTier; })) {
    opts.unshift('<option value="' + escHtml(currentTier) + '" selected>' + escHtml(currentTier) + '</option>');
  }
  return '<select class="form-select form-select-sm" id="tier-' + escHtml(uid) + '"' + dis + '>' + opts.join('') + '</select>';
}

// ── Bootstrap ────────────────────────────────────────────────

async function initAdmin() {
  var panel = document.getElementById('adminPanel');
  if (!panel) return;

  if (!window.Auth.isAdmin()) {
    panel.innerHTML = '<div class="alert alert-danger mt-4">' + bbnT('admin.access_denied.error') + '</div>';
    return;
  }

  panel.innerHTML = [
    '<ul class="nav nav-tabs mt-4 mb-4" id="adminTabs" role="tablist">',
    '  <li class="nav-item" role="presentation">',
    '    <button class="nav-link active" data-tab="users" type="button">',
    '      <i class="bi bi-people me-2"></i>' + bbnT('admin.users_tab.label') + '</button>',
    '  </li>',
    '  <li class="nav-item" role="presentation">',
    '    <button class="nav-link" data-tab="tiers" type="button">',
    '      <i class="bi bi-layers me-2"></i>' + bbnT('admin.tiers_tab.label') + '</button>',
    '  </li>',
    '  <li class="nav-item" role="presentation">',
    '    <button class="nav-link" data-tab="roles" type="button">',
    '      <i class="bi bi-person-badge me-2"></i>' + bbnT('admin.roles_tab.label') + '</button>',
    '  </li>',
    '  <li class="nav-item" role="presentation">',
    '    <button class="nav-link" data-tab="features" type="button">',
    '      <i class="bi bi-toggles me-2"></i>' + bbnT('admin.features_tab.label') + '</button>',
    '  </li>',
    '  <li class="nav-item" role="presentation">',
    '    <button class="nav-link" data-tab="settings" type="button">',
    '      <i class="bi bi-sliders me-2"></i>' + bbnT('admin.settings_tab.label') + '</button>',
    '  </li>',
    '</ul>',
    '<div id="adminTabContent"></div>',
  ].join('');

  panel.querySelectorAll('[data-tab]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      panel.querySelectorAll('[data-tab]').forEach(function (b) { b.classList.remove('active'); });
      btn.classList.add('active');
      if (btn.dataset.tab === 'users') renderUsersTab();
      else if (btn.dataset.tab === 'tiers') renderTiersTab();
      else if (btn.dataset.tab === 'features') renderFeaturesTab();
      else if (btn.dataset.tab === 'settings') renderSettingsTab();
      else renderRolesTab();
    });
  });

  await _loadAdminConfig();
  renderUsersTab();
}

// ── Users tab ────────────────────────────────────────────────

async function renderUsersTab() {
  await _loadTiers();
  var content = document.getElementById('adminTabContent');
  content.innerHTML = [
    '<div class="row g-3 mb-4">',
    '  <div class="col-12 col-md-7">',
    '    <div class="input-group">',
    '      <input type="text" class="form-control" id="adminUserSearch" placeholder="' + escHtml(bbnT('admin.users_search.placeholder')) + '" />',
    '      <select class="form-select u-mw-150px" id="adminSearchBy">',
    '        <option value="nickname">' + bbnT('admin.search_by_nickname.option') + '</option>',
    '        <option value="id">' + bbnT('admin.search_by_id.option') + '</option>',
    '      </select>',
    '      <button class="btn btn-bbn-primary" id="adminSearchBtn"><i class="bi bi-search me-1"></i>' + bbnT('admin.users_search.button') + '</button>',
    '    </div>',
    '  </div>',
    '</div>',
    '<div id="adminUserResults"></div>',
  ].join('');

  document.getElementById('adminSearchBtn').addEventListener('click', runUserSearch);
  document.getElementById('adminUserSearch').addEventListener('keydown', function (e) {
    if (e.key === 'Enter') runUserSearch();
  });
}

function parseAdminSearchQuery(raw) {
  var accountType = null;
  var cleaned = raw.replace(/\btype:(venue|user)\b/gi, function (_, t) {
    accountType = t.toLowerCase();
    return '';
  }).replace(/\s+/g, ' ').trim();
  return { q: cleaned, accountType: accountType };
}

async function runUserSearch() {
  var raw = document.getElementById('adminUserSearch').value.trim();
  var by  = document.getElementById('adminSearchBy').value;
  var out = document.getElementById('adminUserResults');
  var parsed = parseAdminSearchQuery(raw);
  out.innerHTML = '<p class="text-muted-bb small">' + bbnT('admin.users_searching.status') + '</p>';
  try {
    var params = { by: by };
    if (parsed.q)           params.q           = parsed.q;
    if (parsed.accountType) params.accountType = parsed.accountType;
    var data = await window.Api.adminSearchUsers(params);
    if (!data.users || !data.users.length) {
      out.innerHTML = '<p class="text-muted-bb small">' + bbnT('admin.users_no_results.text') + '</p>';
      return;
    }
    out.innerHTML = data.users.map(renderUserCard).join('');
    out.querySelectorAll('[data-toggle-card]').forEach(function (el) {
      el.addEventListener('click', function () { toggleUserCard(el.dataset.toggleCard); });
    });
    out.querySelectorAll('[data-save-user]').forEach(function (btn) {
      btn.addEventListener('click', function () { saveUserChanges(btn.dataset.saveUser); });
    });
    out.querySelectorAll('[data-api-access]').forEach(function (box) {
      box.addEventListener('change', function () { setApiAccess(box); });
    });
    out.querySelectorAll('[data-signout-user]').forEach(function (btn) {
      btn.addEventListener('click', function () { signOutUser(btn.dataset.signoutUser); });
    });
    out.querySelectorAll('[data-reassign-venue]').forEach(function (btn) {
      btn.addEventListener('click', function () { reassignVenueManager(btn.dataset.reassignVenue); });
    });
    out.querySelectorAll('[data-copy-id]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        navigator.clipboard.writeText(btn.dataset.copyId).then(function () {
          var icon = btn.querySelector('i');
          if (icon) { icon.className = 'bi bi-clipboard-check'; setTimeout(function () { icon.className = 'bi bi-clipboard'; }, 2000); }
        }).catch(function () {});
      });
    });
  } catch (err) {
    out.innerHTML = '<div class="alert alert-danger">' + escHtml(err.message) + '</div>';
  }
}

function renderUserCard(u) {
  var dot = u.online
    ? '<span class="u-x26"></span>'
    : '';
  var acctBadge  = u.accountType === 'venue'
    ? '<span class="badge bg-secondary ms-1 u-fs-0-65rem">' + bbnT('admin.badge_venue.label') + '</span>'
    : '';
  var adminBadge = u.role === 'admin'
    ? '<span class="badge bg-danger ms-1 u-fs-0-65rem">' + bbnT('admin.badge_admin.label') + '</span>'
    : u.role === 'venue_manager'
      ? '<span class="badge bg-info ms-1 u-fs-0-65rem">' + bbnT('admin.badge_venue_manager.label') + '</span>'
      : '';

  // Tags: tier (regular...), role (venue manager / admin), api access, and a check mark for a verified account.
  var apiBadge = '<span class="badge bg-warning text-dark ms-1 u-fs-0-65rem' + (u.apiAccess ? '' : ' d-none') + '" id="apibadge-' + escHtml(u.userId) + '">'
    + bbnT('admin.badge_api_access.label') + '</span>';
  var verifiedMark = u.verified
    ? '<i class="bi bi-patch-check-fill text-success ms-1" title="' + escHtml(bbnT('admin.verified.title')) + '"></i>'
    : '';

  var isVenue = u.accountType === 'venue';
  var isSelf  = _selfPromotionGuard && u.userId === getAdminSub();
  var selfNote = isSelf
    ? '<div class="small mt-2 u-c-var-bbn-muted-888">'
      + '<i class="bi bi-lock me-1"></i>' + bbnT('admin.self_modify.notice') + '</div>'
    : '';

  // Venue cards: show manager field + reassign control instead of role/save.
  var expandedBody = isVenue ? [
    '    <div class="row g-3 mb-3">',
    '      <div class="col-12 col-sm-6 col-md-4">',
    '        <div class="small text-muted-bb mb-1">' + bbnT('admin.venue_id.label') + '</div>',
    '        <div class="d-flex align-items-center gap-1">',
    '          <code class="u-x25">' + escHtml(u.userId) + '</code>',
    '          <button class="btn btn-bbn-ghost btn-sm p-0 px-1 u-lh-1" data-copy-id="' + escHtml(u.userId) + '" title="' + escHtml(bbnT('admin.copy_id.tooltip')) + '">',
    '            <i class="bi bi-clipboard u-fs-0-72rem"></i>',
    '          </button>',
    '        </div>',
    '      </div>',
    '      <div class="col-12 col-sm-6 col-md-4">',
    '        <div class="small text-muted-bb mb-1">' + bbnT('admin.manager_id.label') + '</div>',
    '        <div class="d-flex align-items-center gap-1">',
    '          <code class="u-x25" id="mgr-current-' + escHtml(u.userId) + '">' + escHtml(u.managerId || '—') + '</code>',
    '          ' + (u.managerId ? '<button class="btn btn-bbn-ghost btn-sm p-0 px-1 u-lh-1" data-copy-id="' + escHtml(u.managerId) + '" title="' + escHtml(bbnT('admin.copy_manager_id.tooltip')) + '"><i class="bi bi-clipboard u-fs-0-72rem"></i></button>' : ''),
    '        </div>',
    '      </div>',
    '      <div class="col-6 col-md-2">',
    '        <label class="form-label small mb-1" for="tier-' + escHtml(u.userId) + '">' + bbnT('admin.tier.label') + '</label>',
    '        ' + _buildTierSelect(u.userId, u.tier, isSelf),
    selfNote,
    '      </div>',
    '    </div>',
    '    <div class="row g-3 mb-3">',
    '      <div class="col-12 col-md-6">',
    '        <label class="form-label small mb-1" for="new-mgr-' + escHtml(u.userId) + '">' + bbnT('admin.reassign_manager.label') + '</label>',
    '        <select class="form-select form-select-sm" id="new-mgr-' + escHtml(u.userId) + '">',
    '          <option value="">' + bbnT('admin.loading_managers.option') + '</option>',
    '        </select>',
    '      </div>',
    '    </div>',
    '    <div class="d-flex align-items-center gap-3 flex-wrap">',
    '      <button class="btn btn-bbn-primary btn-sm" data-save-user="' + escHtml(u.userId) + '">',
    '        <i class="bi bi-check2 me-1"></i>' + bbnT('admin.save_tier.button'),
    '      </button>',
    '      <button class="btn btn-bbn-ghost btn-sm" data-reassign-venue="' + escHtml(u.userId) + '">',
    '        <i class="bi bi-person-fill-gear me-1"></i>' + bbnT('admin.reassign_manager.button'),
    '      </button>',
    '      <button class="btn btn-bbn-ghost btn-sm" data-signout-user="' + escHtml(u.userId) + '">',
    '        <i class="bi bi-box-arrow-right me-1"></i>' + bbnT('admin.signout_user.button'),
    '      </button>',
    '      <span id="save-status-' + escHtml(u.userId) + '" class="u-fs-0-8rem"></span>',
    '    </div>',
  ].join('') : [
    '    <div class="row g-3 mb-3">',
    '      <div class="col-12 col-sm-6 col-md-4">',
    '        <div class="small text-muted-bb mb-1">' + bbnT('admin.user_id.label') + '</div>',
    '        <div class="d-flex align-items-center gap-1">',
    '          <code class="u-x25">' + escHtml(u.userId) + '</code>',
    '          <button class="btn btn-bbn-ghost btn-sm p-0 px-1 u-lh-1" data-copy-id="' + escHtml(u.userId) + '" title="' + escHtml(bbnT('admin.copy_id.tooltip')) + '">',
    '            <i class="bi bi-clipboard u-fs-0-72rem"></i>',
    '          </button>',
    '        </div>',
    '      </div>',
    '      <div class="col-6 col-md-2">',
    '        <div class="small text-muted-bb mb-1">' + bbnT('admin.age_sex.label') + '</div>',
    '        <div>' + escHtml(u.age != null ? String(u.age) : '—') + ' / ' + escHtml(u.sex || '—') + '</div>',
    '      </div>',
    '      <div class="col-6 col-md-2">',
    '        <div class="small text-muted-bb mb-1">' + bbnT('admin.token_version.label') + '</div>',
    '        <div>' + escHtml(String(u.tokenVersion)) + '</div>',
    '      </div>',
    '      <div class="col-6 col-md-2">',
    '        <label class="form-label small mb-1" for="tier-' + escHtml(u.userId) + '">' + bbnT('admin.tier.label') + '</label>',
    '        ' + _buildTierSelect(u.userId, u.tier, isSelf),
    '      </div>',
    '      <div class="col-6 col-md-2">',
    '        <label class="form-label small mb-1" for="role-' + escHtml(u.userId) + '">' + bbnT('admin.role.label') + '</label>',
    '        <select class="form-select form-select-sm" id="role-' + escHtml(u.userId) + '"' + (isSelf ? ' disabled' : '') + '>',
    '          <option value="user"'           + (u.role === 'user'           ? ' selected' : '') + '>user</option>',
    '          <option value="venue_manager"'  + (u.role === 'venue_manager'  ? ' selected' : '') + '>venue_manager</option>',
    '          <option value="admin"'          + (u.role === 'admin'          ? ' selected' : '') + '>admin</option>',
    '        </select>',
    '      </div>',
    '    </div>',
    '    <div class="mb-3">',
    '      <div class="form-check form-switch">',
    '        <input class="form-check-input" type="checkbox" role="switch" id="apiaccess-' + escHtml(u.userId) + '" data-api-access="' + escHtml(u.userId) + '"'
        + (u.apiAccess ? ' checked' : '') + ((u.verified || u.apiAccess) ? '' : ' disabled') + ' />',
    '        <label class="form-check-label" for="apiaccess-' + escHtml(u.userId) + '">' + bbnT('admin.api_access.label') + '</label>',
    '      </div>',
    (u.verified || u.apiAccess) ? '' : '      <div class="small text-muted-bb">' + bbnT('admin.api_access_needs_verified.hint') + '</div>',
    '    </div>',
    isSelf ? selfNote : '',
    '    <div class="d-flex align-items-center gap-3">',
    '      <button class="btn btn-bbn-primary btn-sm" data-save-user="' + escHtml(u.userId) + '">',
    '        <i class="bi bi-check2 me-1"></i>' + bbnT('admin.save_changes.button'),
    '      </button>',
    '      <button class="btn btn-bbn-ghost btn-sm" data-signout-user="' + escHtml(u.userId) + '">',
    '        <i class="bi bi-box-arrow-right me-1"></i>' + bbnT('admin.signout_user.button'),
    '      </button>',
    '      <span id="save-status-' + escHtml(u.userId) + '" class="u-fs-0-8rem"></span>',
    '    </div>',
  ].join('');

  return [
    '<div class="bbn-section mb-3" id="ucard-' + escHtml(u.userId) + '">',
    '  <div class="d-flex align-items-center justify-content-between gap-3 u-cur-pointer"',
    '       data-toggle-card="' + escHtml(u.userId) + '">',
    '    <div class="text-truncate">',
    '      ' + dot + '<strong>' + escHtml(u.nickname) + '</strong>',
    '      <span class="badge bg-' + escHtml(_tierCls(u.tier)) + ' ms-2 u-fs-0-65rem">' + escHtml(u.tier) + '</span>',
    '      ' + acctBadge + adminBadge + apiBadge + verifiedMark,
    '    </div>',
    '    <i class="bi bi-chevron-down text-muted flex-shrink-0"></i>',
    '  </div>',
    '  <div class="d-none mt-3 pt-3 u-border-top-1px-solid-var-bbn-border"',
    '       id="uexpand-' + escHtml(u.userId) + '">',
    expandedBody,
    '  </div>',
    '</div>',
  ].join('');
}

function toggleUserCard(userId) {
  var el = document.getElementById('uexpand-' + userId);
  if (!el) return;
  var wasHidden = el.classList.contains('d-none');
  el.classList.toggle('d-none');
  if (wasHidden) _maybeLoadManagerDropdown(userId);
}

async function _maybeLoadManagerDropdown(userId) {
  var sel = document.getElementById('new-mgr-' + userId);
  if (!sel) return; // not a venue card
  try {
    var data = await window.Api.adminListVenueManagers();
    var managers = (data.users || []).filter(function (u) { return u.role === 'venue_manager'; });
    if (!managers.length) {
      sel.innerHTML = '<option value="">' + bbnT('admin.no_managers.option') + '</option>';
      return;
    }
    sel.innerHTML = '<option value="">' + bbnT('admin.select_manager.option') + '</option>'
      + managers.map(function (m) {
          return '<option value="' + escHtml(m.userId) + '">' + escHtml(m.nickname) + '</option>';
        }).join('');
  } catch (e) {
    sel.innerHTML = '<option value="">' + bbnT('admin.load_managers_failed.option') + '</option>';
  }
}

async function signOutUser(userId) {
  var statusEl = document.getElementById('save-status-' + userId);
  if (!window.confirm(bbnT('admin.signout_user.confirm'))) return;
  try {
    await window.Api.adminSignOutUser(userId);
    statusEl.className = 'text-success';
    statusEl.textContent = bbnT('admin.signout_user.done.status');
  } catch (err) {
    statusEl.className = 'text-danger';
    statusEl.textContent = err.message;
  }
}

async function saveUserChanges(userId) {
  var tierEl   = document.getElementById('tier-' + userId);
  var roleEl   = document.getElementById('role-' + userId); // absent for venue cards
  var statusEl = document.getElementById('save-status-' + userId);
  if (!tierEl || !statusEl) return;

  var newTier = tierEl.value.trim();
  var newRole = roleEl ? roleEl.value : null;

  if (!newTier) { statusEl.className = 'text-danger'; statusEl.textContent = bbnT('admin.tier_empty.error'); return; }

  statusEl.className = 'text-muted-bb';
  statusEl.textContent = bbnT('admin.saving.status');

  try {
    // Re-fetch current values to know what actually changed.
    var res  = await window.Api.adminSearchUsers({ q: userId, by: 'id' });
    var user = res.users && res.users[0];
    if (!user) throw new Error(bbnT('admin.user_not_found.error'));

    var changes = {};
    if (newTier !== user.tier) changes.tier = newTier;
    if (newRole !== null && newRole !== user.role) changes.role = newRole;

    if (!Object.keys(changes).length) {
      statusEl.className = 'text-muted-bb';
      statusEl.textContent = bbnT('admin.no_changes.status');
      return;
    }

    // Single atomic call — avoids token-version race when changing both tier and role.
    var result = await window.Api.adminPatchUser(userId, changes);

    statusEl.className = 'text-success';
    statusEl.textContent = changes.role !== undefined
      ? bbnT('admin.saved_token_invalidated.status')
      : bbnT('admin.tier_saved.status');
  } catch (err) {
    statusEl.className = 'text-danger';
    statusEl.textContent = err.message;
  }
}

// One switch, one request: the server decides (verified account, registered role); on a refusal the switch goes back.
async function setApiAccess(box) {
  var userId   = box.dataset.apiAccess;
  var wanted   = box.checked;
  var statusEl = document.getElementById('save-status-' + userId);
  var badge    = document.getElementById('apibadge-' + userId);
  box.disabled = true;
  if (statusEl) { statusEl.className = 'text-muted-bb'; statusEl.textContent = bbnT('admin.saving.status'); }
  try {
    await window.Api.adminSetApiAccess(userId, wanted);
    if (badge) badge.classList.toggle('d-none', !wanted);
    if (statusEl) {
      statusEl.className = 'text-success';
      statusEl.textContent = wanted ? bbnT('admin.api_access_on.status') : bbnT('admin.api_access_off.status');
    }
  } catch (err) {
    box.checked = !wanted;
    if (statusEl) { statusEl.className = 'text-danger'; statusEl.textContent = err.message; }
  } finally {
    box.disabled = false;
  }
}

async function reassignVenueManager(venueId) {
  var inputEl  = document.getElementById('new-mgr-' + venueId);
  var statusEl = document.getElementById('save-status-' + venueId);
  if (!inputEl || !statusEl) return;

  var newManagerId = inputEl.value.trim();
  if (!newManagerId) {
    statusEl.className = 'text-danger';
    statusEl.textContent = bbnT('admin.manager_id_required.error');
    return;
  }

  statusEl.className = 'text-muted-bb';
  statusEl.textContent = bbnT('admin.reassigning.status');

  try {
    await window.Api.adminReassignVenueManager(venueId, newManagerId);
    var currentEl = document.getElementById('mgr-current-' + venueId);
    if (currentEl) currentEl.textContent = newManagerId;
    inputEl.value = '';
    statusEl.className = 'text-success';
    statusEl.textContent = bbnT('admin.manager_reassigned.status');
  } catch (err) {
    statusEl.className = 'text-danger';
    statusEl.textContent = err.message;
  }
}

// ── Tiers tab ────────────────────────────────────────────────

async function renderTiersTab() {
  var content = document.getElementById('adminTabContent');
  content.innerHTML = '<p class="text-muted-bb small">' + bbnT('admin.tiers_loading.status') + '</p>';
  try {
    var data = await window.Api.adminListTiers();
    _renderTiersList(data.tiers || []);
  } catch (err) {
    content.innerHTML = '<div class="alert alert-danger">' + escHtml(err.message) + '</div>';
  }
}

function _renderTiersList(tiers) {
  var content = document.getElementById('adminTabContent');
  var sorted  = tiers.slice().sort(function (a, b) { return (a.rank || 0) - (b.rank || 0); });

  content.innerHTML = [
    '<div class="d-flex justify-content-end mb-3">',
    '  <button class="btn btn-bbn-primary btn-sm" id="addTierBtn">',
    '    <i class="bi bi-plus-lg me-1"></i>' + bbnT('admin.new_tier.button'),
    '  </button>',
    '</div>',
    '<div id="tiersList">',
    sorted.map(function (t) {
      return renderTierRow(t) + '<div id="tier-form-' + escHtml(t.name) + '" class="d-none mb-3"></div>';
    }).join(''),
    '</div>',
    '<div id="tierFormWrap" class="d-none mt-2"></div>',
  ].join('');

  content.querySelector('#addTierBtn').addEventListener('click', function () {
    showTierForm(null, tiers);
  });
  content.querySelectorAll('[data-edit-tier]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      showTierForm(tiers.find(function (t) { return t.name === btn.dataset.editTier; }), tiers);
    });
  });
  content.querySelectorAll('[data-delete-tier]').forEach(function (btn) {
    btn.addEventListener('click', function () { deleteTier(btn.dataset.deleteTier); });
  });
}

function renderTierRow(t) {
  var nearby  = t.nearbyRadiusM  != null ? t.nearbyRadiusM  : (t.nearby_radius_m  != null ? t.nearby_radius_m  : '—');
  var message = t.messageRadiusM != null ? t.messageRadiusM : (t.message_radius_m != null ? t.message_radius_m : '—');
  return [
    '<div class="bbn-section mb-3 d-flex align-items-center justify-content-between gap-3 flex-wrap">',
    '  <div>',
    '    <span class="badge bg-' + escHtml(t.cls || 'secondary') + ' me-2">' + escHtml(t.label) + '</span>',
    '    <code class="u-fs-0-8rem">' + escHtml(t.name) + '</code>',
    '    <span class="text-muted-bb ms-2 u-fs-0-78rem">' + bbnT('admin.tier_rank.text', { rank: escHtml(String(t.rank)) }) + '</span>',
    '    <span class="text-muted-bb ms-3 u-fs-0-78rem">',
    '      ' + bbnT('admin.tier_nearby.text', { nearby: escHtml(String(nearby)) }),
    '      · ' + bbnT('admin.tier_msg.text', { message: escHtml(String(message)) }),
    '    </span>',
    '  </div>',
    '  <div class="d-flex gap-2 flex-shrink-0">',
    '    <button class="btn btn-bbn-ghost btn-sm" data-edit-tier="' + escHtml(t.name) + '">',
    '      <i class="bi bi-pencil me-1"></i>' + bbnT('admin.tier_edit.button'),
    '    </button>',
    '    <button class="btn btn-bbn-danger btn-sm" data-delete-tier="' + escHtml(t.name) + '">',
    '      <i class="bi bi-trash3"></i>',
    '    </button>',
    '  </div>',
    '</div>',
  ].join('');
}

function showTierForm(existing, allTiers) {
  var isEdit = !!existing;

  // Close all open forms before opening a new one.
  document.querySelectorAll('[id^="tier-form-"], #tierFormWrap').forEach(function (el) {
    el.classList.add('d-none');
    el.innerHTML = '';
  });

  var wrap = isEdit
    ? document.getElementById('tier-form-' + existing.name)
    : document.getElementById('tierFormWrap');
  if (!wrap) return;

  var cls     = existing ? existing.cls || 'secondary' : 'secondary';
  var nearby  = existing ? (existing.nearbyRadiusM  != null ? existing.nearbyRadiusM  : (existing.nearby_radius_m  || 1000)) : 1000;
  var message = existing ? (existing.messageRadiusM != null ? existing.messageRadiusM : (existing.message_radius_m || '')) : '';

  // Build rank select for new tiers (0 … maxRank+1).
  var sortedForRank = (allTiers || []).slice().sort(function (a, b) { return (a.rank || 0) - (b.rank || 0); });
  var maxRank = sortedForRank.length > 0 ? (sortedForRank[sortedForRank.length - 1].rank || 0) : -1;
  var rankOpts = [];
  for (var r = 0; r <= maxRank + 1; r++) {
    var occupant = sortedForRank.find(function (t) { return (t.rank || 0) === r; });
    var rlbl = occupant ? bbnT('admin.tier_rank_before.option', { rank: r, label: occupant.label }) : bbnT('admin.tier_rank_append.option', { rank: r });
    rankOpts.push('<option value="' + r + '"' + (r === maxRank + 1 ? ' selected' : '') + '>' + escHtml(rlbl) + '</option>');
  }
  var rankField = isEdit
    ? '<input type="number" class="form-control" id="tf-rank" value="' + escHtml(String(existing ? existing.rank : 1)) + '" min="0" />'
    : '<select class="form-select" id="tf-rank">' + rankOpts.join('') + '</select>';

  var nameRow = isEdit ? '' : [
    '<div class="col-12 col-sm-6 col-md-3">',
    '  <label class="form-label">' + bbnT('admin.tier_name.label') + ' <span class="text-muted-bb u-fs-0-75rem">' + bbnT('admin.tier_name.hint') + '</span></label>',
    '  <input type="text" class="form-control" id="tf-name" placeholder="vip" />',
    '</div>',
  ].join('');

  var heading = isEdit ? '' : '<h6 class="mb-3">' + bbnT('admin.new_tier.heading') + '</h6>';

  wrap.classList.remove('d-none');
  wrap.innerHTML = [
    '<div class="bbn-section">',
    heading,
    '  <div id="tierFormAlert" class="d-none mb-3"></div>',
    '  <div class="row g-3">',
    nameRow,
    '    <div class="col-12 col-sm-6 col-md-4">',
    '      <label class="form-label">' + bbnT('admin.tier_label.label') + '</label>',
    '      <input type="text" class="form-control" id="tf-label" value="' + escHtml(existing ? existing.label : '') + '" placeholder="VIP" />',
    '    </div>',
    '    <div class="col-6 col-md-3">',
    '      <label class="form-label">' + bbnT('admin.tier_badge_class.label') + '</label>',
    '      <select class="form-select" id="tf-cls">',
    ['secondary','primary','success','warning','danger','info'].map(function (c) {
      return '<option value="' + c + '"' + (cls === c ? ' selected' : '') + '>' + c + '</option>';
    }).join(''),
    '      </select>',
    '    </div>',
    '    <div class="col-6 col-md-2">',
    '      <label class="form-label">' + bbnT('admin.tier_rank.label') + '</label>',
    rankField,
    '    </div>',
    '  </div>',
    '  <div class="row g-3 mt-0">',
    '    <div class="col-6">',
    '      <label class="form-label">' + bbnT('admin.tier_nearby_radius.label') + '</label>',
    '      <input type="number" class="form-control" id="tf-nearby" value="' + escHtml(String(nearby)) + '" min="1" />',
    '    </div>',
    '    <div class="col-6">',
    '      <label class="form-label">' + bbnT('admin.tier_message_radius.label') + '</label>',
    '      <input type="number" class="form-control" id="tf-message" value="' + escHtml(String(message)) + '" min="1" placeholder="' + escHtml(bbnT('admin.tier_message_radius.placeholder')) + '" />',
    '    </div>',
    '  </div>',
    '  <div class="d-flex gap-2 mt-3">',
    '    <button class="btn btn-bbn-primary btn-sm" id="saveTierBtn">',
    '      <i class="bi bi-check2 me-1"></i>' + (isEdit ? bbnT('admin.tier_update.button') : bbnT('admin.tier_create.button')),
    '    </button>',
    '    <button class="btn btn-bbn-ghost btn-sm" id="cancelTierBtn">' + bbnT('admin.cancel.button') + '</button>',
    '  </div>',
    '</div>',
  ].join('');

  wrap.querySelector('#cancelTierBtn').addEventListener('click', function () {
    wrap.classList.add('d-none');
    wrap.innerHTML = '';
  });
  wrap.querySelector('#saveTierBtn').addEventListener('click', function () {
    submitTierForm(existing ? existing.name : null);
  });
}

async function submitTierForm(existingName) {
  var alertEl    = document.getElementById('tierFormAlert');
  var label      = document.getElementById('tf-label').value.trim();
  var cls        = document.getElementById('tf-cls').value;
  var rank       = parseInt(document.getElementById('tf-rank').value, 10);
  var nearbyStr  = document.getElementById('tf-nearby').value.trim();
  var messageStr = document.getElementById('tf-message').value.trim();

  var nearbyM   = parseInt(nearbyStr, 10);
  var messageM  = messageStr ? parseInt(messageStr, 10) : null;

  function showAlert(msg) {
    alertEl.className = 'alert alert-danger';
    alertEl.textContent = msg;
    alertEl.classList.remove('d-none');
  }

  if (!label)                                     return showAlert(bbnT('admin.tier_label_required.error'));
  if (isNaN(nearbyM) || nearbyM < 1)              return showAlert(bbnT('admin.tier_nearby_invalid.error'));
  if (messageStr && (isNaN(messageM) || messageM < 1)) return showAlert(bbnT('admin.tier_message_invalid.error'));

  alertEl.classList.add('d-none');

  var payload = { label: label, cls: cls, rank: rank, nearbyRadiusM: nearbyM, messageRadiusM: messageM };

  if (!existingName) {
    var nameEl = document.getElementById('tf-name');
    var name   = nameEl ? nameEl.value.trim().toLowerCase() : '';
    if (!name || !/^[a-z][a-z0-9_]*$/.test(name))
      return showAlert(bbnT('admin.tier_name_invalid.error'));
    payload.name = name;
  }

  try {
    if (existingName) {
      await window.Api.adminUpdateTier(existingName, payload);
    } else {
      await window.Api.adminCreateTier(payload);
    }
    renderTiersTab(); // re-render the whole tab (fresh list)
  } catch (err) {
    showAlert(err.message);
  }
}

async function deleteTier(name) {
  if (!confirm(bbnT('admin.tier_delete.confirm', { name: name }))) return;
  try {
    await window.Api.adminDeleteTier(name);
    renderTiersTab();
  } catch (err) {
    alert(bbnT('admin.tier_delete.error', { message: err.message }));
  }
}

// ── Roles tab ─────────────────────────────────────────────────

function renderRolesTab() {
  var content = document.getElementById('adminTabContent');
  content.innerHTML = [
    '<p class="text-muted-bb small mb-4">',
    '  ' + bbnT('admin.roles_intro.text'),
    '  ' + bbnT('admin.roles_orthogonal.text'),
    '</p>',
    '<div class="bbn-section mb-3">',
    '  <div class="d-flex align-items-center justify-content-between mb-2">',
    '    <div><strong>user</strong> <span class="badge bg-secondary ms-2">' + bbnT('admin.role_default.label') + '</span></div>',
    '  </div>',
    '  <ul class="text-muted-bb small mb-0 u-pl-1-2rem">',
    '    <li>' + bbnT('admin.role_user_standard.text') + '</li>',
    '    <li>' + bbnT('admin.role_user_limits.text') + '</li>',
    '  </ul>',
    '</div>',
    '<div class="bbn-section mb-3">',
    '  <div class="d-flex align-items-center justify-content-between mb-2">',
    '    <div><strong>admin</strong> <span class="badge bg-danger ms-2">' + bbnT('admin.role_elevated.label') + '</span></div>',
    '  </div>',
    '  <ul class="text-muted-bb small mb-2 u-pl-1-2rem">',
    '    <li>' + bbnT('admin.role_admin_access.text') + '</li>',
    '    <li>' + bbnT('admin.role_admin_self_assign.text') + '</li>',
    '    <li>' + bbnT('admin.role_admin_token.text') + '</li>',
    '  </ul>',
    '  <div class="small u-c-var-bbn-muted-888">',
    '    <i class="bi bi-lock me-1"></i>',
    '    ' + bbnT('admin.role_admin_guard.notice'),
    '  </div>',
    '</div>',
    '<div class="bbn-section mb-3">',
    '  <div class="d-flex align-items-center justify-content-between mb-2">',
    '    <div><strong>venue_manager</strong> <span class="badge bg-info ms-2">' + bbnT('admin.role_elevated.label') + '</span></div>',
    '  </div>',
    '  <ul class="text-muted-bb small mb-0 u-pl-1-2rem">',
    '    <li>' + bbnT('admin.role_vm_regular.text') + '</li>',
    '    <li>' + bbnT('admin.role_vm_manage.text') + '</li>',
    '    <li>' + bbnT('admin.role_vm_limit.text') + '</li>',
    '    <li>' + bbnT('admin.role_vm_restrictions.text') + '</li>',
    '  </ul>',
    '</div>',
  ].join('');
}

// ── Features tab ──────────────────────────────────────────────

var TIER_ORDER = ['guest', 'regular', 'premium', 'unrestricted'];

function _featureTierLabel(t) {
  var labels = {
    guest:        bbnT('admin.tier_guest.option'),
    regular:      bbnT('admin.tier_regular.option'),
    premium:      bbnT('admin.tier_premium.option'),
    unrestricted: bbnT('admin.tier_unrestricted.option'),
  };
  // Custom tiers created by an admin have no translation: show the name capitalised, as before.
  return labels[t] || (t.charAt(0).toUpperCase() + t.slice(1));
}

async function renderFeaturesTab() {
  var content = document.getElementById('adminTabContent');
  content.innerHTML = '<p class="text-muted-bb small">' + bbnT('admin.features_loading.status') + '</p>';
  try {
    var data = await window.Api.adminListFeatures();
    var features = (data.features || []).slice().sort(function (a, b) {
      return a.name.localeCompare(b.name);
    });

    var html = ['<div id="featuresContainer">'];
    html.push('<div class="bbn-section mb-4">');
    html.push('  <p class="small text-muted-bb mb-3">' + bbnT('admin.features_intro.text') + '</p>');
    if (features.length === 0) {
      html.push('  <p class="text-muted-bb small">' + bbnT('admin.features_empty.text') + '</p>');
    } else {
      html.push('  <div class="row g-3">');
      features.forEach(function (f) {
        html.push('    <div class="col-12 col-sm-6 col-md-4">');
        html.push('      <div class="bbn-section p-3">');
        html.push('        <div class="fw-semibold mb-1 u-fs-0-9rem">' + escHtml(f.label) + '</div>');
        html.push('        <code class="small text-muted-bb d-block mb-1">' + escHtml(f.name) + '</code>');
        html.push('        <div class="small text-muted-bb mb-2 u-fs-0-75rem">' + escHtml(f.description) + '</div>');
        html.push('        <div class="d-flex align-items-center gap-2">');
        html.push('          <select class="form-select form-select-sm" id="feature-tier-' + escHtml(f.name) + '" data-feature-name="' + escHtml(f.name) + '">');
        TIER_ORDER.forEach(function (t) {
          var sel = t === (f.minTier || f.min_tier) ? ' selected' : '';
          html.push('            <option value="' + t + '"' + sel + '>' + _featureTierLabel(t) + '</option>');
        });
        html.push('          </select>');
        html.push('          <button class="btn btn-bbn-primary btn-sm flex-shrink-0"'
          + ' data-save-feature="' + escHtml(f.name) + '"'
          + ' data-feature-label="' + escHtml(f.label) + '"'
          + ' data-feature-desc="' + escHtml(f.description) + '"'
          + '>' + bbnT('admin.save.button') + '</button>');
        html.push('        </div>');
        html.push('        <div id="feature-msg-' + escHtml(f.name) + '" class="small mt-1 u-minh-1em"></div>');
        html.push('      </div>');
        html.push('    </div>');
      });
      html.push('  </div>');
    }
    html.push('</div>');
    html.push('</div>');
    content.innerHTML = html.join('');

    content.querySelectorAll('[data-save-feature]').forEach(function (btn) {
      btn.addEventListener('click', function () { saveFeatureMinTier(btn.dataset.saveFeature); });
    });
  } catch (err) {
    content.innerHTML = '<div class="alert alert-danger">' + escHtml(err.message) + '</div>';
  }
}

async function saveFeatureMinTier(name) {
  var sel = document.getElementById('feature-tier-' + name);
  var msg = document.getElementById('feature-msg-' + name);
  var btn = document.querySelector('[data-save-feature="' + name + '"]');
  if (!sel || !msg) return;
  var minTier = sel.value;
  msg.style.color = '';
  msg.textContent = bbnT('admin.saving.status');
  try {
    await window.Api.adminUpdateFeature(name, {
      label:       btn ? btn.dataset.featureLabel : name,
      description: btn ? btn.dataset.featureDesc  : '',
      minTier:     minTier,
    });
    msg.style.color = 'var(--bbn-success, #00e5a0)';
    msg.textContent = bbnT('admin.saved.status');
    setTimeout(function () { if (msg.textContent === bbnT('admin.saved.status')) msg.textContent = ''; }, 2000);
  } catch (err) {
    msg.style.color = 'var(--bbn-danger, #e74c3c)';
    msg.textContent = err.message || bbnT('admin.save_failed.error');
  }
}

// ── Settings tab ──────────────────────────────────────────────

function _settingSectionLabels() {
  return {
    rate_limits: bbnT('admin.section_rate_limits.label'),
    auth:        bbnT('admin.section_auth.label'),
    security:    bbnT('admin.section_security.label'),
    meeting:     bbnT('admin.section_meeting.label'),
    messages:    bbnT('admin.section_messages.label'),
    requests:    bbnT('admin.section_requests.label'),
  };
}

var SETTING_SECTION_ICONS = {
  rate_limits: 'bi-speedometer2',
  auth:        'bi-shield-lock',
  security:    'bi-lock',
  meeting:     'bi-compass',
  messages:    'bi-chat-dots',
  requests:    'bi-arrow-down-up',
};

function _locationConfigFields() {
  return [
    { key: 'store_type', label: bbnT('admin.location_store_type.label'), description: bbnT('admin.location_store_type.hint') },
    { key: 'shard_size_m', label: bbnT('admin.location_shard_size_m.label'), description: bbnT('admin.location_shard_size_m.hint') },
    { key: 'ttl_secs', label: bbnT('admin.location_ttl_secs.label'), description: bbnT('admin.location_ttl_secs.hint') },
    { key: 'update_interval_secs', label: bbnT('admin.location_update_interval_secs.label'), description: bbnT('admin.location_update_interval_secs.hint') },
    { key: 'update_distance_m', label: bbnT('admin.location_update_distance_m.label'), description: bbnT('admin.location_update_distance_m.hint') },
    { key: 'sweep_interval_secs', label: bbnT('admin.location_sweep_interval_secs.label'), description: bbnT('admin.location_sweep_interval_secs.hint') },
    { key: 'nearby_limit', label: bbnT('admin.location_nearby_limit.label'), description: bbnT('admin.location_nearby_limit.hint') },
  ];
}

async function renderSettingsTab() {
  var content = document.getElementById('adminTabContent');
  content.innerHTML = '<p class="text-muted-bb small">' + bbnT('admin.loading.status') + '</p>';

  var settingsData = null;
  try {
    settingsData = await window.Api.adminGetSettings();
  } catch (err) {
    content.innerHTML = '<div class="alert alert-danger">' + escHtml(err.message) + '</div>';
    return;
  }

  var settings = settingsData ? (settingsData.settings || []) : [];

  // Group by section
  var sections = {};
  settings.forEach(function (s) {
    if (!sections[s.section]) sections[s.section] = [];
    sections[s.section].push(s);
  });

  var sectionOrder = ['rate_limits', 'auth', 'security', 'meeting', 'messages', 'requests'];
  Object.keys(sections).forEach(function (k) {
    if (sectionOrder.indexOf(k) === -1) sectionOrder.push(k);
  });

  var sectionLabels = _settingSectionLabels();
  var html = ['<div id="settingsContainer">'];
  sectionOrder.forEach(function (sec) {
    if (!sections[sec]) return;
    var icon  = SETTING_SECTION_ICONS[sec] || 'bi-gear';
    var label = sectionLabels[sec] || sec;
    html.push('<div class="bbn-section mb-4">');
    html.push('  <h6 class="mb-3"><i class="bi ' + icon + ' me-2"></i>' + escHtml(label) + '</h6>');
    html.push('  <div class="row g-3">');
    sections[sec].forEach(function (s) {
      var restartNote = s.restartRequired
        ? '<span class="text-muted-bb ms-1 u-fs-0-7rem" title="' + escHtml(bbnT('admin.settings_restart.tooltip')) + '">' + bbnT('admin.settings_restart.text') + '</span>'
        : '';
      html.push('    <div class="col-12 col-sm-6 col-md-4">');
      html.push('      <label class="form-label small mb-1" for="setting-' + escHtml(s.key) + '">');
      html.push('        ' + escHtml(s.label) + restartNote);
      html.push('      </label>');
      html.push('      <div class="small text-muted-bb mb-1 u-fs-0-7rem">' + escHtml(s.description) + '</div>');
      html.push('      <div class="input-group input-group-sm">');
      html.push('        <input type="number" class="form-control" id="setting-' + escHtml(s.key) + '"');
      html.push('               data-setting-key="' + escHtml(s.key) + '"');
      html.push('               value="' + escHtml(String(s.value)) + '" min="0" />');
      html.push('        <button class="btn btn-bbn-primary btn-sm" data-save-setting="' + escHtml(s.key) + '">' + bbnT('admin.save.button') + '</button>');
      html.push('      </div>');
      html.push('      <div id="setting-msg-' + escHtml(s.key) + '" class="small mt-1 u-minh-1em"></div>');
      html.push('    </div>');
    });
    html.push('  </div>');
    html.push('</div>');
  });

  // Location section — placeholder updated once config loads
  html.push('<div class="bbn-section mb-4" id="locConfigSection">');
  html.push('  <h6 class="mb-3"><i class="bi bi-geo-alt me-2"></i>' + bbnT('admin.location.heading') + '</h6>');
  html.push('  <p class="small text-muted-bb" id="locConfigStatus">' + bbnT('admin.loading.status') + '</p>');
  html.push('</div>');

  html.push('</div>');
  content.innerHTML = html.join('');

  content.querySelectorAll('[data-save-setting]').forEach(function (btn) {
    btn.addEventListener('click', function () { saveSettingValue(btn.dataset.saveSetting); });
  });
  content.querySelectorAll('[data-setting-key]').forEach(function (inp) {
    inp.addEventListener('keydown', function (e) {
      if (e.key === 'Enter') saveSettingValue(inp.dataset.settingKey);
    });
  });

  // Load location config in background — don't block settings render
  window.Api.adminGetLocationConfig()
    .then(function (locData) {
      var sec = document.getElementById('locConfigSection');
      if (!sec) return;
      var locHtml = ['<div class="row g-3">'];
      _locationConfigFields().forEach(function (field) {
        var val = locData[field.key];
        if (val === undefined || val === null) return;
        locHtml.push('  <div class="col-12 col-sm-6 col-md-4">');
        locHtml.push('    <div class="form-label small mb-1">' + escHtml(field.label) + '</div>');
        locHtml.push('    <div class="small text-muted-bb mb-1 u-fs-0-7rem">' + escHtml(field.description) + '</div>');
        locHtml.push('    <div class="form-control form-control-sm text-muted-bb u-x24">' + escHtml(String(val)) + '</div>');
        locHtml.push('  </div>');
      });
      locHtml.push('</div>');
      var statusEl = document.getElementById('locConfigStatus');
      if (statusEl) statusEl.outerHTML = locHtml.join('');
    })
    .catch(function () {
      var statusEl = document.getElementById('locConfigStatus');
      if (statusEl) statusEl.textContent = bbnT('admin.location_config_unavailable.error');
    });
}

async function saveSettingValue(key) {
  var inp = document.getElementById('setting-' + key);
  var msg = document.getElementById('setting-msg-' + key);
  if (!inp || !msg) return;
  var val = parseInt(inp.value, 10);
  if (isNaN(val) || val < 0) {
    msg.style.color = 'var(--bbn-danger, #e74c3c)';
    msg.textContent = bbnT('admin.setting_invalid.error');
    return;
  }
  msg.style.color = '';
  msg.textContent = bbnT('admin.saving.status');
  try {
    await window.Api.adminUpdateSetting(key, val);
    msg.style.color = 'var(--bbn-success, #00e5a0)';
    msg.textContent = bbnT('admin.saved.status');
    setTimeout(function () { if (msg.textContent === bbnT('admin.saved.status')) msg.textContent = ''; }, 2000);
  } catch (err) {
    msg.style.color = 'var(--bbn-danger, #e74c3c)';
    msg.textContent = err.message || bbnT('admin.save_failed.error');
  }
}

// Auto-run when loaded as extra_js
(window.__authReady || Promise.resolve()).then(function () {
  if (document.getElementById('adminPanel')) initAdmin();
});
