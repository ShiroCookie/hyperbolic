"""Player und Webseite des Sync-Servers im echten Browser, mit nachgestelltem YouTube.

    cargo build --manifest-path sync-server/Cargo.toml && cargo build --manifest-path player/Cargo.toml
    python browsertests/test_web.py            # BROWSER=firefox für Firefox

Braucht ffmpeg und das Python-Paket playwright.
"""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request

from playwright.sync_api import sync_playwright

import youtube as yt

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KEY, PASSWORD = "nur-fuer-den-test-1234567", "nur-zum-testen"
BROWSER = os.environ.get("BROWSER", "chromium")
WAIT = 25_000
# Alle Tests teilen sich einen Sync-Server: Wer den Stand eines Videos ändert, nimmt ein eigenes
QUEUE = ("reihe000001", "reihe000002")
PIXEL = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;"
direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def setUpModule():
    global tmp, youtube, playwright, browser, running, sync_url, admin_url, player_url
    tmp, running = tempfile.mkdtemp(), []
    os.mkdir(f"{tmp}/media")
    youtube = yt.YouTube(yt.make_media(f"{tmp}/media"))
    ports = [free_port() for _ in range(3)]
    sync_url, admin_url, player_url = (f"http://127.0.0.1:{p}" for p in ports)
    ytdlp = f"{tmp}/yt-dlp"
    with open(ytdlp, "w") as f:
        f.write(f'#!/bin/sh\nexec "{sys.executable}" "{ROOT}/browsertests/youtube.py" "$@"\n')
    os.chmod(ytdlp, 0o755)
    start("sync-server/target/debug/hyperbolic-sync", DATA_DIR=f"{tmp}/sync", PORT=ports[0], WEB_PORT=ports[1], SYNC_KEY=KEY, ADMIN_PASSWORD=PASSWORD)
    ready(admin_url)
    seed()
    start("player/target/debug/hyperbolic-player", DATA_DIR=f"{tmp}/player", PORT=ports[2], PLAYER_PASSWORD=PASSWORD, SYNC_URL=sync_url, SYNC_KEY=KEY, YTDLP=ytdlp, FAKE_YOUTUBE=youtube.url, TEST_SPONSORBLOCK=youtube.url, TEST_FEEDS=youtube.url, TEST_FRESH=1)
    ready(player_url)
    playwright = sync_playwright().start()
    options = {"executable_path": os.environ.get("BROWSER_PATH")}
    if BROWSER == "firefox":
        options["firefox_user_prefs"] = {"media.autoplay.default": 0, "network.proxy.type": 0}
    else:
        options["args"] = ["--no-proxy-server", "--autoplay-policy=no-user-gesture-required"]
    browser = getattr(playwright, BROWSER).launch(**options)


def tearDownModule():
    browser.close()
    playwright.stop()
    for p in running:
        p.terminate()
        p.wait()
    shutil.rmtree(tmp)


def start(program, **env):
    running.append(subprocess.Popen([f"{ROOT}/{program}"], stdout=sys.stderr if os.environ.get("VERBOSE") else subprocess.DEVNULL, env={**os.environ, "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1", **{k: str(v) for k, v in env.items()}}))


def ready(url):
    for _ in range(50):
        try:
            return direct.open(f"{url}/api/ping", timeout=1).read()
        except OSError:
            time.sleep(0.1)
    raise RuntimeError(f"{url} startet nicht")


def sync(device, *changes, key=KEY):
    """Wie ein weiteres Gerät: schickt Änderungen und bekommt alles"""
    body = {"device": device, "name": device, "app": "Test 1.0", "since": 0, "changes": [{"kind": k, "key": name, "updated": int(time.time() * 1000), "data": d} for k, name, d in changes]}
    r = urllib.request.Request(f"{sync_url}/api/sync", json.dumps(body).encode(), {"Authorization": f"Bearer {key}"})
    return {(c["kind"], c["key"]): c["data"] for c in json.load(direct.open(r))["changes"]}


def link(video):
    return f"https://www.youtube.com/watch?v={video}"


def seed():
    now = int(time.time())
    download = lambda n: {"timestamp": now - n, "id": f"d{n}", "title": f"Download {n}", "url": link(yt.NORMAL), "duration": 600.0, "size": 1000000, "site": "YouTube"}
    sync("Rechner", *[("download", f"{now - n}/d{n}", download(n)) for n in range(3)], ("video", link(yt.SECOND), {"url": link(yt.SECOND), "title": "Zuletzt am Rechner", "watched": False, "pos": 25.0, "dur": 60.0, "at": now}))
    sync("Handy", ("download", f"{now - 9}/d9", download(9)), *[("later", link(v), {"url": link(v), "title": f"Später {v}", "channel": "Testkanal"}) for v in QUEUE])


