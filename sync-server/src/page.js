"use strict";
const $=id=>document.getElementById(id);
const NAMES={sponsor:"Sponsor",selfpromo:"Eigenwerbung",interaction:"Abo-Aufrufe",intro:"Intro",outro:"Abspann",preview:"Vorschau",hook:"Aufhänger",filler:"Füller",music_offtopic:"Nicht-Musik"};
let key=localStorage.getItem("session")||"",timer,only="";localStorage.removeItem("key");
// Nur textContent: Titel stammen aus dem Netz
const el=(tag,text,cls)=>{const e=document.createElement(tag);if(text!=null)e.textContent=text;if(cls)e.className=cls;return e};
const dur=s=>{s=Math.round(s);const h=Math.floor(s/3600),m=Math.floor(s/60)%60;return h?`${h} h ${m} min`:m?`${m} min ${s%60} s`:`${s} s`};
const clock=s=>{s=Math.floor(s);const h=Math.floor(s/3600),p=n=>String(n).padStart(2,"0");return(h?h+":"+p(Math.floor(s/60)%60):Math.floor(s/60))+":"+p(s%60)};
const size=b=>{const u=["KB","MB","GB","TB"];let i=0;b/=1e3;while(b>=1e3&&i<3){b/=1e3;i++}return b.toLocaleString("de",{maximumFractionDigits:b<100?1:0})+" "+u[i]};
const date=t=>new Date(t*1e3).toLocaleString("de",{day:"2-digit",month:"2-digit",hour:"2-digit",minute:"2-digit"});
const ago=t=>{const m=Math.round((Date.now()/1e3-t)/60);return m<1?"gerade eben":m<60?`vor ${m} Min.`:m<1440?`vor ${Math.round(m/60)} Std.`:`vor ${Math.round(m/1440)} Tag(en)`};
const link=(title,url)=>{if(!/^https?:\/\//.test(url||""))return el("span",title||"Ohne Titel");const a=el("a",title||url);a.href=url;a.target="_blank";a.rel="noreferrer noopener";return a};
const list=(id,items,make,empty)=>$(id).replaceChildren(...(items.length?items.map(make):[el("li",empty,"muted")]));
const api=(path,method="GET",body)=>fetch(path,{method,body,headers:{Authorization:"Bearer "+key}});
function show(on){$("app").hidden=!on;$("login").hidden=on;if(!on)$("key").focus()}
// Kennungen sind zufällig, andere Zeichen als diese kommen darin nicht vor
const filter=id=>{only=only===id?"":id;load()};
function draw(o){
  const chosen=o.devices.find(d=>d.id===only);$("filter").hidden=!chosen;if(chosen)$("filter").firstElementChild.textContent=`Statistik nur von „${chosen.name||"Gerät"}“`;
  const tile=(k,v,h,c,saved)=>{const d=el("div",null,"card "+(c||""));d.append(el("div",k,"k"),el("div",v,"v"),el("small",h));if(saved)d.append(el("div",saved,"saved"));return d};
  $("tiles").replaceChildren(
    tile("Gesparte Zeit",dur(o.saved),`${dur(o.removed)} geschnitten, ${dur(o.skipped)} übersprungen, ${dur(o.marked)} markiert`,"hero"),
    tile("Geladen",o.downloads.toLocaleString("de"),size(o.bytes),"",o.removed&&dur(o.removed)+" geschnitten"),
    tile("Gestreamt",o.streams.toLocaleString("de"),`${dur(o.watched)} geschaut, ~${size(o.stream_bytes)}`,"",o.skipped&&dur(o.skipped)+" übersprungen"),
    tile("Abos",o.subs.toLocaleString("de"),`${o.seen.toLocaleString("de")} Videos gesehen, ${o.later} gemerkt${chosen?" (alle Geräte)":""}`));
  const max=Math.max(1,...o.days),day=i=>new Date((o.today-(29-i)*86400)*1e3).toLocaleDateString("de",{timeZone:"UTC",day:"2-digit",month:"2-digit"});
  $("from").textContent=day(0);
  $("days").replaceChildren(...o.days.map((n,i)=>{const d=el("div"),b=el("i"),t=`${day(i)}: ${n} ${n===1?"Video":"Videos"}`;b.style.height=n/max*100+"%";d.append(b);d.title=t;d.setAttribute("role","img");d.setAttribute("aria-label",t);d.onpointerenter=()=>$("tip").textContent=t;d.onpointerleave=()=>$("tip").textContent="";return d}));
  const top=Math.max(1,...o.categories.map(c=>c[1]));
  $("cats").replaceChildren(...(o.categories.length?o.categories.map(([c,s])=>{const r=el("div",null,"cat"),w=el("div"),b=el("i");b.style.width=s/top*100+"%";w.append(b);r.append(el("span",NAMES[c]||c),w,el("span",dur(s),"muted"));return r}):[el("p","Noch nichts übersprungen oder geschnitten.","muted")]));
  list("devices",o.devices,d=>{const l=el("li"),a=el("div",d.name||"Gerät");if(d.app)a.append(el("div",d.app,"muted"));
    const lines=[[d.downloads&&`${d.downloads.toLocaleString("de")} geladen`,d.bytes&&size(d.bytes),d.streams&&`${d.streams.toLocaleString("de")} gestreamt`,d.watched&&dur(d.watched)+" geschaut",d.stream_bytes&&"~"+size(d.stream_bytes)],[d.removed&&dur(d.removed)+" geschnitten",d.skipped&&dur(d.skipped)+" übersprungen",d.marked&&dur(d.marked)+" markiert"]].map(l=>l.filter(Boolean).join(" · "));
    if(lines[0])a.append(el("div",lines[0],"muted"));if(lines[1])a.append(el("div",lines[1],"saved"));
    if(lines[0]&&/^[\w.-]+$/.test(d.id)){const b=el("button",d.id===only?"Alle":"Nur dieses");b.title="Statistik filtern";b.setAttribute("aria-pressed",d.id===only);b.onclick=()=>filter(d.id);a.append(b)}
    if(!d.gone&&/^[\w.-]+$/.test(d.id)){const b=el("button","Entfernen");b.onclick=async()=>{
      if(!confirm(`„${d.name||"Gerät"}“ aus der Liste entfernen?\n\nSeine Statistik bleibt unter „Gelöschte Geräte“ erhalten. Kann das Gerät noch abgleichen, taucht es wieder auf: Sperr dann zuerst seinen Schlüssel unter „App koppeln“.`))return;
      if(only===d.id)only="";const r=await api("/api/devices?id="+d.id,"DELETE");if(r.status===401)return signedOut();load()};a.append(b)}l.append(a,el("span",d.gone?"":ago(d.seen),"muted"));return l},"Noch hat sich kein Gerät gemeldet.");
  list("started",o.started,v=>{const l=el("li"),a=el("div"),p=el("div",null,"prog"),b=el("i");b.style.width=Math.min(100,v.pos/(v.dur||1)*100)+"%";p.append(b);a.append(link(v.title,v.url),p);l.append(a,el("span",`${clock(v.pos)} von ${clock(v.dur)}`,"muted"));return l},"Nichts angefangen.");
  list("recent",o.recent,v=>{const l=el("li"),a=el("div");const st=v.what==="Gestreamt",cats=Object.entries(v.cats).sort((a,b)=>b[1]-a[1]).map(([c,s])=>`${NAMES[c]||c} ${dur(s)}`);
    a.append(link(v.title,v.url),el("div",[v.what,v.device,v.duration&&(st?`${clock(Math.min(v.watched,v.duration))} von ${clock(v.duration)} geschaut`:`Laufzeit ${clock(v.duration)}`),v.bytes&&(st?"~":"")+size(v.bytes)].filter(Boolean).join(" · "),"muted"));
    const saved=[v.removed&&`${dur(v.removed)} ${st?"übersprungen":"geschnitten"}${cats.length?` (${cats.join(", ")})`:""}`,v.marked&&`${dur(v.marked)} markiert`].filter(Boolean).join(" · ");if(saved)a.append(el("div",saved,"saved"));l.append(a,el("span",date(v.at),"muted"));return l},"Noch keine Videos.");
  $("state").textContent=`Server ${o.version} · Datenbank ${size(o.db_bytes)}`;
}
function signedOut(){key="";localStorage.removeItem("session");clearTimeout(timer);hidePair();show(false)}
async function load(){
  clearTimeout(timer);
  if(!key)return show(false);
  try{
    const r=await api("/api/overview?tz="+-new Date().getTimezoneOffset()+(only&&"&device="+only));
    if(r.status===401)return signedOut();
    if(!r.ok)throw 0;
    draw(await r.json());show(true);
  }catch{show(true);$("state").textContent="Server nicht erreichbar, neuer Versuch folgt"}
  timer=setTimeout(load,60000);
}
$("login").onsubmit=async e=>{
  e.preventDefault();$("err").textContent="";
  const body=JSON.stringify({password:$("key").value,remember:$("remember").checked});$("key").value="";
  try{
    const r=await fetch("/api/login",{method:"POST",headers:{"Content-Type":"application/json"},body}),o=await r.json();
    if(!r.ok){$("err").textContent=o.error;return}
    key=o.token;localStorage.setItem("session",key);load();
  }catch{$("err").textContent="Server nicht erreichbar"}
};
$("nofilter").onclick=()=>filter(only);
$("logoutall").onclick=()=>{api("/api/logout?all","POST").catch(()=>{});signedOut()};
$("logout").onclick=()=>{api("/api/logout","POST").catch(()=>{});signedOut()};
// ":8080" = gleicher Rechner, Sync-Port; sonst die öffentliche Adresse
function hidePair(){$("pairbox").hidden=true;$("link").value=$("plain").value="";$("qr").hidden=true;$("qr").querySelector("canvas").width=0}
function drawKeys(keys){list("keys",keys,k=>{const l=el("li"),a=el("div",k.name),b=el("button","Sperren");a.append(el("div",[k.limited?"eingeschränkt":"voller Zugriff",k.seen?"zuletzt "+ago(k.seen):"noch nie benutzt"].join(" · "),"muted"));b.onclick=async()=>{if(!confirm(`„${k.name}“ sperren? Das Gerät kann dann nicht mehr abgleichen.`))return;const r=await api("/api/keys?id="+k.id,"DELETE");if(r.status===401)return signedOut();if(r.ok)drawKeys(await r.json())};l.append(a,b);return l},"Noch keine, alle Geräte benutzen den Hauptschlüssel.")}
$("newkey").onsubmit=async e=>{
  e.preventDefault();const r=await api("/api/keys","POST",JSON.stringify({name:$("keyname").value,limited:$("limited").checked}));
  if(r.status===401)return signedOut();const o=await r.json();if(o.error){$("renewed").textContent=o.error;return}
  const name=$("keyname").value;$("keyname").value="";$("limited").checked=false;drawKey({...o,fixed:$("renewbox").hidden});drawKeys(o.keys);$("shown").textContent=`Schlüssel für „${name}“, jetzt kopieren oder einlesen:`;$("link").select();
};
function drawKey(o){$("shown").textContent="Hauptschlüssel";$("plain").value=o.key;$("link").value=(o.url[0]===":"?"http://"+location.hostname+o.url:o.url)+"/#key="+encodeURIComponent(o.key);$("renewbox").hidden=o.fixed;$("pairbox").hidden=false;drawQr($("link").value)}
async function drawQr(text){
  $("qr").hidden=true;const r=await api("/api/qr","POST",text);if(!r.ok||$("link").value!==text)return;
  // Schwarz auf Weiß mit vier Feldern Rand, auch im dunklen Design, sonst lesen es Kameras nicht
  const rows=await r.json(),c=$("qr").querySelector("canvas"),n=c.width=c.height=(rows.length+8)*4,x=c.getContext("2d");x.fillStyle="#fff";x.fillRect(0,0,n,n);x.fillStyle="#000";
  rows.forEach((row,j)=>[...row].forEach((m,i)=>m==="1"&&x.fillRect((i+4)*4,(j+4)*4,4,4)));$("qr").hidden=false}
$("pair").onclick=async()=>{
  $("renewed").textContent="";
  if(!$("pairbox").hidden){hidePair();return}
  const r=await api("/api/key");if(r.status===401)return signedOut();if(r.ok)drawKey(await r.json());
  const k=await api("/api/keys");if(k.ok)drawKeys(await k.json());
};
$("renew").onclick=async()=>{
  if(!confirm("Alle Geräte mit dem Hauptschlüssel müssen danach neu gekoppelt werden. Neuen Schlüssel erzeugen?"))return;
  const r=await api("/api/key","POST");if(r.status===401)return signedOut();
  if(r.ok)drawKey(await r.json());$("renewed").textContent=r.ok?"Neuer Schlüssel gilt ab sofort.":"Hat nicht geklappt.";
};
// Ohne HTTPS gibt es navigator.clipboard nicht
$("copy").onclick=()=>{$("link").select();$("copy").textContent=document.execCommand("copy")?"Kopiert":"Bitte von Hand kopieren";setTimeout(()=>$("copy").textContent="Kopieren",2e3)};
$("export").onclick=async()=>{const r=await api("/api/export");if(!r.ok)return;const a=el("a");a.href=URL.createObjectURL(await r.blob());a.download="hyperbolic-sync.json";a.click();setTimeout(()=>URL.revokeObjectURL(a.href),1e4)};
document.addEventListener("visibilitychange",()=>{if(!document.hidden&&key)load()});
load();
