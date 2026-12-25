'use strict';
const $ = id => document.getElementById(id), video = $('video');
const NAMES = { sponsor: 'Werbung', selfpromo: 'Eigenwerbung', interaction: 'Abo-Aufruf', intro: 'Intro', outro: 'Abspann', preview: 'Vorschau', music_offtopic: 'Ohne Musik', filler: 'Füller', hook: 'Aufhänger' };
let player, current = null, opening = 0, sent = 0, toastTimer, played = 0, lastTime = 0, skipped = new Set(), queue = [], upnext, skip = new Set();

const clock = s => { s = Math.floor(s); const h = Math.floor(s / 3600), p = n => String(n).padStart(2, '0'); return (h ? h + ':' + p(Math.floor(s / 60) % 60) : Math.floor(s / 60)) + ':' + p(s % 60); };

async function api(path, body) {
  const r = await fetch('api/' + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), keepalive: true });
  const j = await r.json().catch(() => ({}));
  if (r.status === 401 && path !== 'login') show(false);
  if (!r.ok) throw new Error(j.error || 'Fehler ' + r.status);
  return j;
}

function show(signedIn) {
  $('login').hidden = signedIn; $('app').hidden = !signedIn;
  if (!signedIn) { video.pause(); $('password').focus(); }
}

function toast(text) {
  $('toast').textContent = text; $('toast').hidden = false;
  clearTimeout(toastTimer); toastTimer = setTimeout(() => $('toast').hidden = true, 2500);
}

let data = { new: [], started: [], later: [], subs: [] }, tab = 'new', reloadTimer, lastLists;

function el(name, props, ...children) { const e = Object.assign(document.createElement(name), props); e.append(...children); return e; }

const ago = d => { const h = (Date.now() - new Date(d)) / 36e5; return h < 1 ? 'gerade eben' : h < 24 ? 'vor ' + Math.floor(h) + ' Std.' : h < 48 ? 'gestern' : h < 720 ? 'vor ' + Math.floor(h / 24) + ' Tagen' : new Date(d).toLocaleDateString('de'); };

async function lists() {
  const l = await api('lists');
  show(true);
  clearTimeout(reloadTimer);
  if (l.loading) reloadTimer = setTimeout(() => lists().catch(() => {}), 3000);
  const same = JSON.stringify(l); if (same === lastLists) return; lastLists = same;
  data = { ...l, found: data.found || [] };
  $('version').textContent = 'Hyperbolic Player ' + l.version;
  if (!localStorage.skip) { skip = new Set(l.skip); sponsorblock(); }
  const chosen = $('channel').value;
  $('channel').replaceChildren(new Option('Alle Kanäle', ''), ...l.subs.map(s => new Option(s.name, s.id)));
  $('channel').value = l.subs.some(s => s.id === chosen) ? chosen : '';
  draw();
}

async function mark(v, what, on) {
  try { await api('mark', { id: v.id, title: v.title || '', channel: v.channel || '', what, on }); await lists(); } catch (e) { $('err').textContent = e.message; }
}

// Vorladen: einmal je Video, Fehler zeigt erst das Öffnen
const prepared = new Set();
function prepare(v) {
  if (!v || prepared.has(v.id) || current && current.id === v.id) return;
  prepared.add(v.id); setTimeout(() => prepared.delete(v.id), 36e5);
  api('prepare', { url: v.url || v.id }).catch(() => {});
}
function hover(b, what) {
  let t; b.addEventListener('pointerenter', () => t = setTimeout(() => prepare(what()), 300)); b.addEventListener('pointerleave', () => clearTimeout(t));
}