class Case(unittest.TestCase):
    def setUp(self):
        self.context = browser.new_context(viewport={"width": 1200, "height": 1000})
        self.page = self.new_page()

    def new_page(self):
        page = self.context.new_page()
        page.set_default_timeout(WAIT)
        page.route("**/t/*", lambda r: r.fulfill(content_type="image/gif", body=PIXEL))
        self.wrong = []
        page.on("pageerror", lambda e: self.wrong.append(str(e)))
        page.on("console", lambda m: self.wrong.append(m.text) if m.type == "error" and "Content-Security-Policy" in m.text or "Content Security Policy" in m.text else None)
        return page

    def tearDown(self):
        self.context.close()
        self.assertEqual(self.wrong, [], "Fehler in der Seite")


class Player(Case):
    def login(self, page=None):
        page = page or self.page
        page.goto(player_url)
        page.fill("#password", PASSWORD)
        page.click("#login button")
        page.wait_for_selector("#app:not([hidden])")

    def open(self, video):
        self.page.fill("#url", f"https://youtu.be/{video}")
        self.page.click("#open .main")

    def plays(self, video, at=0.3):
        self.page.wait_for_function("([v, t]) => current && current.id === v && !video.paused && video.currentTime > t", arg=[video, at])

    def error(self):
        self.page.wait_for_function("() => err.textContent")
        return self.page.text_content("#err")

    def test_login_and_foreign_links(self):
        self.page.goto(player_url)
        self.page.fill("#password", "falsch-falsch")
        self.page.click("#login button")
        self.page.wait_for_function("() => loginerr.textContent")
        self.assertTrue(self.page.is_hidden("#app"))
        self.login()
        asked = dict(youtube.asked)
        self.page.fill("#url", "https://evil.example/watch?v=normal00000")
        self.page.click("#open .main")
        self.error()
        self.assertEqual(youtube.asked, asked, "fremde Links erreichen yt-dlp nicht")

    def test_play_skip_and_continue_elsewhere(self):
        self.login()
        self.open(yt.NORMAL)
        self.plays(yt.NORMAL)
        self.assertEqual(self.page.locator("#chapter option").count(), 3)
        start, end = yt.SPONSOR
        self.page.evaluate("t => video.currentTime = t", start - 1)
        self.page.wait_for_function("t => video.currentTime >= t", arg=end, timeout=8000)
        self.assertLess(self.page.evaluate("video.currentTime"), end + 4, "nur die Werbung übersprungen")
        for height in ("180", "360"):
            self.page.select_option("#quality", height)
            self.page.wait_for_function("h => video.videoHeight >= h && video.videoHeight < h + 20", arg=int(height))
        self.page.evaluate("video.pause()")
        # Beim nächsten Gerät steht dieselbe Stelle
        for _ in range(40):
            data = sync("Handy").get(("video", link(yt.NORMAL))) or {}
            if data.get("pos", 0) >= end:
                break
            time.sleep(0.5)
        self.assertIn("pos", data, data)
        self.assertAlmostEqual(data["pos"], self.page.evaluate("video.currentTime"), delta=3)

    def test_continues_where_the_pc_stopped(self):
        self.login()
        self.page.click("[data-tab=started]")
        self.page.locator(".v:has-text('Zuletzt am Rechner') > button").click()
        self.plays(yt.SECOND, at=20)

    def test_waits_for_the_announced_release(self):
        self.login()
        began = time.time()
        self.open(yt.WAIT)
        self.plays(yt.WAIT)
        self.assertGreater(time.time() - began, 3.5)
        self.assertEqual((youtube.asked[yt.WAIT], youtube.refused.get(yt.WAIT, 0)), (1, 0), "nicht zu früh gefragt")

    def test_403_goes_away_by_itself(self):
        self.login()
        self.open(yt.SILENT_WAIT)
        self.plays(yt.SILENT_WAIT)
        self.assertEqual(youtube.asked[yt.SILENT_WAIT], 1)
        self.assertGreater(youtube.refused[yt.SILENT_WAIT], 0)

    def test_403_needs_new_addresses(self):
        self.login()
        self.open(yt.BAD_ONCE)
        self.plays(yt.BAD_ONCE)
        self.assertEqual(youtube.asked[yt.BAD_ONCE], 2)

    def test_expired_addresses_are_renewed(self):
        self.login()
        self.open("abgelaufen0")
        self.plays("abgelaufen0")
        self.page.wait_for_timeout(1200)
        youtube.expire("abgelaufen0")
        self.page.reload()
        self.page.wait_for_selector("#app:not([hidden])")
        self.open("abgelaufen0")
        self.plays("abgelaufen0")
        self.assertEqual(youtube.asked["abgelaufen0"], 2)

    def test_clear_errors(self):
        self.login()
        for video, text in ((yt.BOT, "Bot"), (yt.BLOCKED, "403"), (yt.EMPTY, "keine passenden Streams")):
            with self.subTest(video):
                self.open(video)
                self.page.wait_for_function("t => err.textContent.includes(t)", arg=text)

    def test_next_video_starts_by_itself(self):
        self.login()
        self.page.click("[data-tab=later]")
        self.page.locator(".v > button").first.click()
        self.page.wait_for_function("() => current && video.currentTime > 0.3")
        self.page.check("#auto")
        first = self.page.evaluate("current.id")
        self.page.evaluate("video.currentTime = video.duration - 1")
        self.page.wait_for_selector("#upnext:not([hidden])")
        self.page.wait_for_function("f => current && current.id !== f && !video.paused", arg=first)

    def test_channel_search(self):
        self.login()
        self.page.click("#addsub")
        self.page.fill("#newsub", "gibt es nicht")
        self.page.click("#add .main")
        self.page.wait_for_function("() => err.textContent === 'Kein Kanal gefunden.'")
        self.page.fill("#newsub", "test & technik")
        self.page.click("#add .main")
        self.page.wait_for_selector("#channels .card")
        self.assertEqual(self.page.locator("#channels b").all_text_contents(), ["Test & Technik ✓", "<b>Klein</b>"])
        self.assertIn("@testtechnik · 21,4", self.page.text_content("#channels .muted >> nth=0"))
        self.page.click("#channels button >> nth=0")
        self.page.wait_for_selector("#channels button:has-text('✓ abonniert')")
        # Die Feeds fallen aus, also kommt die Liste von yt-dlp
        self.page.wait_for_selector("#grid .v:has-text('Neu über yt-dlp')")
        self.assertEqual(self.page.locator("#grid .v").count(), 1)
        self.assertIn("vor 3 Tagen", self.page.text_content("#grid .v footer"))
        self.assertFalse(self.page.is_disabled("#channels button >> nth=1"), "nur der gewählte Kanal")
        self.assertIn("Test & Technik", self.page.locator("#channel option").all_text_contents())
        sub = lambda: sync("Prüfer").get(("sub", yt.CHANNELS[0]["id"]))
        for _ in range(50):
            if sub():
                break
            time.sleep(0.1)
        self.assertEqual((sub()["name"], sub()["url"]), ("Test & Technik", f"https://www.youtube.com/channel/{yt.CHANNELS[0]['id']}/videos"))

    def test_logout_everywhere(self):
        self.login()
        other = browser.new_context()
        page = other.new_page()
        self.login(page)
        self.page.click("#logoutall")
        self.page.wait_for_selector("#login:not([hidden])")
        self.assertEqual(page.evaluate("async () => (await fetch('api/lists')).status"), 401)
        other.close()


