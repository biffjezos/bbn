// ============================================================
// bOOmbOOm.NOW! — Favourites Module (ES Module)
// ============================================================

import { Auth } from './auth.js';
import { Api } from './api.js';
import { t } from './i18n.js';
import { isMeeting, toggleMeet, removeMeet, getMaxTargets } from './meet.js';

let cachedFavourites = null;
let cachedBlockedIds = null;
let searchDebounce   = null;

// ── Helpers ────────────────────────────────────────────────

function escHtml(str) {
  return String(str || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function isRegistered() {
  try {
    if (typeof Auth?.isRegistered === 'function') return Auth.isRegistered();
    const payload = JSON.parse(atob(Auth.getToken().split('.')[1]));
    return ['user','admin','venue_manager'].includes(payload.role);
  } catch { return false; }
}

function sexClass(sex) { return sex === 'f' ? 'female' : sex === 'm' ? 'male' : 'unknown'; }
function sexEmoji(sex)  { return sex === 'f' ? '👌' : sex === 'm' ? '👆' : '👊'; }

function loadingHtml(text = t('favourites.loading.text')) {
  return `<div class="bbn-loading"><p>${escHtml(text)}</p></div>`;
}

// ── Meeting mode ───────────────────────────────────────────

function getMyId() {
  try { return JSON.parse(atob(Auth.getToken().split('.')[1])).sub; } catch { return null; }
}


// ── Search parser ──────────────────────────────────────────

function parseSearchQuery(raw) {
  const result = { text:'', ageMin:null, ageMax:null, sex:null, online:null, accountType:null };
  const textParts = [];

  const normalized = raw
    .replace(/\b(age|sex|online|type)\s*:\s*/gi, (_, k) => k.toLowerCase()+':')
    .replace(/\bage:([<>]=?)\s*(\d)/g, 'age:$1$2')
    .replace(/\bage:(\d+)\s*-\s*(\d+)/g, 'age:$1-$2');

  for (const part of normalized.trim().split(/\s+/).filter(Boolean)) {
    const lo = part.toLowerCase();
    const rangeM = lo.match(/^age:(\d+)-(\d+)$/);
    if (rangeM) { result.ageMin=parseInt(rangeM[1]); result.ageMax=parseInt(rangeM[2]); continue; }
    const lteM = lo.match(/^age:<=(\d+)$/); if (lteM) { result.ageMax=parseInt(lteM[1]); continue; }
    const gteM = lo.match(/^age:>=(\d+)$/); if (gteM) { result.ageMin=parseInt(gteM[1]); continue; }
    const ltM = lo.match(/^age:<(\d+)$/); if (ltM) { result.ageMax=parseInt(ltM[1])-1; continue; }
    const gtM = lo.match(/^age:>(\d+)$/); if (gtM) { result.ageMin=parseInt(gtM[1])+1; continue; }
    const exactM = lo.match(/^age:(\d+)$/); if (exactM) { result.ageMin=result.ageMax=parseInt(exactM[1]); continue; }
    if (lo==='sex:m'||lo==='sex:f'){result.sex=lo.slice(4); continue;}
    if (lo==='online:yes'){result.online=true; continue;}
    if (lo==='online:no'){result.online=false; continue;}
    if (lo==='type:venue'){result.accountType='venue'; continue;}
    if (lo==='type:user'){result.accountType='user'; continue;}
    textParts.push(part);
  }

  result.text = textParts.join(' ');
  return result;
}

function matchesFav(f,q){
  if(q.text && !f.nickname.toLowerCase().includes(q.text.toLowerCase())) return false;
  if(q.sex && f.sex!==q.sex) return false;
  if(q.online!==null && f.online!==q.online) return false;
  if(q.accountType && f.accountType!==q.accountType) return false;
  return true;
}

// ── Render helpers ─────────────────────────────────────────

function fmtRangeDate(iso){
  const d=new Date(iso); const now=new Date(); const pad=n=>String(n).padStart(2,'0');
  const time=`${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if(d.toDateString()===now.toDateString()) return t('favourites.today.text', { time });
  const months=[t('favourites.month_jan.text'),t('favourites.month_feb.text'),t('favourites.month_mar.text'),t('favourites.month_apr.text'),t('favourites.month_may.text'),t('favourites.month_jun.text'),t('favourites.month_jul.text'),t('favourites.month_aug.text'),t('favourites.month_sep.text'),t('favourites.month_oct.text'),t('favourites.month_nov.text'),t('favourites.month_dec.text')];
  const day=`${d.getDate()} ${months[d.getMonth()]}`;
  return d.getFullYear()===now.getFullYear()?`${day} ${time}`:`${day} ${d.getFullYear()}`;
}

function favItemHtml(f,isFav,unreadIds=new Set(),blockedIds=new Set()){
  const _base='';
  const profileHref=`${_base}/profile/view/?uid=${encodeURIComponent(f.userId)}&name=${encodeURIComponent(f.nickname)}`;
  const threadHref=`${_base}/messages/thread/?uid=${encodeURIComponent(f.userId)}&name=${encodeURIComponent(f.nickname)}`;
  const isMeet=isMeeting(f.userId);
  const isSelf=f.userId===getMyId(); const isBlocked=!isSelf && blockedIds.has(f.userId);
  const badge=f.online?'<span class="badge badge-online">'+t('favourites.online.status')+'</span>':'<span class="badge badge-offline">'+t('favourites.offline.status')+'</span>';
  const ageBadge=f.age?`<span class="text-muted-bb ms-1 small">${escHtml(String(f.age))}</span>`:'';
  const meetCls=isMeet?'fav-meet-btn active':'fav-meet-btn';
  const meetTitle=isMeet?t('favourites.meet_stop.tooltip'):t('favourites.compass.tooltip');
  const meetIcon=isMeet?'bi-compass-fill':'bi-compass';
  const hasUnread=unreadIds.has(f.userId);
  const msgCls=`fav-msg-btn${hasUnread?' fav-msg--unread':''}`;
  const canReceiveMsg=f.canReceiveMessages!==false;
  const canMsg=canReceiveMsg && (isSelf || (!isBlocked && f.withinRange===true));
  const msgBtnHtml=canMsg?`<a href="${threadHref}" class="btn fav-action-btn ${msgCls}" title="${isSelf?t('favourites.message_self.tooltip'):t('favourites.message.tooltip')}"><i class="bi bi-chat-dots"></i></a>`:'';
  let rangeLine='';
  if(isBlocked) rangeLine=' <span class="badge bg-secondary">'+t('favourites.blocked.status')+'</span>';
  else if(f.withinRange===true) rangeLine=' <span class="badge badge-in-range">'+t('favourites.in_range.status')+'</span>';
  else if(f.withinRangeAt) rangeLine=` <span class="fav-range-hint">${t('favourites.last_in_range.text', { when: fmtRangeDate(f.withinRangeAt) })}</span>`;
  const rightBtns=isFav?`<button class="btn fav-action-btn ${meetCls}" data-userid="${escHtml(f.userId)}" data-nickname="${escHtml(f.nickname)}" data-sex="${escHtml(f.sex||'')}" title="${meetTitle}"><i class="bi ${meetIcon}"></i></button>${msgBtnHtml}<button class="btn fav-action-btn fav-remove-btn" data-userid="${escHtml(f.userId)}" title="${t('favourites.remove.tooltip')}"><i class="bi bi-star-fill"></i></button>`:`<button class="btn fav-action-btn fav-add-btn" data-userid="${escHtml(f.userId)}" data-nickname="${escHtml(f.nickname)}" title="${t('favourites.add.tooltip')}"><i class="bi bi-star"></i></button>${msgBtnHtml}`;
  const isVenue=f.accountType==='venue';
  const avatarCls=isVenue?'venue':sexClass(f.sex);
  const avatarInner=isVenue?'<i class="bi bi-house-fill"></i>':sexEmoji(f.sex);

  return `<div class="fav-item ${isVenue? 'venue' : sexClass(f.sex)}" data-userid="${escHtml(f.userId)}">
    <a href="${profileHref}" class="fav-avatar ${avatarCls}" style="text-decoration:none">${avatarInner}</a>
    <div class="flex-grow-1 min-w-0">
      <div class="d-flex align-items-baseline gap-1 flex-wrap">
        <a href="${profileHref}" class="fav-name text-decoration-none text-white">${escHtml(f.nickname)}</a>${ageBadge}
      </div>
      <div class="mt-1">${badge}${rangeLine}</div>
    </div>
    <div class="fav-actions">${rightBtns}</div>
  </div>`;
}

function sectionHtml(title, items, isFav, unreadIds=new Set(), blockedIds=new Set()){
  if(!items.length) return '';
  return `<div class="bbn-search-section mb-2"><div class="bbn-search-section-label text-muted-bb small mb-1">${escHtml(title)}</div>${items.map(f=>favItemHtml(f,isFav,unreadIds,blockedIds)).join('')}</div>`;
}

// ── Main render ─────────────────────────────────────────────

export async function renderFavourites(forceReload=false){
  const wrap=document.getElementById('favListWrap');
  if(!wrap) return;

  if(!isRegistered()){
    wrap.innerHTML=`<div class="bbn-empty"><i class="bi bi-star"></i><p>${t('favourites.login_prompt.text')}</p><button class="btn btn-bbn-primary mt-3" data-bs-toggle="modal" data-bs-target="#loginModal">${t('favourites.login.button')}</button></div>`;
    return;
  }

  if(!cachedFavourites || forceReload){
    wrap.innerHTML=loadingHtml(t('favourites.loading_favourites.text'));
    try { const { favourites=[] }=await Api.getFavourites(); cachedFavourites=favourites; } 
    catch(err){ wrap.innerHTML=`<div class="alert alert-danger mt-3">${escHtml(err.message)}</div>`; return; }
    try { const { blocks=[] }=await Api.getBlocks(); cachedBlockedIds=new Set(blocks.map(b=>b.userId)); }
    catch{ cachedBlockedIds=new Set(); }
  }

  const blockedIds=cachedBlockedIds||new Set();
  const rawQuery=document.getElementById('favSearch')?.value||'';
  const q=parseSearchQuery(rawQuery);
  const hasQuery=rawQuery.trim().length>0;

  if(!hasQuery) await renderFavList(wrap, cachedFavourites, blockedIds);
  else await renderSearchResults(wrap, q, rawQuery, blockedIds);

  bindListEvents(wrap);
}

async function renderFavList(wrap,favourites,blockedIds=new Set()){
  if(!favourites.length){ wrap.innerHTML=`<div class="bbn-empty"><i class="bi bi-star"></i><p>${t('favourites.empty_state.text')}</p></div>`; return; }
  const unreadIds=await fetchUnreadIds();
  wrap.innerHTML=favourites.map(f=>favItemHtml(f,true,unreadIds,blockedIds)).join('');
}

async function renderSearchResults(wrap,q,rawQuery,blockedIds=new Set()){
  const favIds=new Set((cachedFavourites||[]).map(f=>f.userId));
  const matchedFavs=(cachedFavourites||[]).filter(f=>matchesFav(f,q));
  wrap.innerHTML=loadingHtml(t('favourites.searching.text'));

  let globalUsers=[];
  try{
    const params={};
    if(q.text) params.nickname=q.text;
    if(q.ageMin!=null) params.ageMin=q.ageMin;
    if(q.ageMax!=null) params.ageMax=q.ageMax;
    if(q.sex!=null) params.sex=q.sex;
    if(q.online!=null) params.online=q.online;
    if(q.accountType) params.accountType=q.accountType;

    const { users=[] }=await Api.searchUsers(params);
    globalUsers=users.filter(u=>!favIds.has(u.userId));
  }catch(err){ wrap.innerHTML=`<div class="alert alert-danger mt-3">${escHtml(err.message)}</div>`; return; }

  if(!matchedFavs.length && !globalUsers.length){ wrap.innerHTML=`<div class="bbn-empty"><i class="bi bi-search"></i><p>${t('favourites.no_results.text', { query: escHtml(rawQuery) })}</p></div>`; return; }

  const unreadIds=await fetchUnreadIds();
  wrap.innerHTML=
    sectionHtml(t('favourites.section_favourites.heading'), matchedFavs, true, unreadIds, blockedIds)+
    sectionHtml(t('favourites.section_others.heading'), globalUsers, false, unreadIds, blockedIds);
}

// ── Event bindings ──────────────────────────────────────────

function bindListEvents(wrap){
  wrap.querySelectorAll('.fav-meet-btn').forEach(btn=>btn.addEventListener('click',()=>{
    const r=toggleMeet(btn.dataset.userid,btn.dataset.nickname);
    if(r.limitReached){
      // Nothing changed, so no re-render: show a short notice instead.
      const note=document.createElement('div');
      note.className='alert alert-warning small py-2 mb-2';
      note.textContent=t('favourites.limit.notice',{max:getMaxTargets()});
      wrap.prepend(note); setTimeout(()=>note.remove(),4000);
      return;
    }
    renderFavourites();
  }));
  wrap.querySelectorAll('.fav-remove-btn').forEach(btn=>btn.addEventListener('click',async()=>{
    removeMeet(btn.dataset.userid);
    try{ await Api.removeFavourite(btn.dataset.userid); cachedFavourites=null; cachedBlockedIds=null; await renderFavourites(true); } 
    catch(err){ alert(t('favourites.action_failed.error',{message:err.message})); }
  }));
  wrap.querySelectorAll('.fav-add-btn').forEach(btn=>btn.addEventListener('click',async()=>{
    try{ await Api.addFavourite(btn.dataset.userid); cachedFavourites=null; cachedBlockedIds=null; await renderFavourites(); } 
    catch(err){ alert(t('favourites.action_failed.error',{message:err.message})); }
  }));
}

// ── Unread messages ─────────────────────────────────────────

async function fetchUnreadIds(){
  try{
    const { conversations=[] }=await Api.getConversations();
    return new Set(conversations.filter(c=>c.hasUnread||c.unread).map(c=>c.userId));
  }catch{ return new Set(); }
}

// ── Search bar wiring ───────────────────────────────────────

export function initSearchBar(){
  const wrap=document.getElementById('favSearchWrap');
  const input=document.getElementById('favSearch');
  const clear=document.getElementById('favSearchClear');
  if(!wrap||!input||!clear) return;

  const sex=Auth?.getSex?.();
  if(sex==='m') wrap.classList.add('bbn-search--male');
  else if(sex==='f') wrap.classList.add('bbn-search--female');

  wrap.style.display='';

  input.addEventListener('input',()=>{
    clear.style.display=input.value?'':'none';
    clearTimeout(searchDebounce);
    searchDebounce=setTimeout(()=>renderFavourites(),350);
  });

  clear.addEventListener('click',()=>{
    input.value=''; clear.style.display='none'; renderFavourites();
  });
}