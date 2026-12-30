//! Abgleich mit dem Sync-Server, siehe sync-server/PROTOKOLL.md. Alles nur im Speicher:
//! Nach einem Neustart kommt der Stand komplett vom Server.

use serde_json::{Value, json};
use crate::feeds::{Sub, channel_id};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Wie in Hyperbolic: ab hier gilt ein Video als gesehen, davor merkt es sich nichts
const WATCHED_AT: f64 = 0.9;
const MIN_POS: f64 = 10.0;
const DEVICE: &str = "hyperbolic-player";
const INTERVAL: Duration = Duration::from_secs(60);

struct Entry {
    updated: i64,
    data: Value,
    unsent: bool,
}

#[derive(Default)]
struct State {
    since: i64,
    joined: bool,
    /// (Art, Schlüssel); nur Arten, die der Player braucht
    entries: HashMap<(String, String), Entry>,
    error: Option<String>,
    /// Statistik-Schlüssel je Video
    streams: HashMap<String, String>,
}

/// Was seit der letzten Meldung geschaut wurde
pub struct Played {
    pub seconds: f64,
    pub skipped: Vec<(f64, f64, String)>,
    pub bytes: u64,
}

pub struct Sync {
    account: Option<(String, String)>,
    client: reqwest::Client,
    state: Mutex<State>,
    /// Es läuft immer nur ein Abgleich
    running: tokio::sync::Mutex<()>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn link(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// Geschickte Einträge und ihr Stand
type Sent = Vec<((String, String), i64)>;

impl State {
    fn request(&self) -> (Value, Sent) {
        // Erst holen, dann schicken
        let sent: Sent = self.entries.iter().filter(|(_, e)| self.joined && e.unsent).take(500).map(|(k, e)| (k.clone(), e.updated)).collect();
        let changes: Vec<_> = sent.iter().map(|(k, u)| json!({ "kind": k.0, "key": k.1, "updated": u, "data": self.entries[k].data })).collect();
        (json!({ "device": DEVICE, "name": "Webplayer", "app": format!("Hyperbolic Player {}", crate::version()), "since": self.since, "changes": changes }), sent)
    }

    /// Antwort einarbeiten; `true` = fertig, sonst gleich noch einmal anfragen
    fn finish(&mut self, sent: Sent, reply: &Value) -> Result<bool, String> {
        let seq = reply["seq"].as_i64().ok_or("Das ist kein Sync-Server")?;
        if reply["reset"] == true {
            // Datenbank geleert oder ersetzt: von vorn beitreten und alles anbieten, was hier bekannt ist
            (self.since, self.joined) = (0, false);
            self.entries.values_mut().for_each(|e| e.unsent = true);
            return Ok(false);
        }
        for (k, updated) in sent {
            if let Some(e) = self.entries.get_mut(&k).filter(|e| e.updated == updated) {
                e.unsent = false;
            }
        }
        self.merge(reply);
        self.since = seq;
        if reply["more"] == true {
            return Ok(false);
        }
        self.joined = true;
        Ok(!self.entries.values().any(|e| e.unsent))
    }

    fn merge(&mut self, reply: &Value) {
        for c in reply["changes"].as_array().into_iter().flatten() {
            let (Some(kind @ ("video" | "later" | "sub" | "stream")), Some(key), Some(updated)) = (c["kind"].as_str(), c["key"].as_str(), c["updated"].as_i64()) else { continue };
            if kind == "stream" {
                self.streams.retain(|_, k| k != key);
                // Statistik anderer Geräte geht den Player nichts an. War es seine, hat sie jemand zurückgesetzt:
                // vergessen und beim Weiterschauen neu anfangen, sonst käme sie zurück oder der Server lehnt sie ab.
                if c["device"] != DEVICE {
                    self.entries.remove(&(kind.to_string(), key.to_string()));
                    continue;
                }
                if let Some(id) = c["data"]["id"].as_str() {
                    self.streams.insert(id.into(), key.into());
                }
            }
            let id = (kind.to_string(), key.to_string());
            // Eine eigene, noch nicht gesendete und neuere Änderung bleibt
            if self.entries.get(&id).is_none_or(|e| !e.unsent || e.updated <= updated) {
                self.entries.insert(id, Entry { updated, data: c["data"].clone(), unsent: false });
            }
        }
    }

    fn progress(&mut self, id: &str, title: &str, pos: f64, dur: f64, now: i64) -> bool {
        let old = self.entries.get(&("video".to_string(), link(id)));
        if pos < MIN_POS || dur <= 0.0 || old.is_some_and(|e| e.data["watched"] == true) {
            return false;
        }
        let data = if pos / dur >= WATCHED_AT {
            json!({ "url": link(id), "title": title, "watched": true })
        } else {
            json!({ "url": link(id), "title": title, "watched": false, "pos": pos, "dur": dur, "at": now / 1000 })
        };
        self.put("video", id, data, now);
        true
    }

    /// Wie in Hyperbolic: ein Eintrag je Video, beim Weiterschauen wächst er
    fn count(&mut self, id: &str, title: &str, dur: f64, played: &Played, sponsorblock: bool, now: i64) {
        let (video, secs) = (link(id), now / 1000);
        let key = self.streams.entry(video.clone()).or_insert_with(|| format!("{secs}/{video}")).clone();
        let mut d = self.entries.get(&("stream".into(), key.clone())).map(|e| e.data.clone()).filter(Value::is_object)
            .unwrap_or_else(|| json!({ "created": secs, "id": video, "url": video, "segments": [], "watched": 0.0, "bytes": 0 }));
        let mut segments = d["segments"].as_array().cloned().unwrap_or_default();
        for (start, end, category) in &played.skipped {
            if !segments.iter().any(|s| s["category"] == *category && s["end"] == *end) {
                segments.push(json!({ "category": category, "start": start, "end": end, "action": "Remove" }));
            }
        }
        d["segments"] = segments.into();
        d["title"] = title.into();
        d["duration"] = dur.into();
        d["timestamp"] = secs.into();
        d["sponsorblock"] = (sponsorblock || d["sponsorblock"] == true).into();
        d["watched"] = (d["watched"].as_f64().unwrap_or(0.0) + played.seconds).into();
        d["bytes"] = (d["bytes"].as_f64().unwrap_or(0.0) + played.bytes as f64).into();
        self.put_key("stream", key, d, now);
    }

    fn subscribe(&mut self, channel: &str, name: &str, url: &str, now: i64) {
        if !self.subs().0.iter().any(|s| s.channel == channel) {
            self.put_key("sub", channel.into(), json!({ "url": url, "name": name, "channel_id": channel, "hide_words": "" }), now);
        }
    }

    fn unsubscribe(&mut self, channel: &str, now: i64) {
        // Der Schlüssel kann auch der Link sein
        let keys: Vec<String> = self.entries.iter().filter(|(k, e)| k.0 == "sub" && !e.data.is_null() && (k.1 == channel || e.data["channel_id"] == channel)).map(|(k, _)| k.1.clone()).collect();
        for k in keys {
            self.put_key("sub", k, Value::Null, now);
        }
    }

    fn put(&mut self, kind: &str, id: &str, data: Value, now: i64) {
        self.put_key(kind, link(id), data, now);
    }

    fn put_key(&mut self, kind: &str, key: String, data: Value, now: i64) {
        let key = (kind.to_string(), key);
        let updated = now.max(self.entries.get(&key).map_or(0, |e| e.updated + 1));
        self.entries.insert(key, Entry { updated, data, unsent: true });
    }

    /// Von Hand als gesehen oder ungesehen markieren
    fn set_watched(&mut self, id: &str, title: &str, watched: bool, now: i64) {
        self.put("video", id, if watched { json!({ "url": link(id), "title": title, "watched": true }) } else { Value::Null }, now);
        if watched && self.entries.get(&("later".into(), link(id))).is_some_and(|e| !e.data.is_null()) {
            self.put("later", id, Value::Null, now);
        }
    }

    fn subs(&self) -> (Vec<Sub>, usize) {
        let mut all: Vec<Sub> = vec![];
        let mut unknown = 0;
        for ((_, key), e) in self.entries.iter().filter(|(k, e)| k.0 == "sub" && !e.data.is_null()) {
            let Some(channel) = e.data["channel_id"].as_str().and_then(channel_id).or_else(|| channel_id(key)) else {
                unknown += 1;
                continue;
            };
            let hide_words = e.data["hide_words"].as_str().unwrap_or_default().split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect();
            all.push(Sub { channel: channel.into(), name: e.data["name"].as_str().unwrap_or(channel).into(), hide_words });
        }
        all.sort_by_key(|s| s.name.to_lowercase());
        (all, unknown)
    }

    fn watched(&self) -> HashSet<String> {
        self.entries.iter().filter(|(k, e)| k.0 == "video" && e.data["watched"] == true).filter_map(|(k, _)| crate::video::youtube_id(&k.1)).collect()
    }

    fn position(&self, id: &str) -> f64 {
        self.entries.get(&("video".into(), link(id))).filter(|e| e.data["watched"] != true).and_then(|e| e.data["pos"].as_f64()).unwrap_or(0.0)
    }

    fn lists(&self) -> Value {
        let of = |kind: &str| -> Vec<&Entry> { self.entries.iter().filter(|(k, e)| k.0 == kind && !e.data.is_null()).map(|(_, e)| e).collect() };
        let watched = |url: &Value| self.entries.get(&("video".into(), url.as_str().unwrap_or_default().into())).is_some_and(|e| e.data["watched"] == true);
        // Der Player kann nur YouTube
        let ours = |e: &&Entry| e.data["url"].as_str().and_then(crate::video::youtube_id).is_some();
        let mut started: Vec<_> = of("video").into_iter().filter(|e| e.data["watched"] != true && e.data["pos"].is_number()).filter(ours).collect();
        started.sort_by_key(|e| -e.data["at"].as_i64().unwrap_or(0));
        let mut later: Vec<_> = of("later").into_iter().filter(|e| !watched(&e.data["url"])).filter(ours).collect();
        later.sort_by_key(|e| -e.updated);
        let show = |l: Vec<&Entry>| l.into_iter().take(200).map(|e| { let mut d = e.data.clone(); d["id"] = crate::video::youtube_id(d["url"].as_str().unwrap_or_default()).into(); d }).collect::<Vec<_>>();
        json!({ "started": show(started), "later": show(later), "error": self.error })
    }
}

impl Sync {
    pub fn new(account: Option<(String, String)>) -> Self {
        // Der Schlüssel darf keiner Weiterleitung folgen
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(20)).build().expect("HTTP-Client");
        Self { account, client, state: Default::default(), running: Default::default() }
    }

    pub fn enabled(&self) -> bool {
        self.account.is_some()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn run(self: Arc<Self>) {
        while self.enabled() {
            self.sync().await;
            tokio::time::sleep(INTERVAL).await;
        }
    }

    pub async fn sync(&self) {
        let Some((url, key)) = &self.account else { return };
        let _one = self.running.lock().await;
        let result = self.exchange(url, key).await;
        let mut s = self.state();
        if let Err(e) = &result && s.error.as_ref() != Some(e) {
            println!("Abgleich: {e}");
        }
        s.error = result.err();
    }

    async fn exchange(&self, url: &str, key: &str) -> Result<(), String> {
        for _ in 0..1000 {
            let (request, sent) = self.state().request();
            let r = self.client.post(format!("{url}/api/sync")).bearer_auth(key).body(request.to_string()).send().await.map_err(|_| "Sync-Server nicht erreichbar (oder Schlüssel falsch, wenn er still ist)")?;
            if !r.status().is_success() {
                if r.status() == 403 {
                    // Eingeschränkter Schlüssel; der Server sagt, was nicht geht
                    let why = r.bytes().await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| Some(v["error"].as_str()?.to_string()));
                    return Err(why.unwrap_or("Der Schlüssel darf das nicht".into()));
                }
                return Err(if r.status() == 401 { "Der Zugangsschlüssel stimmt nicht".into() } else { format!("Sync-Server antwortet mit {}", r.status()) });
            }
            let reply: Value = r.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("Sync-Server antwortet unverständlich")?;
            if self.state().finish(sent, &reply)? {
                return Ok(());
            }
        }
        Err("Der Abgleich wird nicht fertig".into())
    }

    /// Stelle merken; `true` = es gibt etwas zu schicken
    pub fn progress(&self, id: &str, title: &str, pos: f64, dur: f64) -> bool {
        self.enabled() && self.state().progress(id, title, pos, dur, now_ms())
    }

    pub fn count(&self, id: &str, title: &str, dur: f64, played: &Played, sponsorblock: bool) {
        if self.enabled() && (played.seconds >= 1.0 || !played.skipped.is_empty()) {
            self.state().count(id, title, dur, played, sponsorblock, now_ms());
        }
    }

    pub fn subscribe(&self, channel: &str, name: &str, url: &str) {
        self.state().subscribe(channel, name, url, now_ms());
    }

    pub fn unsubscribe(&self, channel: &str) {
        self.state().unsubscribe(channel, now_ms());
    }

    pub fn set_watched(&self, id: &str, title: &str, watched: bool) {
        self.state().set_watched(id, title, watched, now_ms());
    }

    pub fn set_later(&self, id: &str, title: &str, channel: &str, on: bool) {
        self.state().put("later", id, if on { json!({ "url": link(id), "title": title, "channel": channel }) } else { Value::Null }, now_ms());
    }

    /// Abos mit bekannter Kanal-ID und die Zahl der übrigen
    pub fn subs(&self) -> (Vec<Sub>, usize) {
        self.state().subs()
    }

    pub fn watched(&self) -> HashSet<String> {
        self.state().watched()
    }

    pub fn position(&self, id: &str) -> f64 {
        self.state().position(id)
    }

    pub fn lists(&self) -> Value {
        let mut l = self.state().lists();
        l["sync"] = self.enabled().into();
        l
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "dQw4w9WgXcQ";

    include!("../../sync-server/testfaelle.rs");

    #[derive(Default)]
    struct Shared(State, Sent);

    impl Client for Shared {
        fn request(&mut self) -> Value {
            let (r, sent) = self.0.request();
            self.1 = sent;
            r
        }
        fn reply(&mut self, reply: &Value) {
            self.0.finish(std::mem::take(&mut self.1), reply).unwrap();
        }
        fn user(&mut self, a: &Value) {
            let (id, channel) = (a["video"].as_str().and_then(crate::video::youtube_id).unwrap_or_default(), a["kanal"].as_str().unwrap_or_default());
            match a["was"].as_str().unwrap() {
                "stelle" => assert!(self.0.progress(&id, "T", a["pos"].as_f64().unwrap(), a["dur"].as_f64().unwrap(), now_ms())),
                "gesehen" => self.0.set_watched(&id, "T", true, now_ms()),
                "abbestellen" => self.0.unsubscribe(channel, now_ms()),
                w => panic!("{w}"),
            }
        }
        fn state(&self) -> Value {
            let sorted = |mut l: Vec<String>| { l.sort(); l };
            let lists = self.0.lists();
            json!({
                "gesehen": sorted(self.0.watched().iter().map(|i| link(i)).collect()),
                "stelle": lists["started"].as_array().unwrap().iter().map(|v| (v["url"].as_str().unwrap().to_string(), v["pos"].clone())).collect::<serde_json::Map<_, _>>(),
                "abos": sorted(self.0.subs().0.into_iter().map(|s| s.channel).collect()),
                "spaeter": sorted(lists["later"].as_array().unwrap().iter().map(|v| v["url"].as_str().unwrap().to_string()).collect()),
            })
        }
    }

    #[test]
    fn shared_cases() {
        run_client(false, Shared::default);
    }

    fn incoming(updated: i64, data: Value) -> Value {
        json!({ "changes": [{ "kind": "video", "key": link(ID), "updated": updated, "data": data }] })
    }

    #[test]
    fn statistics_reset_elsewhere() {
        let mut s = State { joined: true, ..Default::default() };
        let watch = |s: &mut State, now| s.count(ID, "T", 900.0, &Played { seconds: 60.0, skipped: vec![], bytes: 5 }, false, now);
        let streams = |r: &Value| r["changes"].as_array().unwrap().iter().filter(|c| c["kind"] == "stream").cloned().collect::<Vec<_>>();
        watch(&mut s, 1_000_000);
        let (r, sent) = s.request();
        let key = streams(&r)[0]["key"].clone();
        s.finish(sent, &json!({ "seq": 1, "changes": [] })).unwrap();
        // Anderswo zurückgesetzt: Weiterschauen zählt neu, statt das Gelöschte zurückzuholen
        watch(&mut s, 2_000_000);
        let (_, sent) = s.request();
        let gone = json!({ "kind": "stream", "key": key, "updated": 1_500_000, "device": "", "data": null });
        assert!(s.finish(sent, &json!({ "seq": 1, "changes": [gone] })).unwrap());
        watch(&mut s, 3_000_000);
        let new = streams(&s.request().0);
        assert_eq!((new.len(), &new[0]["data"]["watched"]), (1, &json!(60.0)));
        assert_ne!(new[0]["key"], key);
    }

    #[test]
    fn newest_position_wins() {
        let mut s = State::default();
        s.merge(&incoming(5000, json!({ "url": link(ID), "watched": false, "pos": 100.0, "dur": 900.0, "at": 5 })));
        assert_eq!(s.position(ID), 100.0);
        // Auch bei nachgehender Uhr gilt die eigene, spätere Änderung
        assert!(s.progress(ID, "T", 200.0, 900.0, 4000));
        s.merge(&incoming(5000, json!({ "pos": 100.0 })));
        assert_eq!(s.position(ID), 200.0);
        s.merge(&incoming(9000, json!({ "pos": 300.0 })));
        assert_eq!(s.position(ID), 300.0);
    }

    #[test]
    fn watched_like_in_hyperbolic() {
        let mut s = State::default();
        assert!(!s.progress(ID, "T", 9.0, 900.0, 1));
        assert!(s.progress(ID, "T", 400.0, 900.0, 2));
        assert_eq!(s.lists()["started"].as_array().unwrap().len(), 1);
        assert!(s.progress(ID, "T", 815.0, 900.0, 3));
        assert_eq!((s.position(ID), s.lists()["started"].as_array().unwrap().len()), (0.0, 0));
        assert!(!s.progress(ID, "T", 50.0, 900.0, 4), "bleibt gesehen");
        s.put("later", ID, json!({ "url": link(ID) }), 5);
        s.set_watched(ID, "T", true, 6);
        assert!(s.entries[&("later".to_string(), link(ID))].data.is_null() && s.watched().contains(ID));
        s.set_watched(ID, "T", false, 7);
        assert!(s.watched().is_empty() && s.progress(ID, "T", 50.0, 900.0, 8));
    }

    #[test]
    fn statistics_grow_and_survive_a_restart() {
        let played = |seconds, end| Played { seconds, skipped: vec![(10.0, end, "sponsor".into())], bytes: 1000 };
        let mut s = State::default();
        s.count(ID, "T", 900.0, &played(30.0, 20.0), true, 5_000_000);
        s.count(ID, "T", 900.0, &played(12.0, 20.0), true, 9_000_000);
        let (k, e) = s.entries.iter().next().unwrap();
        assert_eq!((s.entries.len(), k.1.as_str(), e.data["watched"].as_f64(), e.data["bytes"].as_f64(), e.data["segments"].as_array().unwrap().len()), (1, format!("5000/{}", link(ID)).as_str(), Some(42.0), Some(2000.0), 1));
        // Nach dem Neustart kommt der eigene Eintrag vom Server zurück, der fremde wird nicht angefasst
        let mut new = State::default();
        new.merge(&json!({ "changes": [{ "kind": "stream", "key": k.1, "updated": 1, "device": DEVICE, "data": e.data }, { "kind": "stream", "key": format!("7/{}", link(ID)), "updated": 1, "device": "pc", "data": e.data }] }));
        new.count(ID, "T", 900.0, &played(8.0, 50.0), true, 10_000_000);
        assert_eq!(new.entries.len(), 1);
        let d = &new.entries.values().next().unwrap().data;
        assert_eq!((d["watched"].as_f64(), d["created"].as_i64(), d["segments"].as_array().unwrap().len()), (Some(50.0), Some(5000), 2));
    }

    #[test]
    fn subscribe_and_unsubscribe() {
        let mut s = State::default();
        let c = "UC1234567890123456789012";
        s.merge(&json!({ "changes": [{ "kind": "sub", "key": "https://www.youtube.com/@a/videos", "updated": 1, "data": { "name": "a", "channel_id": c } }] }));
        s.subscribe(c, "a", "x", 2);
        assert_eq!(s.entries.len(), 1, "schon abonniert");
        s.unsubscribe(c, 3);
        assert!(s.subs().0.is_empty());
        s.subscribe(c, "a", "x", 4);
        assert_eq!(s.subs().0.len(), 1);
    }

    #[test]
    fn subs_from_sync() {
        let mut s = State::default();
        let c = "UC1234567890123456789012";
        s.merge(&json!({ "changes": [
            { "kind": "sub", "key": c, "updated": 1, "data": { "name": "b", "channel_id": c, "hide_words": "Podcast, " } },
            { "kind": "sub", "key": "https://example.org/x", "updated": 1, "data": { "name": "anderswo" } },
            { "kind": "sub", "key": "UC1234567890123456789013", "updated": 1, "data": null }] }));
        let (subs, unknown) = s.subs();
        assert_eq!((subs.len(), subs[0].hide_words.clone(), unknown), (1, vec!["podcast".to_string()], 1));
    }
}