function card(v) {
  const isLater = data.later.some(l => l.id === v.id);
  const img = el('img', { src: 't/' + v.id, alt: '', loading: 'lazy' });
  const play = el('button', { type: 'button', onclick: () => { queue = tab === 'found' ? [] : shown(); open(v.url || v.id); } }, img);
  hover(play, () => v);
  const pos = data.started.find(s => s.id === v.id);
  if (pos && pos.dur > 0) play.append(el('progress', { max: pos.dur, value: pos.pos }));
  play.append(el('b', { textContent: v.title || v.id }));
  const sub = v.published ? v.channel + ' · ' + ago(v.published) : pos && tab === 'started' ? clock(pos.pos) + ' von ' + clock(pos.dur) : [v.channel, v.live ? 'Live' : v.duration && clock(v.duration)].filter(Boolean).join(' · ');
  const channel = v.channel_id ? el('button', { type: 'button', className: 'muted', textContent: sub, title: 'Nur ' + v.channel, onclick: () => { $('channel').value = v.channel_id; draw(); } }) : el('span', { className: 'muted', textContent: sub });
  const act = (sign, label, on, what) => { const b = el('button', { type: 'button', className: 'do', textContent: sign, title: label, onclick: () => mark(v, what, !on) }); b.setAttribute('aria-label', label); b.setAttribute('aria-pressed', on); return b; };
  return el('article', { className: v.watched ? 'v seen' : 'v' }, play, el('footer', {}, channel,
    act('+', isLater ? 'Aus „Später ansehen“ entfernen' : 'Später ansehen', isLater, 'later'),
    act('✓', v.watched ? 'Als ungesehen markieren' : 'Als gesehen markieren', !!v.watched, 'watched')));
}

const followed = id => data.subs.some(s => s.id === id);

function follow() {
  const b = $('follow'); b.hidden = !current || !current.channel_id || !data.sync;
  if (!b.hidden) { const on = followed(current.channel_id); b.textContent = on ? '✓ ' + current.channel : current.channel + ' abonnieren'; b.disabled = on; }
}

async function subscribe(body) {
  $('err').textContent = 'Kanal wird gesucht …';
  try { const r = await api('subscribe', body); $('err').textContent = ''; await lists(); return r; } catch (e) { $('err').textContent = e.message; }
}

// Treffer der Kanalsuche unter dem Eingabefeld
let channels = [];
const count = new Intl.NumberFormat('de', { notation: 'compact', maximumSignificantDigits: 3 });
function drawChannels() {
  $('channels').hidden = $('add').hidden;
  $('channels').replaceChildren(...channels.map(c => {
    const on = followed(c.id), about = [c.handle, c.followers != null && count.format(c.followers) + ' Abonnenten'].filter(Boolean).join(' · ');
    const b = el('button', { type: 'button', textContent: on ? '✓ abonniert' : 'Abonnieren', disabled: on, onclick: () => { b.disabled = true; subscribe({ channel: c.id, name: c.name }).then(drawChannels); } });
    b.setAttribute('aria-label', c.name + (on ? ' ist abonniert' : ' abonnieren'));
    return el('div', { className: 'card' }, el('div', {}, el('b', { textContent: c.name + (c.verified ? ' ✓' : ''), title: c.verified ? 'Von YouTube bestätigt' : '' }), el('span', { className: 'muted', textContent: about })), b);
  }));
}

async function searchChannels(q) {
  $('err').textContent = 'Kanäle werden gesucht …';
  try {
    channels = (await api('channels', { q })).found; drawChannels();
    $('err').textContent = channels.length ? '' : 'Kein Kanal gefunden.';
  } catch (e) { $('err').textContent = e.message; }
}

function shown() {
  const c = $('channel').value;
  return (data[tab] || []).filter(v => tab !== 'new' || (!c || v.channel_id === c) && (!v.watched || $('seen').checked));
}

async function search(q) {
  $('err').textContent = 'Suche läuft …';
  try {
    data.found = (await api('search', { q })).found; tab = 'found'; draw();
    $('err').textContent = data.found.length ? '' : 'Nichts gefunden.';
    $('bar').scrollIntoView({ behavior: 'smooth' });
  } catch (e) { $('err').textContent = e.message; }
}

