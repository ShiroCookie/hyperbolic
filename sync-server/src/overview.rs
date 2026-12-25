//! Zahlen für die Webseite, aus den Einträgen berechnet.

use crate::db::Db;
use rusqlite::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const DAY: i64 = 86_400;
/// So viele Videos zeigt jede Liste
const SHOWN: usize = 15;
/// Sammelt, was von Geräten stammt, die nicht mehr in der Liste stehen
const GONE: &str = "removed";

fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// Dauer der Segmente mit dieser Aktion; Überlappungen zählen einmal
fn seconds(data: &Value, action: &str) -> f64 {
    let mut iv: Vec<(f64, f64)> = data["segments"].as_array().into_iter().flatten().filter(|s| s["action"] == action).map(|s| (num(s, "start"), num(s, "end"))).collect();
    iv.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut total, mut until) = (0.0, f64::MIN);
    for (s, e) in iv {
        total += (e - s.max(until)).max(0.0);
        until = until.max(e);
    }
    total
}

/// Nur, was gezählt wird; mehr als ein paar Dutzend Segmente hat kein Video
fn slim(segments: &Value) -> Value {
    segments.as_array().into_iter().flatten().filter(|s| s["category"].is_string()).take(500)
        .map(|s| json!({ "category": text(s, "category"), "action": text(s, "action"), "start": num(s, "start"), "end": num(s, "end") })).collect()
}

/// Einreihen und nur die neuesten behalten, damit die Liste auch bei großen Beständen klein bleibt
fn keep_newest(list: &mut Vec<Value>, v: Value) {
    list.push(v);
    if list.len() >= SHOWN * 4 {
        newest(list);
    }
}

fn newest(list: &mut Vec<Value>) {
    list.sort_by(|a, b| num(b, "at").total_cmp(&num(a, "at")));
    list.truncate(SHOWN);
}

/// Was auf einem Gerät passiert ist
#[derive(Default)]
struct Stats {
    downloads: u64,
    streams: u64,
    bytes: f64,
    stream_bytes: f64,
    watched: f64,
    removed: f64,
    skipped: f64,
    marked: f64,
}

/// Version und, im Image, der Stand des Quelltexts
fn version() -> String {
    let build = std::env::var("BUILD").ok().filter(|b| !b.is_empty()).map(|b| format!(" ({b})")).unwrap_or_default();
    format!("{}{build}", env!("CARGO_PKG_VERSION"))
}

