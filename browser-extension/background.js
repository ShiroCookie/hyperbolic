// Hyperbolic Sender – schickt Videos an die lokale Hyperbolic-App.

const API = "http://127.0.0.1:47811";

const YOUTUBE_PAGES = [
  "*://*.youtube.com/*",
  "*://youtube.com/*",
  "*://youtu.be/*",
  "*://*.youtube-nocookie.com/*",
];

const MENU_ID = "hyp-send";

// Ein einziger Eintrag – Qualität & Co. entscheidet Hyperbolic anhand seiner Einstellungen.
// Auf einem Video lädt er, auf einem Kanal abonniert er.
function createMenus() {
  browser.contextMenus.removeAll().then(() => {
    browser.contextMenus.create({
      id: MENU_ID,
      title: "An Hyperbolic senden",
      contexts: ["link", "page", "video"],
      documentUrlPatterns: YOUTUBE_PAGES,
      icons: { "16": "icons/icon-16.png", "32": "icons/icon-32.png" },
    });
  });
}

browser.runtime.onInstalled.addListener(createMenus);
browser.runtime.onStartup.addListener(createMenus);

/** Liefert eine saubere Video-URL oder null. */
function videoUrl(raw) {
  if (!raw) return null;
  let u;
  try {
    u = new URL(raw);
  } catch {
    return null;
  }
  const host = u.hostname.replace(/^www\.|^m\.|^music\./, "");
  if (host === "youtu.be" && u.pathname.length > 1) {
    return `https://www.youtube.com/watch?v=${u.pathname.slice(1)}`;
  }
  if (host === "youtube.com" || host === "youtube-nocookie.com") {
    const v = u.searchParams.get("v");
    if (u.pathname === "/watch" && v) {
      return `https://www.youtube.com/watch?v=${v}`;
    }
    const m = u.pathname.match(/^\/(shorts|live|embed)\/([\w-]{6,})/);
    if (m) return `https://www.youtube.com/watch?v=${m[2]}`;
    if (u.pathname === "/playlist" && u.searchParams.get("list")) {
      return `https://www.youtube.com/playlist?list=${u.searchParams.get("list")}`;
    }
  }
  return null;
}

/** Liefert den Link zum Kanal oder null. */
function channelUrl(raw) {
  if (!raw) return null;
  let u;
  try {
    u = new URL(raw);
  } catch {
    return null;
  }
  if (u.hostname.replace(/^www\.|^m\./, "") !== "youtube.com") return null;
  const m = u.pathname.match(/^\/(@[^/]+|(?:channel|c|user)\/[^/]+)/);
  return m ? `https://www.youtube.com/${m[1]}` : null;
}

/** Was ist hier gemeint? Der angeklickte Link hat Vorrang vor der Seite. */
function targetOf(...candidates) {
  for (const raw of candidates) {
    const video = videoUrl(raw);
    if (video) return { url: video, action: "download" };
    const channel = channelUrl(raw);
    if (channel) return { url: channel, action: "subscribe" };
  }
  return null;
}

function notify(message) {
  browser.notifications.create({
    type: "basic",
    iconUrl: browser.runtime.getURL("icons/icon-96.png"),
    title: "Hyperbolic",
    message,
  });
}

/**
 * Hyperbolic läuft nicht: per hyperbolic://-Link starten. Firefox fragt beim ersten Mal,
 * ob der Link mit Hyperbolic geöffnet werden darf ("Immer erlauben" anhaken).
 */
async function launchApp({ url, action }, tab) {
  const target = `hyperbolic://${action}?url=${encodeURIComponent(url)}`;
  try {
    // Im aktuellen Tab auslösen: die Seite bleibt stehen, Firefox zeigt nur die Rückfrage
    await browser.tabs.executeScript(tab.id, {
      code: `window.location.href = ${JSON.stringify(target)};`,
    });
  } catch {
    // z. B. auf Seiten, in die Add-ons nicht eingreifen dürfen
    await browser.tabs.create({ url: target, active: true });
  }
  notify("Hyperbolic wird gestartet … Falls Firefox fragt: Hyperbolic wählen und „Immer erlauben“ anhaken.");
}

async function send(target, tab) {
  const { url, action } = target;
  try {
    const res = await fetch(`${API}/${action}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Hyperbolic": "1" },
      body: JSON.stringify({ url }),
    });
    const data = await res.json().catch(() => ({}));
    if (res.ok && data.ok) {
      notify(action === "subscribe" ? "Kanal wird in Hyperbolic abonniert" : "Download gestartet");
    } else {
      notify(`Hyperbolic hat abgelehnt: ${data.message || res.status}`);
    }
  } catch {
    // Keine Verbindung = Hyperbolic läuft nicht
    if (tab) {
      await launchApp(target, tab);
    } else {
      notify("Hyperbolic läuft nicht. Bitte die App starten und erneut versuchen.");
    }
  }
}

browser.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId !== MENU_ID) return;
  const target = targetOf(info.linkUrl, info.pageUrl, tab && tab.url);
  if (!target) {
    notify("Hier wurde weder ein YouTube-Video noch ein Kanal gefunden. Rechtsklick auf ein Vorschaubild, einen Kanalnamen oder die Seite selbst.");
    return;
  }
  send(target, tab);
});

// Symbolleisten-Knopf: aktuelle Seite senden (funktioniert auch außerhalb von YouTube)
browser.browserAction.onClicked.addListener((tab) => {
  const target = targetOf(tab.url) || { url: tab.url, action: "download" };
  if (!target.url || !/^https?:\/\//.test(target.url)) {
    notify("Diese Seite kann nicht heruntergeladen werden.");
    return;
  }
  send(target, tab);
});
