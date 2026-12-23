'use strict';
const $ = id => document.getElementById(id), video = $('video');
const NAMES = { sponsor: 'Werbung', selfpromo: 'Eigenwerbung', interaction: 'Abo-Aufruf', intro: 'Intro', outro: 'Abspann', preview: 'Vorschau', music_offtopic: 'Ohne Musik', filler: 'Füller' };
let player, current = null, opening = 0, sent = 0, toastTimer;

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

async function lists() {
  const l = await api('lists');
  show(true);
  for (const name of ['started', 'later']) {
    $(name).replaceChildren(...l[name].map(v => {
      const li = document.createElement('li'), b = document.createElement('button');
      b.type = 'button'; b.textContent = v.title || v.url; b.onclick = () => open(v.url);
      if (v.dur > 0) { const p = document.createElement('progress'); p.max = v.dur; p.value = v.pos; b.append(p); }
      li.append(b); return li;
    }));
    if (!l[name].length) { const li = document.createElement('li'); li.className = 'muted'; li.textContent = l.sync ? 'Nichts da' : 'Ohne Sync-Server leer'; $(name).append(li); }
  }
  if (l.error) $('err').textContent = 'Abgleich: ' + l.error;
}

async function open(url) {
  const turn = ++opening;
  save(); current = null; video.pause();
  $('err').textContent = 'Video wird geöffnet …';
  try {
    const v = await api('open', { url });
    if (turn !== opening) return;
    if (!player) {
      player = new shaka.Player();
      await player.attach(video);
      player.configure({
        streaming: { bufferingGoal: 120, bufferBehind: 120, rebufferingGoal: 1 },
        // Auf schwachen Rechnern lieber den Codec, den die Hardware kann
        preferredDecodingAttributes: ['smooth', 'powerEfficient'],
        abr: { defaultBandwidthEstimate: 2e7 },
      });
      player.addEventListener('error', e => $('err').textContent = 'Wiedergabe: Fehler ' + e.detail.code);
      player.addEventListener('adaptation', info); player.addEventListener('variantchanged', info);
    }
    $('player').hidden = false; $('title').textContent = v.title; document.title = v.title;
    await player.load('v/' + v.id + '/manifest.mpd', v.position || null);
    if (turn !== opening) return;
    current = v; sent = v.position; qualities();
    video.playbackRate = Number($('speed').value);
    $('err').textContent = ''; $('url').value = '';
    if (v.position) toast('Weiter bei ' + clock(v.position));
    video.play().catch(() => {});
    scrollTo({ top: 0, behavior: 'smooth' });
  } catch (e) {
    if (turn === opening) $('err').textContent = e.code ? 'Wiedergabe: Fehler ' + e.code : e.message;
  }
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

function info() {
  const t = player.getVariantTracks().find(t => t.active);
  if (t) $('info').textContent = t.height + 'p · ' + (t.videoCodec.startsWith('av01') ? 'AV1' : 'H.264');
}

function save() {
  if (!current || Math.abs(video.currentTime - sent) < 2) return;
  sent = video.currentTime;
  api('progress', { id: current.id, pos: sent }).catch(() => {});
}

video.addEventListener('timeupdate', () => {
  if (!current || video.seeking) return;
  const t = video.currentTime, s = current.segments.find(([from, to]) => t >= from && t < to - 0.3);
  if (s && !video.paused) { video.currentTime = Math.min(s[1], video.duration); toast('Übersprungen: ' + (NAMES[s[2]] || s[2])); }
  if (Math.abs(t - sent) >= 15) save();
});
video.addEventListener('pause', save);
video.addEventListener('ended', () => { save(); setTimeout(() => lists().catch(() => {}), 1000); });
addEventListener('pagehide', save);

addEventListener('keydown', e => {
  if (!current || e.ctrlKey || e.altKey || e.metaKey || e.target.closest('input,select,button')) return;
  const jump = { ArrowLeft: -5, ArrowRight: 5, j: -10, l: 10 }[e.key];
  if (jump) video.currentTime = Math.max(0, Math.min(video.duration, video.currentTime + jump));
  else if (e.key === ' ' || e.key === 'k') video.paused ? video.play() : video.pause();
  else if (e.key === 'f') document.fullscreenElement ? document.exitFullscreen() : $('box').requestFullscreen();
  else if (e.key === 'm') video.muted = !video.muted;
  else return;
  e.preventDefault(); e.stopPropagation();
}, true);

$('open').onsubmit = e => { e.preventDefault(); open($('url').value); };
$('quality').onchange = () => { localStorage.quality = $('quality').value; choose(); };
$('speed').onchange = () => video.playbackRate = Number($('speed').value);
$('logout').onclick = async () => { save(); current = null; await api('logout', {}).catch(() => {}); if (player) await player.unload(); $('player').hidden = true; show(false); };
$('login').onsubmit = async e => {
  e.preventDefault(); $('loginerr').textContent = '';
  try { await api('login', { password: $('password').value }); $('password').value = ''; await lists(); } catch (x) { $('loginerr').textContent = x.message; }
};
lists().catch(e => { if ($('login').hidden) { show(true); $('err').textContent = e.message; } });
setInterval(() => { if (!$('app').hidden && !document.hidden) lists().catch(() => {}); }, 60000);