/// `tz`: Minuten, die zur UTC-Zeit dazukommen. `only`: Statistik nur dieses Geräts; Abos, Gesehenes und Gemerktes gelten für alle.
pub fn build(db: &Db, tz: i64, only: Option<&str>, now_ms: i64) -> Result<Value> {
    let mut devices: Vec<(String, Value)> = db
        .0
        .prepare("SELECT id, name, app, seen FROM devices ORDER BY seen DESC")?
        .query_map([], |r| Ok((r.get(0)?, json!({ "name": r.get::<_, String>(1)?, "app": r.get::<_, String>(2)?, "seen": r.get::<_, i64>(3)? / 1000 }))))?
        .collect::<Result<_>>()?;
    let names: HashMap<String, String> = devices.iter().map(|(id, d)| (id.clone(), text(d, "name").to_string())).collect();

    let (mut subs, mut seen, mut later) = (0, 0, 0);
    let mut cats: BTreeMap<String, f64> = BTreeMap::new();
    let mut per_device: HashMap<String, Stats> = HashMap::new();
    let today = (now_ms / 1000 + tz * 60).div_euclid(DAY);
    let mut days = vec![0u64; 30];
    let (mut recent, mut started) = (vec![], vec![]);

    let mut q = db.0.prepare("SELECT kind, device, data, key FROM records WHERE data IS NOT NULL")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (kind, mut device): (String, String) = (r.get(0)?, r.get(1)?);
        if !names.contains_key(&device) {
            device = GONE.into();
        }
        let Ok(d) = serde_json::from_str::<Value>(&r.get::<_, String>(2)?) else { continue };
        let at = num(&d, "timestamp") as i64;
        let shown = only.is_none_or(|o| o == device);
        let key: String = r.get(3)?;
        let mut video = |what: &str| {
            if !shown {
                return;
            }
            if let Ok(back) = usize::try_from(today - (at + tz * 60).div_euclid(DAY))
                && back < days.len()
            {
                days[29 - back] += 1;
            }
            keep_newest(&mut recent, json!({ "at": at, "title": text(&d, "title"), "url": text(&d, "url"), "what": what, "device": names.get(&device).map_or("Gelöschtes Gerät", |n| n.as_str()), "key": key,
                "duration": num(&d, "duration"), "watched": num(&d, "watched"), "bytes": num(&d, "bytes"), "segments": if d["sponsorblock"] == true { slim(&d["segments"]) } else { json!([]) } }));
        };
        match kind.as_str() {
            "download" => {
                let s = per_device.entry(device.clone()).or_default();
                s.downloads += 1;
                s.bytes += num(&d, "bytes");
                video("Geladen");
            }
            "stream" => {
                let s = per_device.entry(device.clone()).or_default();
                s.streams += 1;
                s.watched += num(&d, "watched");
                s.stream_bytes += num(&d, "bytes");
                video("Gestreamt");
            }
            "video" if d["watched"] == true => seen += 1,
            "video" => keep_newest(&mut started, json!({ "at": num(&d, "at"), "title": text(&d, "title"), "pos": num(&d, "pos"), "dur": num(&d, "dur"), "url": text(&d, "url") })),
            "sub" => subs += 1,
            "later" => later += 1,
            // Geräte, die nur Summen führen
            "totals" => {
                let s = per_device.entry(device.clone()).or_default();
                s.downloads += num(&d, "videos") as u64;
                s.bytes += num(&d, "bytes");
                s.removed += num(&d, "saved");
                for (c, s) in d["by_category"].as_object().into_iter().flatten().filter(|_| shown) {
                    *cats.entry(c.clone()).or_default() += s.as_f64().unwrap_or(0.0);
                }
            }
            _ => {}
        }
        if kind == "sponsor" || (kind == "stream" && d["sponsorblock"] == true) {
            let s = per_device.entry(device.clone()).or_default();
            *if kind == "stream" { &mut s.skipped } else { &mut s.removed } += seconds(&d, "Remove");
            s.marked += seconds(&d, "Mark");
            for s in d["segments"].as_array().into_iter().flatten().filter(|_| shown) {
                *cats.entry(text(s, "category").to_string()).or_default() += num(s, "end") - num(s, "start");
            }
        }
    }
    for list in [&mut recent, &mut started] {
        newest(list);
    }
    for v in &mut recent {
        // Was bei einem Download geschnitten wurde, steht samt Originallänge in einem eigenen Eintrag
        if v["what"] == "Geladen"
            && let Some(s) = db.data("sponsor", text(v, "key"))?.and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            v["segments"] = slim(&s["segments"]);
            for k in ["duration", "url"] {
                if !s[k].is_null() {
                    v[k] = s[k].clone();
                }
            }
        }
        let mut cats: BTreeMap<&str, f64> = BTreeMap::new();
        for s in v["segments"].as_array().into_iter().flatten().filter(|s| s["action"] == "Remove") {
            *cats.entry(text(s, "category")).or_default() += num(s, "end") - num(s, "start");
        }
        let cats = json!(cats);
        (v["removed"], v["marked"], v["cats"]) = (json!(seconds(v, "Remove")), json!(seconds(v, "Mark")), cats);
        v.as_object_mut().map(|v| (v.remove("segments"), v.remove("key")));
    }
    if per_device.contains_key(GONE) {
        devices.push((GONE.into(), json!({ "name": "Gelöschte Geräte", "app": "", "seen": 0, "gone": true })));
    }
    for (id, d) in &mut devices {
        let none = Stats::default();
        let s = per_device.get(id).unwrap_or(&none);
        (d["id"], d["downloads"], d["streams"], d["bytes"], d["stream_bytes"]) = (json!(id), json!(s.downloads), json!(s.streams), json!(s.bytes), json!(s.stream_bytes));
        (d["watched"], d["removed"], d["skipped"], d["marked"]) = (json!(s.watched), json!(s.removed), json!(s.skipped), json!(s.marked));
    }
    let all = || per_device.iter().filter(|(id, _)| only.is_none_or(|o| o == *id)).map(|(_, s)| s);
    let sum = |f: fn(&Stats) -> f64| all().map(f).sum::<f64>();
    let count = |f: fn(&Stats) -> u64| all().map(f).sum::<u64>();
    let (removed, skipped, marked) = (sum(|s| s.removed), sum(|s| s.skipped), sum(|s| s.marked));
    let mut cats: Vec<_> = cats.into_iter().collect();
    cats.sort_by(|a, b| b.1.total_cmp(&a.1));
    let size: i64 = db.0.query_row("SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()", [], |r| r.get(0))?;
    Ok(json!({
        "version": version(), "db_bytes": size,
        "saved": removed + skipped + marked, "removed": removed, "skipped": skipped, "marked": marked,
        "watched": sum(|s| s.watched), "downloads": count(|s| s.downloads), "streams": count(|s| s.streams), "bytes": sum(|s| s.bytes), "stream_bytes": sum(|s| s.stream_bytes),
        "subs": subs, "seen": seen, "later": later,
        "categories": cats, "days": days, "today": today * DAY,
        "devices": devices.into_iter().map(|d| d.1).collect::<Vec<_>>(), "recent": recent, "started": started,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::{db, req};

    #[test]
    fn numbers_add_up() {
        let now = 1_800_000_000_i64;
        let seg = |a: f64, b: f64, action: &str| json!({ "category": "sponsor", "start": a, "end": b, "action": action });
        let mut d = db();
        d.sync(
            &req("pc", 0, json!([
                { "kind": "download", "key": "1", "updated": 1, "data": { "timestamp": now, "title": "A", "bytes": 100, "duration": 85 } },
                { "kind": "sponsor", "key": "1", "updated": 1, "data": { "url": "https://x", "duration": 100, "segments": [seg(0.0, 10.0, "Remove"), seg(5.0, 15.0, "Remove"), seg(20.0, 25.0, "Mark")] } },
                { "kind": "stream", "key": "1", "updated": 1, "data": { "timestamp": now - 2 * DAY, "watched": 60, "sponsorblock": true, "segments": [seg(0.0, 7.0, "Remove")] } },
                { "kind": "video", "key": "x", "updated": 1, "data": { "watched": true } },
                { "kind": "video", "key": "y", "updated": 1, "data": null },
            ])),
            now * 1000,
        )
        .unwrap();
        d.sync(&req("handy", 0, json!([{ "kind": "totals", "key": "handy", "updated": 1, "data": { "videos": 3, "bytes": 50, "saved": 8, "by_category": { "intro": 8 } } }])), now * 1000).unwrap();
        let o = build(&d, 60, None, now * 1000).unwrap();
        assert_eq!((o["removed"].as_f64(), o["skipped"].as_f64(), o["marked"].as_f64(), o["saved"].as_f64()), (Some(23.0), Some(7.0), Some(5.0), Some(35.0)));
        assert_eq!((o["downloads"].as_u64(), o["bytes"].as_f64(), o["seen"].as_u64()), (Some(4), Some(150.0), Some(1)));
        assert_eq!((o["days"][29].as_u64(), o["days"][27].as_u64()), (Some(1), Some(1)));
        assert_eq!(o["categories"][0][0], "sponsor");
        let (a, b) = (&o["recent"][0], &o["recent"][1]);
        assert_eq!((a["duration"].as_f64(), a["removed"].as_f64(), a["marked"].as_f64(), a["url"].as_str()), (Some(100.0), Some(15.0), Some(5.0), Some("https://x")));
        assert_eq!((b["watched"].as_f64(), b["removed"].as_f64(), b["cats"]["sponsor"].as_f64()), (Some(60.0), Some(7.0), Some(7.0)));
        assert!(a["segments"].is_null());
        // Je Gerät, und gefiltert
        let handy = o["devices"].as_array().unwrap().iter().find(|d| d["id"] == "handy").unwrap();
        assert_eq!((handy["downloads"].as_u64(), handy["removed"].as_f64(), handy["streams"].as_u64()), (Some(3), Some(8.0), Some(0)));
        let h = build(&d, 60, Some("handy"), now * 1000).unwrap();
        assert_eq!((h["downloads"].as_u64(), h["saved"].as_f64(), h["seen"].as_u64(), h["recent"].as_array().unwrap().len()), (Some(3), Some(8.0), Some(1), 0));
        assert_eq!((h["categories"].as_array().unwrap().len(), h["days"][29].as_u64(), h["devices"].as_array().unwrap().len()), (1, Some(0), 2));
        let p = build(&d, 60, Some("pc"), now * 1000).unwrap();
        assert_eq!((p["downloads"].as_u64(), p["saved"].as_f64(), p["recent"].as_array().unwrap().len()), (Some(1), Some(27.0), 2));
    }
}