class SyncServer(Case):
    def login(self, remember=False):
        self.page.goto(admin_url)
        self.page.fill("#key", PASSWORD)
        if remember:
            self.page.check("#remember")
        self.page.click("#login button")
        self.page.wait_for_selector("#devices li")

    def downloads(self):
        return self.page.locator("#recent li").count()

    def test_pairing_and_keys(self):
        self.login()
        self.page.click("#pair")
        self.page.wait_for_selector("#qr:not([hidden])")
        self.assertIn(f"#key={KEY}", self.page.input_value("#link"))
        self.page.fill("#keyname", "Webplayer")
        self.page.check("#limited")
        self.page.click("#newkey button")
        self.page.wait_for_function("k => plain.value && plain.value !== k", arg=KEY)
        own = self.page.input_value("#plain")
        sync("eigen", key=own)
        self.page.on("dialog", lambda d: d.accept())
        self.page.locator("#keys li:has-text('Webplayer') button").click()
        self.page.wait_for_function("() => !keys.textContent.includes('Webplayer')")
        with self.assertRaises(urllib.error.HTTPError):
            sync("eigen", key=own)

    def test_statistics_per_device(self):
        self.login()
        everything = self.page.locator("#tiles .v").all_text_contents()
        self.page.locator("#devices li:has-text('Handy') button").first.click()
        self.page.wait_for_selector("#filter:not([hidden])")
        self.assertNotEqual(self.page.locator("#tiles .v").all_text_contents(), everything)
        self.page.click("#nofilter")
        self.page.wait_for_selector("#filter", state="hidden")
        self.assertEqual(self.page.locator("#tiles .v").all_text_contents(), everything)

    def test_removed_device_keeps_its_numbers(self):
        sync("Alt", ("download", "5/alt", {"timestamp": 5, "id": "alt", "title": "Vom alten Gerät", "url": "x", "duration": 60.0, "size": 5, "site": "x"}))
        self.login()
        before = self.page.locator("#tiles .v").all_text_contents()
        self.page.on("dialog", lambda d: d.accept())
        self.page.locator("#devices li:has-text('Alt') >> text=Entfernen").click()
        self.page.wait_for_selector("#devices li:has-text('Gelöschte Geräte')")
        self.assertEqual(self.page.locator("#tiles .v").all_text_contents(), before)

    def test_remembered_login_and_logout(self):
        self.login(remember=True)
        self.page.close()
        self.page = self.new_page()
        self.page.goto(admin_url)
        self.page.wait_for_selector("#devices li")
        self.page.click("#logout")
        self.page.wait_for_selector("#login:not([hidden])")


if __name__ == "__main__":
    unittest.main(verbosity=2)