// Das nächste ungesehene aus der Liste, aus der das Video kam, sonst aus „Später ansehen“
function nextVideo() {
  if (!current) return;
  const at = queue.findIndex(v => v.id === current.id);
  const rest = at >= 0 ? queue.slice(at + 1) : [];
  return [...rest, ...data.later].find(v => v.id !== current.id && !v.watched);
}

function goNext() {
  cancelNext();
  const v = nextVideo();
  if (v) open(v.url || v.id); else toast('Kein weiteres Video in der Liste');
}

function cancelNext() { clearInterval(upnext); $('upnext').hidden = true; }

function countdown() {
  const v = $('auto').checked && nextVideo();
  if (!v) return;
  let left = 6;
  const tick = () => { if (!left--) return goNext(); $('upnext').firstElementChild.textContent = 'In ' + (left + 1) + ' s: ' + (v.title || v.id); };
  cancelNext(); $('upnext').hidden = false; tick(); upnext = setInterval(tick, 1000);
}

function sponsorblock() {
  $('sbon').checked = localStorage.sb !== 'off';
  $('cats').replaceChildren(...Object.entries(NAMES).map(([k, name]) => {
    const c = el('input', { type: 'checkbox', checked: skip.has(k), disabled: !$('sbon').checked, onchange: () => { c.checked ? skip.add(k) : skip.delete(k); localStorage.skip = [...skip].join() || 'none'; line(); } });
    return el('label', {}, c, ' ' + name);
  }));
  line();
}

const skips = category => localStorage.sb !== 'off' && skip.has(category);

// Leiste unter dem Video: Kapitel und SponsorBlock-Bereiche
function line() {
  const l = $('line'); l.hidden = !current || current.live;
  if (l.hidden) return;
  const pc = s => s / current.duration * 100 + '%', part = (cls, from, to, title) => { const i = el('i', { className: cls, title }); i.style.left = pc(from); if (to) i.style.width = pc(to - from); return i; };
  l.replaceChildren(...current.chapters.map(([s, t], n) => part('ch', s, (current.chapters[n + 1] || [current.duration])[0], clock(s) + ' ' + t)),
    ...current.segments.map(([a, b, c]) => part(skips(c) ? 'sb on' : 'sb', a, b, (NAMES[c] || c) + ', ' + Math.round(b - a) + ' s')), part('pos', video.currentTime));
}

function chapters() {
  $('chapter').hidden = !current.chapters.length;
  $('chapter').replaceChildren(...current.chapters.map(([s, t]) => new Option(clock(s) + '  ' + t, s)));
}

function where() {
  if (!current || current.live) return;
  const p = $('line').querySelector('.pos'); if (p) p.style.left = video.currentTime / current.duration * 100 + '%';
  const i = current.chapters.findLastIndex(([s]) => s <= video.currentTime + 0.2);
  if (i >= 0 && document.activeElement !== $('chapter')) $('chapter').selectedIndex = i;
}

function mediaKeys(v) {
  if (!('mediaSession' in navigator)) return;
  const m = navigator.mediaSession;
  m.metadata = new MediaMetadata({ title: v.title, artist: v.channel, artwork: [{ src: 't/' + v.id, type: 'image/jpeg' }] });
  const jump = d => () => video.currentTime = Math.max(0, video.currentTime + d);
  for (const [k, f] of Object.entries({ nexttrack: goNext, seekbackward: jump(-10), seekforward: jump(10), previoustrack: () => video.currentTime = 0 })) try { m.setActionHandler(k, f); } catch {}
}

