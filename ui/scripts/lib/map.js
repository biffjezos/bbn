// map.js
// ============================================================
// bOOmbOOm.NOW! — ES6 Module
// Map rendering only. Geolocation lives in GeoModule.
// Nearby users arrive via 'geo:nearby' CustomEvent pushed from GeoModule.
// ============================================================

import { GeoState } from './geo.js';
import { rememberedPosition } from './last-position.js';
import { t } from './i18n.js';
import { getMeetList, isMeeting, toggleMeet, removeMeet, removeFavouriteAndTracking, clearMeet, getMaxTargets, buildMeetRows, meetPillView } from './meet.js';

let map = null;
let canvasRenderer = null;
let selfMarker = null;
let selfCircle = null;
let markers = {};
let favIds = new Set();
let favOnline = new Map();
let favEntries = new Map();
let favLines = {};
let lastNearbyUsers = [];
let meetControl = null;
let lastBearing = null;
let lastSex = undefined;
let viewRadius = 0;

// Tile provider comes from <meta name="bbn-tile-*"> tags rendered by the server
// (env MAP_TILE_URL etc.); falls back to OpenStreetMap, e.g. on the static site.
const meta = (n) => document.querySelector(`meta[name="bbn-${n}"]`)?.content || '';
const DEFAULT_TILE_URL = 'https://tile.openstreetmap.org/{z}/{x}/{y}.png';
const TILE_URL = meta('tile-url').startsWith('https://') ? meta('tile-url') : DEFAULT_TILE_URL;
const TILE_ATTR = meta('tile-attr') || '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors';
const TILE_MAX_ZOOM = Number(meta('tile-max-zoom')) || 19;
const TILE_DARK = meta('tile-dark') === '1';
const DEFAULT_ZOOM = 17;

function getZoom() { return window.BbnPrefs?.mapZoom?.() ?? DEFAULT_ZOOM; }
function showFavPins() { return window.BbnPrefs?.showFavPins?.() ?? true; }

function markerEmoji(sex) { return sex === 'f' ? '👌' : sex === 'm' ? '👆' : '👊'; }
function markerClass(sex) { return sex === 'f' ? 'female' : sex === 'm' ? 'male' : 'guest'; }

