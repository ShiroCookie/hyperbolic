//! Abgleich mit dem Sync-Server, siehe sync-server/PROTOKOLL.md. Alles nur im Speicher:
//! Nach einem Neustart kommt der Stand komplett vom Server.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Wie in Hyperbolic: ab hier gilt ein Video als gesehen, davor merkt es sich nichts
const WATCHED_AT: f64 = 0.9;
const MIN_POS: f64 = 10.0;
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

impl State {
    fn merge(&mut self, reply: &Value) {
        for c in reply["changes"].as_array().into_iter().flatten() {
            let (Some(kind @ ("video" | "later")), Some(key), Some(updated)) = (c["kind"].as_str(), c["key"].as_str(), c["updated"].as_i64()) else { continue };
            let id = (kind.to_string(), key.to_string());
            // Eine eigene, noch nicht gesendete und neuere Änderung bleibt
            if self.entries.get(&id).is_none_or(|e| !e.unsent || e.updated <= updated) {
                self.entries.insert(id, Entry { updated, data: c["data"].clone(), unsent: false });
            }
        }
    }

    fn progress(&mut self, id: &str, title: &str, pos: f64, dur: f64, now: i64) -> bool {
        let key = ("video".to_string(), link(id));
        let old = self.entries.get(&key);
        if pos < MIN_POS || dur <= 0.0 || old.is_some_and(|e| e.data["watched"] == true) {
            return false;
        }
        let data = if pos / dur >= WATCHED_AT {
            json!({ "url": link(id), "title": title, "watched": true })
        } else {
            json!({ "url": link(id), "title": title, "watched": false, "pos": pos, "dur": dur, "at": now / 1000 })
        };
        let updated = now.max(old.map_or(0, |e| e.updated + 1));
        self.entries.insert(key, Entry { updated, data, unsent: true });
        true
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
        let show = |l: Vec<&Entry>| l.into_iter().take(50).map(|e| e.data.clone()).collect::<Vec<_>>();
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
            let (request, sent) = {
                let s = self.state();
                // Erst holen, dann schicken
                let sent: Vec<_> = s.entries.iter().filter(|(_, e)| s.joined && e.unsent).take(500).map(|(k, e)| (k.clone(), e.updated)).collect();
                let changes: Vec<_> = sent.iter().map(|(k, u)| json!({ "kind": k.0, "key": k.1, "updated": u, "data": s.entries[k].data })).collect();
                (json!({ "device": "hyperbolic-player", "name": "Webplayer", "app": concat!("Hyperbolic Player ", env!("CARGO_PKG_VERSION")), "since": s.since, "changes": changes }), sent)
            };
            let r = self.client.post(format!("{url}/api/sync")).bearer_auth(key).body(request.to_string()).send().await.map_err(|_| "Sync-Server nicht erreichbar (oder Schlüssel falsch, wenn er still ist)")?;
            if !r.status().is_success() {
                return Err(if r.status() == 401 { "Der Zugangsschlüssel stimmt nicht".into() } else { format!("Sync-Server antwortet mit {}", r.status()) });
            }
            let reply: Value = r.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("Sync-Server antwortet unverständlich")?;
            let seq = reply["seq"].as_i64().ok_or("Das ist kein Sync-Server")?;
            let mut s = self.state();
            if reply["reset"] == true {
                // Neue, leere Datenbank: noch einmal von vorn beitreten
                (s.since, s.joined) = (0, false);
                continue;
            }
            for (k, updated) in sent {
                if let Some(e) = s.entries.get_mut(&k).filter(|e| e.updated == updated) {
                    e.unsent = false;
                }
            }
            s.merge(&reply);
            s.since = seq;
            if reply["more"] == true {
                continue;
            }
            s.joined = true;
            if !s.entries.values().any(|e| e.unsent) {
                return Ok(());
            }
        }
        Err("Der Abgleich wird nicht fertig".into())
    }

    /// Stelle merken; `true` = es gibt etwas zu schicken
    pub fn progress(&self, id: &str, title: &str, pos: f64, dur: f64) -> bool {
        self.enabled() && self.state().progress(id, title, pos, dur, now_ms())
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

    fn incoming(updated: i64, data: Value) -> Value {
        json!({ "changes": [{ "kind": "video", "key": link(ID), "updated": updated, "data": data }] })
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
    }
}