function draw() {
  document.querySelectorAll('[data-tab]').forEach(b => b.setAttribute('aria-pressed', b.dataset.tab === tab));
  const isNew = tab === 'new', c = $('channel').value;
  $('channel').hidden = $('seenbox').hidden = !isNew; $('addsub').hidden = !isNew || !data.sync; $('unfollow').hidden = !isNew || !c;
  if (!isNew) $('add').hidden = true;
  drawChannels();
  follow();
  document.querySelector('[data-tab=found]').hidden = !data.found.length;
  const items = shown();
  $('grid').replaceChildren(...items.map(card));
  $('note').textContent = [
    !data.sync ? 'Abos und Listen gibt es nur mit Sync-Server (SYNC_URL und SYNC_KEY).' : isNew && data.loading ? 'Kanäle werden geladen …' : !items.length ? 'Nichts da.' : '',
    isNew && data.unreachable ? 'Gerade nicht erreichbar: ' + data.unreachable + (data.unreachable === 1 ? ' Kanal' : ' Kanäle') + '. Ein neuer Versuch folgt.' : '',
    isNew && data.unknown ? data.unknown + ' Abos ohne YouTube-Kanal-ID fehlen hier.' : '',
    data.error ? 'Abgleich: ' + data.error : '',
  ].filter(Boolean).join(' ');
}

async function open(url) {
  const turn = ++opening; cancelNext();
  save(); current = null; video.pause();
  $('err').textContent = 'Video wird geöffnet …';
  try {
    const v = await api('open', { url });
    if (turn !== opening) return;
    if (!player) {
      player = new shaka.Player();
      await player.attach(video);
      player.configure({
        streaming: { rebufferingGoal: 1 },
        // Auf schwachen Rechnern lieber den Codec, den die Hardware kann
        preferredDecodingAttributes: ['smooth', 'powerEfficient'],
        abr: { defaultBandwidthEstimate: 2e7 },
      });
      buffer();
      player.addEventListener('error', e => $('err').textContent = 'Wiedergabe: Fehler ' + e.detail.code);
      player.addEventListener('adaptation', info); player.addEventListener('variantchanged', info);
    }
    $('player').hidden = false; $('title').textContent = v.title; document.title = v.title;
    await player.load('v/' + v.id + (v.live ? '/live.m3u8' : '/manifest.mpd'), v.position || null);
    if (turn !== opening) return;
    current = v; sent = lastTime = v.position; played = 0; skipped.clear(); qualities(); captions(); follow(); chapters(); line(); mediaKeys(v);
    video.playbackRate = Number($('speed').value);
    $('err').textContent = ''; $('url').value = '';
    if (v.position) toast('Weiter bei ' + clock(v.position));
    video.play().catch(() => {});
    scrollTo({ top: 0, behavior: 'smooth' });
  } catch (e) {
    if (turn === opening) $('err').textContent = e.code ? 'Wiedergabe: Fehler ' + e.code : e.message;
  }
}

function captions() {
  video.querySelectorAll('track').forEach(t => t.remove());
  $('subbox').hidden = !current.subtitles.length;
  $('subtitles').replaceChildren(new Option('Aus', ''), ...current.subtitles.map(s => new Option(s.name, s.lang)));
  // Die zuletzt gewählte Sprache, auch wenn sie diesmal nur automatisch oder nur richtig vorliegt
  const base = l => l.replace(/^auto-/, '').replace(/-orig$/, ''), want = localStorage.subtitles;
  const s = want && (current.subtitles.find(s => s.lang === want) || current.subtitles.find(s => base(s.lang) === base(want)));
  $('subtitles').value = s ? s.lang : '';
  caption();
}

function caption() {
  video.querySelectorAll('track').forEach(t => t.remove());
  const s = current && current.subtitles.find(s => s.lang === $('subtitles').value);
  if (!s) return;
  const t = el('track', { kind: 'subtitles', label: s.name, srclang: s.lang.replace('auto-', '').slice(0, 2), src: 'v/' + current.id + '/sub/' + encodeURIComponent(s.lang) });
  t.onerror = () => toast('Untertitel lassen sich gerade nicht laden');
  video.append(t); t.track.mode = 'showing';
}