function escHtml(str) {
  return String(str || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function haversineM(lat1, lon1, lat2, lon2) {
  const R = 6371000;
  const toR = d => d * Math.PI / 180;
  const dLat = toR(lat2 - lat1), dLon = toR(lon2 - lon1);
  const a = Math.sin(dLat/2)**2 + Math.cos(toR(lat1))*Math.cos(toR(lat2))*Math.sin(dLon/2)**2;
  return R * 2 * Math.atan2(Math.sqrt(a), Math.sqrt(1 - a));
}

function fmtDist(m) { return m < 1000 ? Math.round(m) + ' m' : (m/1000).toFixed(1) + ' km'; }

function getBearing(lat1, lon1, lat2, lon2) {
  const toR = d => d * Math.PI / 180;
  const dLon = toR(lon2 - lon1);
  const y = Math.sin(dLon) * Math.cos(toR(lat2));
  const x = Math.cos(toR(lat1)) * Math.sin(toR(lat2)) - Math.sin(toR(lat1)) * Math.cos(toR(lat2)) * Math.cos(dLon);
  return ((Math.atan2(y, x) * 180 / Math.PI) + 360) % 360;
}

function bezierCurve(p1, p2, curvature = 0.22, n = 40) {
  const midLat = (p1[0]+p2[0])/2;
  const midLng = (p1[1]+p2[1])/2;
  const dLat = p2[0]-p1[0];
  const dLng = p2[1]-p1[1];
  const cpLat = midLat - dLng*curvature;
  const cpLng = midLng + dLat*curvature;

  const pts = [];
  for (let i=0;i<=n;i++){
    const t = i/n, u = 1-t;
    pts.push([
      u*u*p1[0] + 2*u*t*cpLat + t*t*p2[0],
      u*u*p1[1] + 2*u*t*cpLng + t*t*p2[1]
    ]);
  }

  const t = 0.5;
  const tLat = 2*(t-1)*p1[0] + (2-4*t)*cpLat + 2*t*p2[0];
  const tLng = 2*(t-1)*p1[1] + (2-4*t)*cpLng + 2*t*p2[1];
  let angle = Math.atan2(tLng,tLat)*180/Math.PI;
  if(angle>90) angle-=180;
  if(angle<-90) angle+=180;

  // Compass bearing of the curve a very short way out from p1 (t=0.01): the heading of the drawn line at the start.
  const t0 = 0.01, u0 = 1-t0;
  const startBearing = getBearing(
    p1[0], p1[1],
    u0*u0*p1[0] + 2*u0*t0*cpLat + t0*t0*p2[0],
    u0*u0*p1[1] + 2*u0*t0*cpLng + t0*t0*p2[1]
  );

  return { pts, mid: pts[Math.floor(n/2)], angle, startBearing };
}

/** The venue colour comes from the one palette (colours.css), so the house, its circle and its favourite line agree. */
function venueColour(){ return getComputedStyle(document.documentElement).getPropertyValue('--bbn-venue').trim(); }

function makeLeafIcon(sex, isSelf, accountType){
  const isVenue = accountType==='venue';
  const cls = 'bbn-marker' + (isSelf?' self':'') + (isVenue?' venue':' '+markerClass(sex));
  const size = isSelf?46:38;
  const anchor = isSelf?23:19;
  const inner = isVenue?`<i class="bi bi-house-fill"></i>`:markerEmoji(sex);
  return L.divIcon({
    html:`<div class="${cls}" title="${isSelf?t('map.self_marker.tooltip'):''}">${inner}</div>`,
    className:'',
    iconSize:[size,size],
    iconAnchor:[anchor,anchor]
  });
}

function getSelfId() {
  return window.Auth?.getMyId?.() ?? null;
}

function getSelfAccountType() {
  return window.Auth?.getAccountType?.() ?? null;
}

// The map exists from the start. With no known position it is zoomed out over the whole world, because the browser's
// location prompt can wait for the person; the first fix flies in to the real position (the user's zoom setting, or
// the default for a guest). After a page change or a login the last known position is remembered (last-position.js):
// the map opens on it at once, with no world view and no fly-in, and the fresh fix only moves the marker.
const WORLD_VIEW = { centre: [25, 10], zoom: 2 };
const FLY_IN_SECONDS = 2.5;
let located = false;

function initMap(){
  if(map) return;
  if(!document.getElementById('map')) return;
  const last = rememberedPosition();
  map = L.map('map',{
    center: last ? [last.lat,last.lng] : WORLD_VIEW.centre,
    zoom: last ? getZoom() : WORLD_VIEW.zoom,
    zoomControl:true, worldCopyJump:true,
  });
  L.tileLayer(TILE_URL,{attribution:TILE_ATTR,maxZoom:TILE_MAX_ZOOM}).addTo(map);
  if(TILE_DARK) map.getPane('tilePane').classList.add('bbn-tiles-dark');
  canvasRenderer = L.canvas({padding:0.5});
  if(last){
    located = true;
    GeoState.pos = { lat:last.lat, lng:last.lng };
    placeSelfMarker(last.lat,last.lng);
  }
}

/** The first position fix: the world view animates to the person; later fixes only move the marker. */
function flyInOnce(lat,lng){
  if(located) return;
  located = true;
  map.flyTo([lat,lng], getZoom(), {animate:true, duration:FLY_IN_SECONDS});
}

function placeSelfMarker(lat,lng){
  const sex = window.Auth?.getSex?.() ?? null;
  const accountType = getSelfAccountType();
  const isVenue = accountType==='venue';
  const radius = viewRadius;

  if(selfMarker){
    selfMarker.setLatLng([lat,lng]);
    if(sex!==lastSex){
      lastSex = sex;
      selfMarker.setIcon(makeLeafIcon(sex,true,accountType));
      if(lastBearing!==null) setSelfBearing(lastBearing);
    }
  } else {
    lastSex = sex;
    selfMarker = L.marker([lat,lng],{
      icon: makeLeafIcon(sex,true,accountType),
      zIndexOffset:-1000
    }).addTo(map);
  }

  if(radius>0){
    const clr = isVenue?venueColour():sex==='f'?'#e8186d':sex==='m'?'#0eb8e8':'#ffd200';
    if(selfCircle){
      selfCircle.setLatLng([lat,lng]);
      selfCircle.setRadius(radius);
      selfCircle.setStyle({color:clr,fillColor:clr});
    } else {
      selfCircle = L.circle([lat,lng],{
        radius, color:clr, fillColor:clr, fillOpacity:0.055, weight:1.5, opacity:0.38, interactive:false, renderer:canvasRenderer
      }).addTo(map);
    }
  } else if(selfCircle){
    map.removeLayer(selfCircle);
    selfCircle=null;
  }
}

// ── Profile popup on a marker (user: name, age, avatar, room for more; venue: name, address, opening hours,
// description). It has a close button and closes on a click elsewhere on the map (Leaflet's popup default). ──────────
const pinData = {};

function textEl(tag, className, text){
  const el = document.createElement(tag);
  if(className) el.className = className;
  el.textContent = text;
  return el;
}

/** The actions of a registered viewer on a registered target, as icon buttons like the favourites page: favourites
 *  toggle (star: add, filled star: remove), track distance (compass, favourites only), Message (only when messaging is
 *  possible: mutual favourites, and the venue takes messages), View profile. */
function pinActions(u, errorEl){
  const box = document.createElement('div');
  box.className = 'd-flex justify-content-center align-items-center gap-2 mt-3';
  const name = encodeURIComponent(u.nickname || '');
  const uid = encodeURIComponent(u.userId);
  const iconBtn = (tag, icon, title, extra='') => {
    const el = document.createElement(tag);
    el.className = 'btn fav-action-btn fs-5 ' + extra;
    el.title = title;
    el.setAttribute('aria-label', title);
    const i = document.createElement('i');
    i.className = 'bi ' + icon;
    el.append(i);
    return el;
  };
  const failed = (btn, err) => {
    btn.disabled = false;
    errorEl.textContent = t('profile.action_failed.error', {message: err.message});
    popup?.update();
  };
  const isFav = favIds.has(u.userId);

  const star = iconBtn('button', isFav ? 'bi-star-fill' : 'bi-star', isFav ? t('favourites.remove.tooltip') : t('favourites.add.tooltip'));
  star.type = 'button';
  star.addEventListener('click', async ()=>{
    star.disabled = true;
    try{
      if(isFav) await removeFavouriteAndTracking(u.userId);
      else await window.Api.addFavourite(u.userId);
      await loadFavourites();
      openPinPopup(u.userId);
    }catch(err){ failed(star, err); }
  });
  box.append(star);

  if(isFav){
    const tracked = isMeeting(u.userId);
    const compass = iconBtn('button', tracked ? 'bi-compass-fill' : 'bi-compass',
      tracked ? t('favourites.meet_stop.tooltip') : t('favourites.compass.tooltip'), 'fav-meet-btn' + (tracked ? ' active' : ''));
    compass.type = 'button';
    compass.addEventListener('click', ()=>{
      const r = toggleMeet(u.userId, u.nickname);
      if(r.limitReached){
        errorEl.textContent = t('favourites.limit.notice', {max: getMaxTargets()});
        popup?.update();
        return;
      }
      openPinPopup(u.userId);
    });
    box.append(compass);
  }

  const fav = favEntries.get(u.userId);
  if(fav && fav.mutual === true && fav.canReceiveMessages !== false){
    const msg = iconBtn('a', 'bi-chat-dots', t('favourites.message.tooltip'), 'text-body');
    msg.href = `/messages/thread/?uid=${uid}&name=${name}`;
    box.append(msg);
  }

  const profile = iconBtn('a', 'bi-person', t('map.popup.profile.button'), 'text-body');
  profile.href = `/profile/view/?uid=${uid}&name=${name}`;
  box.append(profile);
  return box;
}

function pinPopupContent(u){
  const isVenue = u.accountType==='venue';
  const box = document.createElement('div');
  box.className = 'text-center position-relative';

  // Bootstrap's own close button (Leaflet's default one is not part of the look and feel).
  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'btn-close btn-close-white fs-5 position-absolute top-0 end-0';
  close.setAttribute('aria-label', t('map.popup.close.button'));
  close.addEventListener('click', ()=>map?.closePopup());
  box.append(close);

  const avatar = document.createElement('div');
  avatar.className = 'bbn-pub-avatar bbn-pin-avatar mx-auto ' + (isVenue ? 'venue' : markerClass(u.sex));
  if(isVenue){ const icon = document.createElement('i'); icon.className = 'bi bi-house-fill'; avatar.append(icon); }
  else avatar.textContent = markerEmoji(u.sex);
  box.append(avatar, textEl('h6', 'heading-serif mb-1', u.nickname || ''));

  const sexName = u.sex==='f' ? t('profile.sex_female.label') : u.sex==='m' ? t('profile.sex_male.label') : '';
  const meta = isVenue ? t('profile.venue.text') : [u.age ? String(u.age) : '', sexName].filter(Boolean).join(' · ');
  if(meta) box.append(textEl('p', 'text-muted-bb small mb-2', meta));

  const details = document.createElement('div');
  // A venue's texts load later: the room for the longest allowed ones (address 128, hours 128, description 500 characters) is
  // reserved from the start, so the popup does not jump when they arrive.
  if(isVenue) details.className = 'bbn-pin-venue-details overflow-hidden';
  box.append(details);
  if(!isVenue){
    details.append(textEl('p', 'text-faint small mb-0', t('profile.more_details.text')));
  }
  const errorEl = textEl('p', 'text-danger small mt-2 mb-0', '');
  if(window.Auth?.isRegistered?.() && u.isRegistered !== false){
    box.append(pinActions(u, errorEl), errorEl);
  }
  if(!isVenue) return box;
  // A venue's details come from its public profile (not part of the map data).
  window.Api?.getProfile?.(u.userId).then(profile=>{
    const line = (icon, text) => {
      const p = document.createElement('p');
      p.className = 'text-muted-bb small mb-1';
      const i = document.createElement('i');
      i.className = 'bi ' + icon + ' me-1';
      p.append(i, document.createTextNode(text));
      details.append(p);
    };
    if(profile.address) line('bi-geo-alt', profile.address);
    if(profile.openingHours) line('bi-clock', profile.openingHours);
    if(profile.description) details.append(textEl('p', 'small mt-2 mb-0', profile.description));
    popup?.update();
  }).catch(()=>{});
  return box;
}

let popup = null;
function openPinPopup(userId){
  const u = pinData[userId], m = markers[userId];
  if(!u || !m) return;
  popup = L.popup({closeButton:false, closeOnClick:true, autoClose:true, minWidth:260, maxWidth:260, offset:[0,-14], className:'bbn-pin-popup'})
    .setLatLng(m.getLatLng())
    .setContent(pinPopupContent(u))
    .openOn(map);
}

function renderMarkers(users){
  const selfId = getSelfId();
  const seen = new Set();
  users.forEach(u=>{
    const ulat = u.lat, ulng = u.lon ?? u.lng;
    seen.add(u.userId);
    if(selfId && u.userId === selfId) return; // never render yourself as a nearby-user marker
    pinData[u.userId] = u;
    if(markers[u.userId]){
      markers[u.userId].setLatLng([ulat,ulng]);
      return;
    }
    const m = L.marker([ulat,ulng],{icon:makeLeafIcon(u.sex,false,u.accountType)}).addTo(map);
    m.on('click',()=>openPinPopup(u.userId));
    markers[u.userId] = m;
  });
  Object.keys(markers).forEach(uid=>{
    if(!seen.has(uid)){ map.removeLayer(markers[uid]); delete markers[uid]; delete pinData[uid]; }
  });
}

function drawFavLines(selfPos, users){
  if(!window.Auth?.isRegistered()) return;
  if(!showFavPins()){
    Object.keys(favLines).forEach(uid=>{ map.removeLayer(favLines[uid].polyline); delete favLines[uid]; });
    return;
  }
  const sp = [selfPos.lat,selfPos.lng];
  const activeIds = new Set();
  users.forEach(u=>{
    if(!favIds.has(u.userId)) return;
    const up = [u.lat,u.lon ?? u.lng];
    const {pts} = bezierCurve(sp,up);
    const isVenueFav = u.accountType==='venue';
    const favColor = isVenueFav?venueColour():u.sex==='f'?'rgba(232,24,109,0.5)':u.sex==='m'?'rgba(14,184,232,0.5)':'rgba(255,255,255,0.3)';
    activeIds.add(u.userId);
    if(favLines[u.userId]){ favLines[u.userId].polyline.setLatLngs(pts); }
    else {
      const polyline = L.polyline(pts,{color:favColor,opacity:isVenueFav?0.7:1,weight:2,dashArray:'8 8',className:'bbn-fav-line',interactive:false}).addTo(map);
      favLines[u.userId]={polyline};
    }
  });
  Object.keys(favLines).forEach(uid=>{
    if(!activeIds.has(uid)){ map.removeLayer(favLines[uid].polyline); delete favLines[uid]; }
  });
}

function updateMeetingMode(selfPos, users){
  const list = getMeetList();
  if(!list.length){ if(meetControl){meetControl.remove();meetControl=null;} setSelfBearing(null); return; }
  if(!meetControl){
    meetControl = L.control({position:'topright'});
    meetControl.onAdd=function(){
      const div=L.DomUtil.create('div','bbn-meet-pill');
      L.DomEvent.disableClickPropagation(div);
      return div;
    };
    meetControl.addTo(map);
  }
  const rows = buildMeetRows(list, users, favOnline,
    p=>haversineM(selfPos.lat,selfPos.lng,p.lat,p.lon??p.lng));
  const view = meetPillView(rows, getMaxTargets(), fmtDist, escHtml);

  const pillEl = meetControl.getContainer();
  pillEl.classList.remove('bbn-meet-pill--male','bbn-meet-pill--female','bbn-meet-pill--list');
  if(!view.single) pillEl.classList.add('bbn-meet-pill--list');
  else if(view.sex==='m') pillEl.classList.add('bbn-meet-pill--male');
  else if(view.sex==='f') pillEl.classList.add('bbn-meet-pill--female');
  pillEl.innerHTML = view.html;

  pillEl.querySelectorAll('[data-meet-remove]').forEach(btn=>btn.addEventListener('click',()=>{
    removeMeet(btn.dataset.meetRemove);
  }));
  pillEl.querySelector('.bbn-meet-clear')?.addEventListener('click',()=>clearMeet());

  // The arrow on your own marker is only unambiguous with exactly one tracked person.
  const partner = list.length===1 ? users.find(u=>u.userId===list[0].uid) : null;
  // The hand follows the drawn line (its heading just outside your marker), not the straight way to the target.
  if(partner){
    const {startBearing} = bezierCurve([selfPos.lat,selfPos.lng],[partner.lat,partner.lon??partner.lng]);
    setSelfBearing(startBearing);
  }
  else setSelfBearing(null);
}

function setSelfBearing(deg){
  lastBearing=deg;
  const inner=selfMarker?.getElement()?.querySelector('.bbn-marker');
  if(!inner) return;
  inner.style.setProperty('--bbn-bearing',deg!=null?deg+'deg':'0deg');
}

// ── Public API ────────────────────────────────────────────────

function refreshMarkers(){ if(map && GeoState.pos) placeSelfMarker(GeoState.pos.lat,GeoState.pos.lng); }
function centreOnSelf(){ if(map && GeoState.pos) map.setView([GeoState.pos.lat,GeoState.pos.lng],getZoom(),{animate:true}); }
function onGuestExpired(){
  Object.values(markers).forEach(m=>map?.removeLayer(m)); markers={};
  Object.values(favLines).forEach(fl=>map?.removeLayer(fl.polyline)); favLines={};
  if(selfMarker){map?.removeLayer(selfMarker);selfMarker=null;}
  if(selfCircle){map?.removeLayer(selfCircle);selfCircle=null;}
  if(meetControl){meetControl.remove();meetControl=null;}
}
function onLogout(){
  Object.values(markers).forEach(m=>map?.removeLayer(m)); markers={};
  Object.values(favLines).forEach(fl=>map?.removeLayer(fl.polyline)); favLines={};
  if(selfMarker){map?.removeLayer(selfMarker);selfMarker=null;}
  if(selfCircle){map?.removeLayer(selfCircle);selfCircle=null;}
  if(meetControl){meetControl.remove();meetControl=null;}
  lastNearbyUsers=[]; favIds=new Set(); favOnline=new Map(); favEntries=new Map();
  viewRadius=0;
  setSelfBearing(null);
  // refreshRadius() is called from Auth.onGuestReady in boomboom.js
  // after initGuest() completes and _token is the guest token (correct tier).
}
function refreshSelf(){ if(map && GeoState.pos) placeSelfMarker(GeoState.pos.lat,GeoState.pos.lng); }
function refreshRadius(){
  const tier=window.Auth?.getTier?.()||'guest';
  const wasRegistered=window.Auth?.isRegistered?.()||false;
  window.Api.getNearbyRadius(tier).then(data=>{
    // Discard stale result if login/logout happened while request was in flight
    if((window.Auth?.isRegistered?.()||false)!==wasRegistered) return;
    viewRadius=data.radiusM??0;
    if(map && GeoState.pos) placeSelfMarker(GeoState.pos.lat,GeoState.pos.lng);
  }).catch(()=>{});
}

// ── Event listeners ───────────────────────────────────────────

window.addEventListener('geo:nearby', e=>{
  lastNearbyUsers = e.detail.users || [];
  if(!map) return;
  renderMarkers(lastNearbyUsers);
  if(GeoState.pos){
    drawFavLines(GeoState.pos,lastNearbyUsers);
    updateMeetingMode(GeoState.pos,lastNearbyUsers);
  }
});

window.addEventListener('geo:position', e=>{
  const {lat,lng}=e.detail;
  if(!map) initMap();
  if(!map) return;
  placeSelfMarker(lat,lng);
  flyInOnce(lat,lng);
  if(lastNearbyUsers.length){
    drawFavLines({lat,lng},lastNearbyUsers);
    updateMeetingMode({lat,lng},lastNearbyUsers);
  }
});

// Same tab (custom event, also fired when the limit loads) and other tabs (storage event).
window.addEventListener('bbn:meet-changed', ()=>{
  if(map && GeoState.pos) updateMeetingMode(GeoState.pos,lastNearbyUsers);
});
window.addEventListener('storage', e=>{
  if(e.key?.startsWith('bbn_meet:') && map && GeoState.pos) updateMeetingMode(GeoState.pos,lastNearbyUsers);
});

// Called by boomboom.js after auth resolves (avoids window.__authReady timing issues)
function loadFavourites(){
  if(!window.Auth?.isRegistered()) return;
  return window.Api.getFavourites().then(data=>{
    favIds=new Set((data.favourites||[]).map(f=>f.userId));
    favOnline=new Map((data.favourites||[]).map(f=>[f.userId,f.online]));
    favEntries=new Map((data.favourites||[]).map(f=>[f.userId,f]));
    if(map && GeoState.pos && lastNearbyUsers.length) drawFavLines(GeoState.pos,lastNearbyUsers);
  }).catch(()=>{});
}

// Show the world straight away, before any location is known.
if(document.readyState==='loading') document.addEventListener('DOMContentLoaded', initMap);
else initMap();

export const MapModule = { centreOnSelf, refreshMarkers, onGuestExpired, onLogout, refreshSelf, refreshRadius, loadFavourites };