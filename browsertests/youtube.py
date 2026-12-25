"""Nachgestelltes YouTube: Videoserver, SponsorBlock und die Antworten von yt-dlp.

Die Video-ID bestimmt, was schiefgeht. So lassen sich Fehler auslösen, die das echte YouTube nur manchmal zeigt.
"""

import http.server
import json
import os
import re
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request

SECONDS = 180  # lang genug, dass kein Test aus Versehen 90 % erreicht („gesehen“)
SPONSOR = (20.0, 30.0)

NORMAL = "normal00000"
SECOND = "zweites0000"
WAIT = "wartezeit00"  # yt-dlp nennt die Freigabe in 4 s, vorher kommt 403
SILENT_WAIT = "ohneansage0"  # 403 für 3 s, ohne dass yt-dlp es weiß
BAD_ONCE = "einmalfalsc"  # die ersten Adressen gehen nie, eine zweite Abfrage hilft
BLOCKED = "gesperrt000"  # immer 403
BOT = "botsperre00"  # YouTube verlangt eine Anmeldung
EMPTY = "leeresvideo"  # nur unbrauchbare Formate

CHANNELS = [
    {"id": "UCkanalsuche000000000001", "channel_id": "UCkanalsuche000000000001", "channel": "Test & Technik", "uploader_id": "@testtechnik", "channel_follower_count": 21400000, "channel_is_verified": True},
    {"id": "UCkanalsuche000000000002", "title": "<b>Klein</b>"},  # bei kleinen Kanälen fehlt vieles
]


def make_media(folder):
    """AV1 und Opus in MP4, mit Verzeichnis der Abschnitte am Anfang wie bei YouTube"""
    mp4 = ["-movflags", "+cmaf+global_sidx", "-frag_duration", "2000000"]
    jobs = [["-f", "lavfi", "-i", f"testsrc=s={w}x{h}:r=25:d={SECONDS}", "-c:v", "libsvtav1", "-preset", "12", "-crf", "50", "-g", "50", "-pix_fmt", "yuv420p", *mp4, f"{h}.mp4"] for w, h in ((320, 180), (640, 360))]
    jobs.append(["-f", "lavfi", "-i", f"sine=d={SECONDS}", "-c:a", "libopus", "-b:a", "32k", *mp4, "140.mp4"])
    for j in jobs:
        subprocess.run(["ffmpeg", "-v", "error", "-y", *j], cwd=folder, check=True, stderr=subprocess.DEVNULL)
    return {f[:-4]: open(os.path.join(folder, f), "rb").read() for f in os.listdir(folder) if f.endswith(".mp4")}


class YouTube:
    def __init__(self, media):
        self.media = media
        self.asked = {}  # Video -> Zahl der Abfragen über yt-dlp
        self.refused = {}  # Video -> Zahl der 403
        self.valid = {}  # Video -> gültiges Kennzeichen in den Adressen
        self.free = {}  # Video -> ab wann es Daten gibt
        youtube = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def do_GET(self):
                status, kind, body, extra = youtube.answer(self.path, self.headers.get("Range", ""))
                self.send_response(status)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                for k, v in extra.items():
                    self.send_header(k, v)
                self.end_headers()
                try:
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionResetError):
                    pass  # Der Browser braucht es nicht mehr

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def expire(self, video):
        """Die ausgegebenen Adressen gelten ab jetzt nicht mehr"""
        self.valid[video] = None

    def answer(self, path, wanted):
        url = urllib.parse.urlsplit(path)
        parts = url.path.strip("/").split("/")
        if parts[0] == "yt-dlp":
            return 200, "application/json", json.dumps(self.extract(parts[1])).encode(), {}
        if parts[0] == "feeds":  # fallen aus, der Player muss yt-dlp fragen
            return 503, "text/plain", b"", {}
        if parts[0] == "api":
            found = [{"videoID": NORMAL, "segments": [{"segment": SPONSOR, "category": "sponsor"}]}]
            return 200, "application/json", json.dumps(found).encode(), {}
        if parts[0] == "video":
            _, video, itag, token = parts
            data, asked = self.media[itag], re.fullmatch(r"bytes=(\d+)-(\d+)", wanted)
            if token != self.valid.get(video) or time.time() < self.free.get(video, 0) or not asked:
                self.refused[video] = self.refused.get(video, 0) + 1
                return 403, "text/plain", b"", {}
            a, b = int(asked[1]), min(int(asked[2]), len(data) - 1)
            return 206, "video/mp4", data[a : b + 1], {"Content-Range": f"bytes {a}-{b}/{len(data)}"}
        return 404, "text/plain", b"", {}

    def extract(self, video):
        """Was yt-dlp ausgäbe: `error` oder das JSON"""
        n = self.asked[video] = self.asked.get(video, 0) + 1
        if video == BOT:
            return {"error": "ERROR: [youtube] x: Sign in to confirm you’re not a bot. Use --cookies for the authentication."}
        info = {"title": f"Video {video}", "duration": SECONDS, "live_status": "not_live", "channel": "Testkanal", "channel_id": "UC1234567890123456789012", "chapters": [{"start_time": s, "end_time": s + 20, "title": t} for s, t in ((0, "Anfang"), (20, "Mitte"), (40, "Ende"))]}
        if video == EMPTY:
            return {**info, "formats": [{"protocol": "mhtml", "ext": "mhtml", "vcodec": "none", "acodec": "none"}, {"protocol": "m3u8_native", "ext": "mp4", "vcodec": "avc1", "acodec": "none"}]}
        token = f"gilt{n}"
        works = video != BLOCKED and not (video == BAD_ONCE and n == 1)
        self.valid[video] = token if works else None
        self.free[video] = time.time() + {WAIT: 4, SILENT_WAIT: 3}.get(video, 0)
        more = {"available_at": self.free[video]} if video == WAIT else {}
        address = lambda itag: f"{self.url}/video/{video}/{itag}/{token}"
        picture = lambda w, h: {"format_id": str(h), "url": address(h), "protocol": "https", "ext": "mp4", "vcodec": "av01.0.04M.08", "acodec": "none", "width": w, "height": h, "fps": 25, "tbr": h, "dynamic_range": "SDR", **more}
        return {**info, "formats": [picture(320, 180), picture(640, 360), {"format_id": "140", "url": address("140"), "protocol": "https", "ext": "m4a", "vcodec": "none", "acodec": "opus", "tbr": 32, **more}]}


if __name__ == "__main__":
    # Als yt-dlp aufgerufen: den laufenden Testserver fragen
    asked = urllib.parse.parse_qs(urllib.parse.urlsplit(sys.argv[-1]).query)
    if asked.get("sp") == ["EgIQAg=="]:  # Suche nur nach Kanälen
        print(json.dumps({"entries": CHANNELS if asked["search_query"] == ["test & technik"] else []}))
        sys.exit()
    if sys.argv[-1].endswith(f"/channel/{CHANNELS[0]['id']}/videos"):
        print(json.dumps({"entries": [{"id": "ausytdlp000", "title": "Neu über yt-dlp", "timestamp": time.time() - 3 * 86400}, {"id": "angekuendig", "title": "Kommt noch", "live_status": "is_upcoming", "timestamp": time.time()}]}))
        sys.exit()
    video = re.search(r"v=([\w-]{11})$", sys.argv[-1])
    if not video:
        sys.exit("ERROR: im Test nicht nachgestellt")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    reply = json.load(opener.open(f"{os.environ['FAKE_YOUTUBE']}/yt-dlp/{video[1]}"))
    if "error" in reply:
        sys.exit(reply["error"])
    print(json.dumps(reply))