function qualities() {
  const heights = [...new Set(player.getVariantTracks().map(t => t.height))].sort((a, b) => b - a);
  $('quality').replaceChildren(new Option('Automatisch', ''), ...heights.map(h => new Option(h + 'p', h)));
  $('quality').value = heights.includes(Number(localStorage.quality)) ? localStorage.quality : '';
  choose();
}

function choose() {
  const h = Number($('quality').value);
  player.configure('abr.enabled', !h);
  const t = h && player.getVariantTracks().find(t => t.height === h);
  if (t && !t.active) player.selectVariantTrack(t, true, 2);
}

// Voll wird der Speicher des Browsers trotzdem irgendwann, dann hört Shaka von selbst auf
function buffer() {
  const min = Number($('buffer').value);
  player.configure('streaming.bufferingGoal', min * 60);
  player.configure('streaming.bufferBehind', min > 5 ? 60 : 120);
}

function ahead() {
  if (!current) return;
  const b = video.buffered, t = video.currentTime;
  let end = t;
  for (let i = 0; i < b.length; i++) if (b.start(i) <= t + 0.1 && b.end(i) > t) end = b.end(i);
  $('ahead').textContent = clock(end - t) + ' vorausgeladen';
}

function info() {
  const t = player.getVariantTracks().find(t => t.active);
  if (t) $('info').textContent = t.height + 'p · ' + ((t.videoCodec || '').startsWith('av01') ? 'AV1' : 'H.264') + (current && current.live ? ' · Live' : '');
}

function save() {
  if (!current || current.live || Math.abs(video.currentTime - sent) < 2 && played < 2) return;
  sent = video.currentTime;
  const report = { id: current.id, pos: sent, played, skipped: [...skipped], sponsorblock: localStorage.sb !== 'off' && skip.size > 0 };
  played = 0; skipped.clear();
  api('progress', report).catch(() => {});
}

video.addEventListener('timeupdate', () => {
  if (!current || video.seeking) return;
  const t = video.currentTime, step = t - lastTime;
  lastTime = t;
  // Sprünge zählen nicht als geschaut, schnelleres Tempo schon
  if (step > 0 && step < 2.5) played += step;
  const i = current.segments.findIndex(([from, to, c]) => skips(c) && t >= from && t < to - 0.3), s = current.segments[i];
  if (s && !video.paused) { skipped.add(i); video.currentTime = Math.min(s[1], video.duration); toast('Übersprungen: ' + (NAMES[s[2]] || s[2])); }
  if ($('auto').checked && current.duration - t < 60) prepare(nextVideo());
  where();
  if (Math.abs(t - sent) >= 15) save();
});
video.addEventListener('pause', save);
video.addEventListener('ended', () => { save(); countdown(); setTimeout(() => lists().catch(() => {}), 1000); });
addEventListener('pagehide', save);

addEventListener('keydown', e => {
  if (!current || e.ctrlKey || e.altKey || e.metaKey || e.target.closest('input,select,button,summary')) return;
  const jump = { ArrowLeft: -5, ArrowRight: 5, j: -10, l: 10 }[e.key];
  if (jump) video.currentTime = Math.max(0, Math.min(video.duration, video.currentTime + jump));
  else if (e.key === ' ' || e.key === 'k') video.paused ? video.play() : video.pause();
  else if (e.key === 'f') document.fullscreenElement ? document.exitFullscreen() : $('box').requestFullscreen();
  else if (e.key === 'n') goNext();
  else if (e.key === 't') $('wide').click();
  else if (e.key === 'm') video.muted = !video.muted;
  else return;
  e.preventDefault(); e.stopPropagation();
}, true);

