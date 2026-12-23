//! Neue Videos der Abos aus YouTubes öffentlichen Feeds (die 15 neuesten je Kanal, ohne Anmeldung).

use reqwest::Client;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(20 * 60);
/// Nach einem Fehler nicht bei jedem Aufruf neu fragen
const RETRY: Duration = Duration::from_secs(120);
const PARALLEL: usize = 6;
const SHOWN: usize = 300;

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub published: String,
}

pub struct Sub {
    pub channel: String,
    pub name: String,
    pub hide_words: Vec<String>,
}

struct Channel {
    items: Vec<Item>,
    next: Instant,
}

pub struct Feeds {
    client: Client,
    channels: Mutex<HashMap<String, Channel>>,
    running: Arc<tokio::sync::Mutex<()>>,
}

pub fn channel_id(s: &str) -> Option<&str> {
    (s.len() == 24 && s.starts_with("UC") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))).then_some(s)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

fn parse(xml: &str) -> Vec<Item> {
    let tag = |s: &str, name: &str| Some(s.split_once(&format!("<{name}>"))?.1.split_once("</")?.0.trim().to_string());
    xml.split("<entry>").skip(1).filter_map(|e| {
        Some(Item { id: crate::video::youtube_id(&tag(e, "yt:videoId")?)?, title: unescape(&tag(e, "title")?), published: tag(e, "published")? })
    }).collect()
}

impl Feeds {
    pub fn new() -> Self {
        let client = Client::builder().timeout(Duration::from_secs(10)).build().expect("HTTP-Client");
        Self { client, channels: Default::default(), running: Default::default() }
    }

    fn channels(&self) -> MutexGuard<'_, HashMap<String, Channel>> {
        self.channels.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fällige Kanäle neu holen. Läuft das schon, passiert nichts.
    pub async fn refresh(self: Arc<Self>, subs: Vec<String>) {
        let Ok(_one) = self.running.clone().try_lock_owned() else { return };
        let due: Vec<String> = {
            let mut known = self.channels();
            known.retain(|c, _| subs.contains(c));
            subs.into_iter().filter(|c| known.get(c).is_none_or(|k| k.next <= Instant::now())).collect()
        };
        let slots = Arc::new(tokio::sync::Semaphore::new(PARALLEL));
        let mut jobs = tokio::task::JoinSet::new();
        for c in due {
            let (me, slots) = (self.clone(), slots.clone());
            jobs.spawn(async move {
                let _slot = slots.acquire().await;
                // UULF: nur normale Videos, keine Shorts und Livestreams. Fehlt diese Liste, der ganze Kanal.
                let mut found = me.fetch(&format!("playlist_id=UULF{}", &c[2..])).await;
                if found.is_none() {
                    found = me.fetch(&format!("channel_id={c}")).await;
                }
                let mut known = me.channels();
                let entry = known.entry(c).or_insert(Channel { items: vec![], next: Instant::now() });
                entry.next = Instant::now() + if found.is_some() { FRESH } else { RETRY };
                if let Some(items) = found {
                    entry.items = items;
                }
            });
        }
        jobs.join_all().await;
    }

    async fn fetch(&self, query: &str) -> Option<Vec<Item>> {
        let r = self.client.get(format!("https://www.youtube.com/feeds/videos.xml?{query}")).send().await.ok()?.error_for_status().ok()?;
        Some(parse(&r.text().await.ok()?))
    }

    /// Neueste zuerst. `true` = es fehlen noch Kanäle.
    pub fn list(&self, subs: &[Sub], watched: &HashSet<String>) -> (Vec<Value>, bool) {
        let known = self.channels();
        let mut all: Vec<(&Item, &Sub)> = subs.iter().filter_map(|s| Some((s, known.get(&s.channel)?))).flat_map(|(s, c)| c.items.iter().map(move |i| (i, s)))
            .filter(|(i, s)| { let t = i.title.to_lowercase(); !s.hide_words.iter().any(|w| t.contains(w)) }).collect();
        // Einheitliche Schreibweise der Zeit, sie sortiert sich also als Text
        all.sort_by(|a, b| b.0.published.cmp(&a.0.published));
        let mut seen = HashSet::new();
        let list = all.into_iter().filter(|(i, _)| seen.insert(&i.id)).take(SHOWN)
            .map(|(i, s)| json!({ "id": i.id, "title": i.title, "channel": s.name, "channel_id": s.channel, "published": i.published, "watched": watched.contains(&i.id) })).collect();
        (list, subs.iter().any(|s| !known.contains_key(&s.channel)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_filters() {
        let e = |id: &str, t: &str, d: &str| format!("<entry><id>x</id><yt:videoId>{id}</yt:videoId><title>{t}</title><published>{d}</published><media:title>falsch</media:title></entry>");
        let xml = format!("<feed><title>Kanal</title>{}{}{}", e("aaaaaaaaaaa", "A &amp;lt; &quot;B&quot;", "2026-01-01T00:00:00+00:00"), e("../../etc", "böse", "2026-01-03T00:00:00+00:00"), e("bbbbbbbbbbb", "Mein PODCAST 3", "2026-01-02T00:00:00+00:00"));
        let items = parse(&xml);
        assert_eq!((items.len(), items[0].title.as_str()), (2, "A &lt; \"B\""));
        let f = Feeds::new();
        let channel = "UC1234567890123456789012".to_string();
        f.channels().insert(channel.clone(), Channel { items, next: Instant::now() });
        let sub = |w: &[&str]| [Sub { channel: channel.clone(), name: "K".into(), hide_words: w.iter().map(|w| w.to_string()).collect() }];
        let ids = |w: &[&str]| f.list(&sub(w), &HashSet::from(["aaaaaaaaaaa".into()])).0.iter().map(|v| (v["id"].as_str().unwrap().to_string(), v["watched"] == true)).collect::<Vec<_>>();
        assert_eq!(ids(&[]), [("bbbbbbbbbbb".into(), false), ("aaaaaaaaaaa".into(), true)]);
        assert_eq!(ids(&["podcast"]), [("aaaaaaaaaaa".into(), true)]);
        assert!(channel_id("UC/../?x=9012345678901234").is_none() && channel_id(&channel).is_some());
    }
}
