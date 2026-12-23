//! Zahlen für die Webseite, aus den Einträgen berechnet.

use crate::db::Db;
use rusqlite::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const DAY: i64 = 86_400;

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

/// `tz`: Minuten, die zur UTC-Zeit dazukommen
pub fn build(db: &Db, tz: i64, now_ms: i64) -> Result<Value> {
    let mut devices: Vec<(String, Value)> = db
        .0
        .prepare("SELECT id, name, app, seen FROM devices ORDER BY seen DESC")?
        .query_map([], |r| Ok((r.get(0)?, json!({ "name": r.get::<_, String>(1)?, "app": r.get::<_, String>(2)?, "seen": r.get::<_, i64>(3)? / 1000 }))))?
        .collect::<Result<_>>()?;
    let names: HashMap<String, String> = devices.iter().map(|(id, d)| (id.clone(), text(d, "name").to_string())).collect();

    let (mut removed, mut skipped, mut marked, mut watched, mut bytes, mut stream_bytes) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut downloads, mut streams, mut subs, mut seen, mut later) = (0u64, 0u64, 0, 0, 0);
    let mut cats: BTreeMap<String, f64> = BTreeMap::new();
    let mut per_device: HashMap<String, u64> = HashMap::new();
    let today = (now_ms / 1000 + tz * 60).div_euclid(DAY);
    let mut days = vec![0u64; 30];
    let (mut recent, mut started) = (vec![], vec![]);

    let mut q = db.0.prepare("SELECT kind, device, data, key FROM records WHERE data IS NOT NULL")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (kind, device): (String, String) = (r.get(0)?, r.get(1)?);
        let Ok(d) = serde_json::from_str::<Value>(&r.get::<_, String>(2)?) else { continue };
        let at = num(&d, "timestamp") as i64;
        let key: String = r.get(3)?;
        let mut video = |what: &str| {
            *per_device.entry(device.clone()).or_default() += 1;
            if let Ok(back) = usize::try_from(today - (at + tz * 60).div_euclid(DAY))
                && back < days.len()
            {
                days[29 - back] += 1;
            }
            recent.push(json!({ "at": at, "title": text(&d, "title"), "url": text(&d, "url"), "what": what, "device": names.get(&device), "key": key,
                "duration": num(&d, "duration"), "watched": num(&d, "watched"), "bytes": num(&d, "bytes"), "segments": if d["sponsorblock"] == true { d["segments"].clone() } else { json!([]) } }));
        };
        match kind.as_str() {
            "download" => {
                downloads += 1;
                bytes += num(&d, "bytes");
                video("Geladen");
            }
            "stream" => {
                streams += 1;
                watched += num(&d, "watched");
                stream_bytes += num(&d, "bytes");
                video("Gestreamt");
            }
            "video" if d["watched"] == true => seen += 1,
            "video" => started.push(json!({ "at": num(&d, "at"), "title": text(&d, "title"), "pos": num(&d, "pos"), "dur": num(&d, "dur"), "url": text(&d, "url") })),
            "sub" => subs += 1,
            "later" => later += 1,
            // Geräte, die nur Summen führen
            "totals" => {
                downloads += num(&d, "videos") as u64;
                bytes += num(&d, "bytes");
                removed += num(&d, "saved");
                *per_device.entry(device.clone()).or_default() += num(&d, "videos") as u64;
                for (c, s) in d["by_category"].as_object().into_iter().flatten() {
                    *cats.entry(c.clone()).or_default() += s.as_f64().unwrap_or(0.0);
                }
            }
            _ => {}
        }
        if kind == "sponsor" || (kind == "stream" && d["sponsorblock"] == true) {
            *if kind == "stream" { &mut skipped } else { &mut removed } += seconds(&d, "Remove");
            marked += seconds(&d, "Mark");
            for s in d["segments"].as_array().into_iter().flatten() {
                *cats.entry(text(s, "category").to_string()).or_default() += num(s, "end") - num(s, "start");
            }
        }
    }
    for list in [&mut recent, &mut started] {
        list.sort_by(|a, b| num(b, "at").total_cmp(&num(a, "at")));
        list.truncate(15);
    }
    for v in &mut recent {
        // Was bei einem Download geschnitten wurde, steht samt Originallänge in einem eigenen Eintrag
        if v["what"] == "Geladen"
            && let Some(s) = db.data("sponsor", text(v, "key"))?.and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            v["segments"] = s["segments"].clone();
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
    for (id, d) in &mut devices {
        d["videos"] = json!(per_device.get(id).copied().unwrap_or(0));
    }
    let mut cats: Vec<_> = cats.into_iter().collect();
    cats.sort_by(|a, b| b.1.total_cmp(&a.1));
    let size: i64 = db.0.query_row("SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()", [], |r| r.get(0))?;
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"), "db_bytes": size,
        "saved": removed + skipped + marked, "removed": removed, "skipped": skipped, "marked": marked,
        "watched": watched, "downloads": downloads, "streams": streams, "bytes": bytes, "stream_bytes": stream_bytes,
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
        let o = build(&d, 60, now * 1000).unwrap();
        assert_eq!((o["removed"].as_f64(), o["skipped"].as_f64(), o["marked"].as_f64(), o["saved"].as_f64()), (Some(23.0), Some(7.0), Some(5.0), Some(35.0)));
        assert_eq!((o["downloads"].as_u64(), o["bytes"].as_f64(), o["seen"].as_u64()), (Some(4), Some(150.0), Some(1)));
        assert_eq!((o["days"][29].as_u64(), o["days"][27].as_u64()), (Some(1), Some(1)));
        assert_eq!(o["categories"][0][0], "sponsor");
        let (a, b) = (&o["recent"][0], &o["recent"][1]);
        assert_eq!((a["duration"].as_f64(), a["removed"].as_f64(), a["marked"].as_f64(), a["url"].as_str()), (Some(100.0), Some(15.0), Some(5.0), Some("https://x")));
        assert_eq!((b["watched"].as_f64(), b["removed"].as_f64(), b["cats"]["sponsor"].as_f64()), (Some(60.0), Some(7.0), Some(7.0)));
        assert!(a["segments"].is_null());
    }
}