document.querySelectorAll('[data-tab]').forEach(b => b.onclick = () => { tab = b.dataset.tab; draw(); });
$('channel').onchange = $('seen').onchange = draw;
$('subtitles').onchange = () => { localStorage.subtitles = $('subtitles').value; caption(); };
$('addsub').onclick = () => { $('add').hidden = !$('add').hidden; channels = []; drawChannels(); if (!$('add').hidden) $('newsub').focus(); };
$('add').onsubmit = async e => {
  e.preventDefault(); const q = $('newsub').value.trim();
  if (!/^@\S+$|^https?:|^((www|m)\.)?(youtube\.com|youtu\.be)\/|^UC[\w-]{22}$/i.test(q)) return searchChannels(q);
  const r = await subscribe({ channel: q }); if (r) { $('newsub').value = ''; $('add').hidden = true; $('err').textContent = r.name + ' ist abonniert.'; }
};
$('follow').onclick = () => subscribe({ id: current.id });
$('unfollow').onclick = async () => {
  const s = data.subs.find(s => s.id === $('channel').value);
  if (s && confirm(s.name + ' auf allen Geräten nicht mehr abonnieren?')) { try { await api('unsubscribe', { channel: s.id }); await lists(); } catch (e) { $('err').textContent = e.message; } }
};
$('open').onsubmit = e => {
  e.preventDefault(); const q = $('url').value.trim();
  // Alles, was wie ein Link aussieht, ist einer; der Rest wird gesucht
  if (/^https?:|^(www\.|m\.)?youtu/i.test(q) || /^(?=.*[\d_-])[\w-]{11}$/.test(q)) { queue = []; open(q); } else search(q);
};
hover($('next'), nextVideo); $('next').onclick = $('now').onclick = goNext; $('stay').onclick = cancelNext;
$('auto').checked = localStorage.auto === '1'; $('auto').onchange = () => localStorage.auto = $('auto').checked ? '1' : '';
const wide = on => { document.querySelector('main').classList.toggle('wide', on); $('wide').setAttribute('aria-pressed', on); localStorage.wide = on ? '1' : ''; };
wide(localStorage.wide === '1'); $('wide').onclick = () => wide(localStorage.wide !== '1');
$('pip').hidden = !document.pictureInPictureEnabled;
$('pip').onclick = () => (document.pictureInPictureElement ? document.exitPictureInPicture() : video.requestPictureInPicture()).catch(() => {});
$('chapter').onchange = () => { video.currentTime = Number($('chapter').value); $('chapter').blur(); };
$('line').onclick = e => { const r = $('line').getBoundingClientRect(); video.currentTime = (e.clientX - r.left) / r.width * current.duration; };
$('sbon').onchange = () => { localStorage.sb = $('sbon').checked ? 'on' : 'off'; sponsorblock(); };
if (localStorage.skip) skip = new Set(localStorage.skip.split(',').filter(k => k in NAMES));
sponsorblock();
video.addEventListener('seeking', where); video.addEventListener('play', cancelNext);
$('quality').onchange = () => { localStorage.quality = $('quality').value; choose(); };
if ([...$('buffer').options].some(o => o.value === localStorage.buffer)) $('buffer').value = localStorage.buffer;
$('buffer').onchange = () => { localStorage.buffer = $('buffer').value; if (player) buffer(); };
setInterval(ahead, 1000);
$('speed').onchange = () => video.playbackRate = Number($('speed').value);
$('logoutall').onclick = () => logout(true); $('logout').onclick = () => logout(false);
async function logout(all) { save(); current = null; cancelNext(); await api('logout', { all }).catch(() => {}); if (player) await player.unload(); $('player').hidden = true; show(false); }
$('login').onsubmit = async e => {
  e.preventDefault(); $('loginerr').textContent = '';
  try { await api('login', { password: $('password').value, remember: $('remember').checked }); $('password').value = ''; await lists(); } catch (x) { $('loginerr').textContent = x.message; }
};
lists().catch(e => { if ($('login').hidden) { show(true); $('err').textContent = e.message; } });
setInterval(() => { if (!$('app').hidden && !document.hidden) lists().catch(() => {}); }, 60000);
