"use strict";
const $=id=>document.getElementById(id);
function read(){
  if(!/^#key=.+/.test(location.hash))return;
  $("link").value=location.href;$("has").hidden=false;$("none").hidden=true;
  // Schlüssel nicht in Adresszeile und Verlauf stehen lassen
  history.replaceState(null,"",location.pathname);
}
// Ohne HTTPS gibt es navigator.clipboard nicht
$("copy").onclick=()=>{$("link").select();$("copy").textContent=document.execCommand("copy")?"Kopiert":"Bitte von Hand kopieren";setTimeout(()=>$("copy").textContent="Kopieren",2e3)};
addEventListener("hashchange",read);read();
