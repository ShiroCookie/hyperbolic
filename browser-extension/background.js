// Hyperbolic Sender – schickt Videos an die lokale Hyperbolic-App.

const API = "http://127.0.0.1:47811";

const YOUTUBE_PAGES = [
  "*://*.youtube.com/*",
  "*://youtube.com/*",
  "*://youtu.be/*",
  "*://*.youtube-nocookie.com/*",
];

// [Menü-ID, Qualitäts-Schlüssel für die App, Titel]
const QUALITIES = [
  ["hyp-default", "default", "Herunterladen (Standardqualität)"],
  ["hyp-best", "best", "Beste Qualität"],
  ["hyp-1080", "1080", "Max. 1080p"],
  ["hyp-720", "720", "Max. 720p"],
  ["hyp-audio", "audio", "Nur Audio (Original)"],
  ["hyp-mp3", "mp3", "Nur Audio (MP3)"],
];

function createMenus() {
  browser.contextMenus.removeAll().then(() => {
    browser.contextMenus.create({
      id: "hyp-root",
      title: "Mit Hyperbolic laden",
      contexts: ["link", "page", "video"],
      documentUrlPatterns: YOUTUBE_PAGES,
      icons: { "16": "icons/icon-16.png", "32": "icons/icon-32.png" },
    });
    for (const [id, , title] of QUALITIES) {
      browser.contextMenus.create({
        id,
        parentId: "hyp-root",
        title,
        contexts: ["link", "page", "video"],
        documentUrlPatterns: YOUTUBE_PAGES,
      });
    }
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

function notify(message) {
  browser.notifications.create({
    type: "basic",
    iconUrl: browser.runtime.getURL("icons/icon-96.png"),
    title: "Hyperbolic",
    message,
  });
}

async function send(url, quality) {
  try {
    const res = await fetch(`${API}/download`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Hyperbolic": "1" },
      body: JSON.stringify({ url, quality }),
    });
    const data = await res.json().catch(() => ({}));
    if (res.ok && data.ok) {
      notify("Download gestartet");
    } else {
      notify(`Hyperbolic hat abgelehnt: ${data.message || res.status}`);
    }
  } catch {
    notify("Hyperbolic läuft nicht. Bitte die App starten und erneut versuchen.");
  }
}

browser.contextMenus.onClicked.addListener((info, tab) => {
  const entry = QUALITIES.find(([id]) => id === info.menuItemId);
  if (!entry) return;
  // Rechtsklick auf ein Vorschaubild/Link hat Vorrang vor der aktuellen Seite
  const url = videoUrl(info.linkUrl) || videoUrl(info.pageUrl) || videoUrl(tab && tab.url);
  if (!url) {
    notify("Hier wurde kein YouTube-Video gefunden. Rechtsklick auf ein Video-Vorschaubild oder auf einer Videoseite.");
    return;
  }
  send(url, entry[1]);
});

// Symbolleisten-Knopf: aktuelle Seite senden (funktioniert auch außerhalb von YouTube)
browser.browserAction.onClicked.addListener((tab) => {
  const url = videoUrl(tab.url) || tab.url;
  if (!url || !/^https?:\/\//.test(url)) {
    notify("Diese Seite kann nicht heruntergeladen werden.");
    return;
  }
  send(url, "default");
});
