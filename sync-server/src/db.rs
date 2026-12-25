//! Ablage: eine Tabelle mit allen Einträgen, je Eintrag gewinnt die neueste Änderung.

use crate::app::SyncRequest;
use rusqlite::{Connection, OptionalExtension, Result, Row, params};
use serde::Serialize;
use serde_json::{Value, value::RawValue};
use std::collections::HashSet;
use std::path::Path;

/// So viele Einträge höchstens je Antwort; der Rest kommt mit der nächsten Anfrage
const PAGE: i64 = 5000;
/// Oder so viele Bytes. Der Container hat 256 MB.
const PAGE_BYTES: usize = 4 << 20;
/// Höchstens so viel zu Änderungen, die nicht gewonnen haben
const LOST_BYTES: usize = 16 << 20;

pub struct Db(pub Connection);

/// Eigener Schlüssel eines Geräts. Alle Schlüssel öffnen denselben Datenbestand.
#[derive(Clone)]
pub struct DeviceKey {
    pub id: i64,
    pub name: String,
    pub hash: String,
    pub limited: bool,
    pub device: Option<String>,
    pub created: i64,
    pub seen: Option<i64>,
}

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS records (
    kind TEXT NOT NULL, key TEXT NOT NULL,
    updated INTEGER NOT NULL, device TEXT NOT NULL,
    data TEXT,               -- JSON, NULL = gelöscht
    seq INTEGER NOT NULL,    -- fortlaufend: was hat sich seit … geändert?
    PRIMARY KEY (kind, key)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS records_seq ON records (seq);
CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, name TEXT NOT NULL, app TEXT NOT NULL, seen INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS positions (device TEXT PRIMARY KEY, seq INTEGER NOT NULL) WITHOUT ROWID; -- höchste Nummer, die ein Gerät bekommen hat
CREATE TABLE IF NOT EXISTS keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE, -- SHA-256, der Schlüssel selbst wird nicht gespeichert
    limited INTEGER NOT NULL,
    device TEXT,               -- eingeschränkte Schlüssel gelten nur für das erste Gerät, das sie benutzt
    created INTEGER NOT NULL, seen INTEGER);
CREATE TABLE IF NOT EXISTS limited (device TEXT PRIMARY KEY) WITHOUT ROWID; -- Geräte, die schon einen eingeschränkten Schlüssel hatten
CREATE TABLE IF NOT EXISTS sessions (hash TEXT PRIMARY KEY, until INTEGER NOT NULL) WITHOUT ROWID; -- „Angemeldet bleiben“
CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);";

/// Ein Eintrag, wie ihn die Geräte bekommen. `data` bleibt Text, siehe `Change`.
#[derive(Serialize)]
pub struct Record {
    pub kind: String,
    pub key: String,
    pub updated: i64,
    pub device: String,
    pub data: Box<RawValue>,
}

fn record(r: &Row) -> Result<(i64, Record)> {
    let data = r.get::<_, Option<String>>(4)?.and_then(|d| RawValue::from_string(d).ok()).unwrap_or_else(|| RawValue::NULL.to_owned());
    Ok((r.get(5)?, Record { kind: r.get(0)?, key: r.get(1)?, updated: r.get(2)?, device: r.get(3)?, data }))
}

pub struct Page {
    pub records: Vec<Record>,
    /// Höchste enthaltene Nummer
    pub last: Option<i64>,
    pub more: bool,
}

/// Antwort auf einen Abgleich
#[derive(Serialize, Default)]
pub struct Answer {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
    pub seq: i64,
    pub more: bool,
    pub changes: Vec<Record>,
    pub web: String,
}

/// Ergebnis von `Db::restore`
#[derive(Debug)]
pub struct Restored {
    pub records: i64,
    /// Namen der Geräteschlüssel, die jetzt gelten
    pub keys: Vec<String>,
    /// Hier liegt der bisherige Stand
    pub before: Option<std::path::PathBuf>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Self::init(Connection::open(path)?)?;
        // Dateien aus Version 0.1 waren noch für alle lesbar
        use std::os::unix::fs::PermissionsExt;
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::set_permissions(format!("{}{end}", path.display()), std::fs::Permissions::from_mode(0o600));
        }
        Ok(db)
    }

    fn init(c: Connection) -> Result<Self> {
        let old: bool = c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'records'", [], |r| r.get(0))?;
        let known: bool = c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'positions'", [], |r| r.get(0))?;
        c.execute_batch(
            &format!("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY; {TABLES}"),
        )?;
        // Kennung der Datenbank, bleibt für immer gleich und steht auch in ihren Sicherungen
        c.execute("INSERT OR IGNORE INTO meta VALUES ('id', lower(hex(randomblob(16))))", [])?;
        c.execute("INSERT OR IGNORE INTO limited SELECT device FROM keys WHERE limited AND device IS NOT NULL", [])?;
        if old && !known {
            // Aus Version 0.4 oder älter: Mehr als alles hat noch kein Gerät bekommen
            c.execute("INSERT INTO positions SELECT id, (SELECT coalesce(max(seq), 0) FROM records) FROM devices", [])?;
        }
        Ok(Self(c))
    }

    /// Vollständige Kopie, auch im laufenden Betrieb. Die Datei `sync.db` allein reicht nicht: Neues steht erst in `sync.db-wal`.
    pub fn backup(&self, to: &Path) -> Result<()> {
        self.0.execute("VACUUM INTO ?1", [to.to_string_lossy()]).map(drop)
    }

    /// Schlüssel, die in `old` gelöscht wurden, gelten auch in der Sicherung `new` nicht mehr. Nur wenn beide
    /// dieselbe Datenbank sind: Eine frisch angelegte kennt die alten Schlüssel gar nicht.
    fn drop_revoked(old: &Connection, new: &Self) -> Result<()> {
        // Sicherungen von vor 0.5.2 haben noch keine Kennung, dann verrät es der Hauptschlüssel
        let marks = |c: &Connection| c.prepare("SELECT name, value FROM meta WHERE name IN ('id', 'key')")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<(String, String)>>>();
        let theirs = marks(&new.0)?;
        if !marks(old)?.iter().any(|m| theirs.contains(m)) {
            return Ok(());
        }
        let given: i64 = old.query_row("SELECT coalesce(max(seq), 0) FROM sqlite_sequence WHERE name = 'keys'", [], |r| r.get(0))?;
        let valid = old.prepare("SELECT hash FROM keys")?.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>>>()?;
        for k in new.keys()?.iter().filter(|k| k.id <= given && !valid.contains(&k.hash)) {
            new.remove_key(k.id)?;
        }
        Ok(())
    }

    /// Sicherung einspielen. Der bisherige Stand bleibt daneben liegen. Zurück kommt, was jetzt gilt.
    pub fn restore(dir: &Path, new: &Path) -> std::result::Result<Restored, String> {
        let path = dir.join("sync.db");
        // Jedes Mal ein eigener Name, sonst ginge beim zweiten Einspielen der ursprüngliche Stand verloren
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let before = (at..).map(|t| dir.join(format!("vor-wiederherstellung-{t}.db"))).find(|p| !p.exists()).unwrap();
        const BROKEN: &str = "Das ist keine Sicherung des Sync-Servers, oder sie ist beschädigt";
        let c = Connection::open(new).map_err(|_| BROKEN)?;
        let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|_| BROKEN)?;
        let records = c.query_row("SELECT count(*) FROM records", [], |r| r.get(0)).map_err(|_| BROKEN)?;
        if ok != "ok" {
            return Err(BROKEN.into());
        }
        // Sicherungen aus alten Versionen haben manche Tabelle noch nicht
        c.execute_batch(TABLES).map_err(|e| e.to_string())?;
        let c = Self(c);
        // Wer „Angemeldet bleiben“ gewählt hatte, meldet sich neu an
        c.end_sessions(None).map_err(|e| e.to_string())?;
        let replaced = path.exists();
        if replaced {
            // Klappt nur, wenn kein Server die Datei offen hat, und räumt die Dateien daneben auf
            let old = Connection::open(&path).map_err(|e| e.to_string())?;
            old.busy_timeout(std::time::Duration::from_secs(1)).map_err(|e| e.to_string())?;
            if let Err(e) = old.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get::<_, String>(0)) && e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) {
                return Err("Der Server läuft noch. Bitte erst anhalten.".into());
            }
            // Ist die alte Datenbank defekt, lässt sich das nicht feststellen. Die Liste der Schlüssel zeigt dann, was gilt.
            let _ = Self::drop_revoked(&old, &c);
            drop(old);
        }
        let keys = c.keys().map_err(|e| e.to_string())?.into_iter().map(|k| k.name).collect();
        c.0.close().map_err(|(_, e)| e.to_string())?;
        if replaced {
            std::fs::rename(&path, &before).map_err(|e| e.to_string())?;
            for end in ["-wal", "-shm"] {
                // Nur noch da, wenn die alte Datenbank defekt war. Zur neuen dürfen sie nicht geraten.
                let _ = std::fs::rename(format!("{}{end}", path.display()), format!("{}{end}", before.display()));
            }
        }
        std::fs::rename(new, &path).map_err(|e| e.to_string())?;
        Ok(Restored { records, keys, before: replaced.then_some(before) })
    }

    /// 256 Bit Zufall
    pub fn random(&self) -> Result<String> {
        self.0.query_row("SELECT lower(hex(randomblob(32)))", [], |r| r.get(0))
    }

    /// Einmal erzeugtes Geheimnis (`key` oder `password`), falls keines vorgegeben ist
    pub fn own(&self, name: &str) -> Result<String> {
        // Das Passwort tippt ein Mensch ab, dafür reichen 128 Bit
        let bytes = if name == "password" { 16 } else { 32 };
        self.0.execute("INSERT OR IGNORE INTO meta VALUES (?1, lower(hex(randomblob(?2))))", params![name, bytes])?;
        self.0.query_row("SELECT value FROM meta WHERE name = ?1", [name], |r| r.get(0))
    }

    pub fn keys(&self) -> Result<Vec<DeviceKey>> {
        self.0.prepare("SELECT id, name, hash, limited, device, created, seen FROM keys ORDER BY id")?
            .query_map([], |r| Ok(DeviceKey { id: r.get(0)?, name: r.get(1)?, hash: r.get(2)?, limited: r.get(3)?, device: r.get(4)?, created: r.get(5)?, seen: r.get(6)? }))?.collect()
    }

    pub fn add_key(&self, name: &str, hash: &str, limited: bool, now: i64) -> Result<()> {
        self.0.execute("INSERT INTO keys (name, hash, limited, created) VALUES (?1, ?2, ?3, ?4)", params![name, hash, limited, now]).map(drop)
    }

    pub fn remove_key(&self, id: i64) -> Result<bool> {
        self.0.execute("DELETE FROM keys WHERE id = ?1", [id]).map(|n| n > 0)
    }

    pub fn use_key(&self, k: &DeviceKey, device: &str, now: i64) -> Result<()> {
        if k.limited && k.device.is_none() {
            self.0.execute("INSERT OR IGNORE INTO limited VALUES (?1)", [device])?;
        }
        self.0.execute("UPDATE keys SET device = coalesce(device, ?2), seen = ?3 WHERE id = ?1", params![k.id, device, now]).map(drop)
    }

    pub fn known_device(&self, id: &str) -> Result<bool> {
        self.0.query_row("SELECT count(*) FROM devices WHERE id = ?1", [id], |r| r.get::<_, i64>(0)).map(|n| n > 0)
    }

    /// Hatte das Gerät schon einmal einen eingeschränkten Schlüssel?
    pub fn was_limited(&self, id: &str) -> Result<bool> {
        self.0.query_row("SELECT count(*) FROM limited WHERE device = ?1", [id], |r| r.get::<_, i64>(0)).map(|n| n > 0)
    }

    pub fn data(&self, kind: &str, key: &str) -> Result<Option<String>> {
        self.0.query_row("SELECT data FROM records WHERE kind = ?1 AND key = ?2 AND data IS NOT NULL", params![kind, key], |r| r.get(0)).optional()
    }

    pub fn keep_session(&self, hash: &str, until: i64, now: i64) -> Result<()> {
        self.0.execute("DELETE FROM sessions WHERE until <= ?1", [now])?;
        self.0.execute("INSERT INTO sessions VALUES (?1, ?2)", params![hash, until]).map(drop)
    }

    pub fn kept_session(&self, hash: &str, now: i64) -> Result<bool> {
        self.0.query_row("SELECT count(*) FROM sessions WHERE hash = ?1 AND until > ?2", params![hash, now], |r| r.get::<_, i64>(0)).map(|n| n > 0)
    }

    /// `None`: alle
    pub fn end_sessions(&self, hash: Option<&str>) -> Result<()> {
        self.0.execute("DELETE FROM sessions WHERE ?1 IS NULL OR hash = ?1", [hash]).map(drop)
    }

    /// Bis wohin kennt das Gerät den Bestand laut dieser Datenbank?
    fn position(c: &Connection, device: &str) -> Result<i64> {
        c.query_row("SELECT seq FROM positions WHERE device = ?1", [device], |r| r.get(0)).optional().map(|s| s.unwrap_or(0))
    }

    /// Nur aus der Liste. Seine Einträge bleiben, die Webseite führt sie unter „Gelöschte Geräte“.
    pub fn remove_device(&self, id: &str) -> Result<bool> {
        self.0.execute("DELETE FROM devices WHERE id = ?1", [id]).map(|n| n > 0)
    }

    /// Von welchem Gerät stammt ein Eintrag?
    pub fn owner(&self, kind: &str, key: &str) -> Result<Option<String>> {
        self.0.query_row("SELECT device FROM records WHERE kind = ?1 AND key = ?2", params![kind, key], |r| r.get(0)).optional()
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        self.0.query_row("SELECT count(*) FROM meta WHERE name = ?1", [name], |r| r.get::<_, i64>(0)).map(|n| n > 0)
    }

    pub fn renew(&self, name: &str) -> Result<String> {
        self.0.execute("DELETE FROM meta WHERE name = ?1", [name])?;
        self.own(name)
    }

    /// `None`: Die Antwort würde zu groß, nichts wurde übernommen
    pub fn exchange(&mut self, r: &SyncRequest, now: i64) -> Result<Option<Answer>> {
        let tx = self.0.transaction()?;
        tx.execute(
            "INSERT INTO devices VALUES (?1, ?2, ?3, ?4) ON CONFLICT (id) DO UPDATE SET name = ?2, app = ?3, seen = ?4",
            params![r.device, r.name, r.app, now],
        )?;
        let mut seq: i64 = tx.query_row("SELECT coalesce(max(seq), 0) FROM records", [], |r| r.get(0))?;
        // Mehr, als diese Datenbank ihm je gegeben hat: Sie wurde gelöscht oder durch eine Sicherung ersetzt.
        // Die Nummern bedeuten dann etwas anderes, der Client soll neu anfangen.
        if r.since > Self::position(&tx, &r.device)? {
            return Ok(Some(Answer { reset: true, ..Default::default() }));
        }
        let (mut lost, mut lost_bytes) = (vec![], 0);
        for c in &r.changes {
            // Vorgehende Uhren dürfen nicht dauerhaft gewinnen
            let updated = c.updated.min(now);
            // Einheitlich geschrieben, damit gleicher Inhalt als gleich gilt. Immer nur einer ausgepackt.
            let data = serde_json::from_str::<Value>(c.data.get()).ok().filter(|d| !d.is_null()).map(|d| d.to_string());
            let old: Option<(i64, Option<String>, String)> =
                tx.query_row("SELECT updated, data, device FROM records WHERE kind = ?1 AND key = ?2", params![c.kind, c.key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            match old {
                Some((_, d, _)) if d == data => {}
                // Verloren: der Client bekommt den gültigen Eintrag, auch wenn er ihn schon einmal hatte
                Some((u, d, _)) if u >= updated => {
                    lost_bytes += d.map_or(0, |d| d.len());
                    if lost_bytes > LOST_BYTES {
                        return Ok(None);
                    }
                    lost.push((c.kind.as_str(), c.key.as_str()));
                }
                _ => {
                    seq += 1;
                    tx.execute("INSERT OR REPLACE INTO records VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![c.kind, c.key, updated, r.device, data, seq])?;
                }
            }
        }
        tx.commit()?;
        let Page { records: mut changes, last, more } = self.since(r.since, PAGE, PAGE_BYTES)?;
        // Eigenes nicht zurückschicken (außer beim ersten Mal)
        if r.since > 0 {
            changes.retain(|c| c.device != r.device);
        }
        let mut there: HashSet<(String, String)> = if lost.is_empty() { HashSet::new() } else { changes.iter().map(|c| (c.kind.clone(), c.key.clone())).collect() };
        for (kind, key) in lost {
            if there.insert((kind.into(), key.into())) {
                changes.push(self.0.query_row("SELECT kind, key, updated, device, data, seq FROM records WHERE kind = ?1 AND key = ?2", params![kind, key], record)?.1);
            }
        }
        let seq = last.unwrap_or(r.since);
        // Nie kleiner: Kommt die Antwort nicht an, fragt das Gerät mit seinem alten Stand weiter
        self.0.execute("INSERT INTO positions VALUES (?1, ?2) ON CONFLICT (device) DO UPDATE SET seq = ?2 WHERE seq < ?2", params![r.device, seq])?;
        Ok(Some(Answer { seq, more, changes, ..Default::default() }))
    }

    /// Alles nach `seq`, bis eine der Grenzen erreicht ist
    pub fn since(&self, seq: i64, limit: i64, max_bytes: usize) -> Result<Page> {
        let mut q = self.0.prepare_cached("SELECT kind, key, updated, device, data, seq FROM records WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
        let mut rows = q.query(params![seq, limit])?;
        let (mut p, mut bytes) = (Page { records: vec![], last: None, more: false }, 0);
        while let Some(r) = rows.next()? {
            let (seq, r) = record(r)?;
            bytes += r.key.len() + r.data.get().len();
            p.records.push(r);
            p.last = Some(seq);
            if bytes >= max_bytes || p.records.len() as i64 == limit {
                p.more = true;
                break;
            }
        }
        Ok(p)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    impl Db {
        pub fn sync(&mut self, r: &SyncRequest, now: i64) -> Result<Value> {
            self.exchange(r, now).map(|a| serde_json::to_value(a.unwrap()).unwrap())
        }
    }

    pub fn db() -> Db {
        Db::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    pub fn req(device: &str, since: i64, changes: Value) -> SyncRequest {
        serde_json::from_str(&json!({ "device": device, "since": since, "changes": changes }).to_string()).unwrap()
    }

    fn change(updated: i64, data: Value) -> Value {
        json!([{ "kind": "video", "key": "v", "updated": updated, "data": data }])
    }

    #[test]
    fn newest_change_wins() {
        let mut d = db();
        let a = d.sync(&req("a", 0, change(100, json!({ "pos": 1 }))), 1000).unwrap();
        assert_eq!(a["seq"], 1);
        d.sync(&req("b", 0, json!([])), 1000).unwrap();
        // b hat eine ältere Änderung: verliert und bekommt den gültigen Stand, obwohl er seq 1 schon kennt
        let b = d.sync(&req("b", 1, change(50, json!({ "pos": 9 }))), 1000).unwrap();
        assert_eq!(b["changes"][0]["data"]["pos"], 1);
        // Neuere gewinnt; a bekommt sie, b nicht noch einmal
        assert!(d.sync(&req("b", 1, change(200, json!({ "pos": 2 }))), 1000).unwrap()["changes"].as_array().unwrap().is_empty());
        let a = d.sync(&req("a", 1, json!([])), 1000).unwrap();
        assert_eq!((a["changes"][0]["data"]["pos"].as_i64(), a["seq"].as_i64()), (Some(2), Some(2)));
    }

    #[test]
    fn deletions_and_clock_ahead() {
        let mut d = db();
        // Uhr geht vor: wird auf die Serverzeit gekürzt, danach gewinnt das Löschen
        d.sync(&req("a", 0, change(999_999, json!({ "pos": 1 }))), 1000).unwrap();
        d.sync(&req("b", 0, change(1500, Value::Null)), 2000).unwrap();
        let a = d.sync(&req("a", 1, json!([])), 2000).unwrap();
        assert_eq!(a["changes"][0]["data"], Value::Null);
        // Gleicher Inhalt erzeugt keine neue Nummer
        assert_eq!(d.sync(&req("b", 2, change(1800, Value::Null)), 2000).unwrap()["seq"], 2);
        assert_eq!(d.sync(&req("a", 77, json!([])), 2000).unwrap()["reset"], true);
    }

    #[test]
    fn large_lists_come_in_pages() {
        let mut d = db();
        let all: Vec<Value> = (0..PAGE + 10).map(|i| json!({ "kind": "video", "key": format!("{i}"), "updated": 5, "data": {} })).collect();
        d.sync(&req("a", 0, json!(all)), 10).unwrap();
        let p1 = d.sync(&req("b", 0, json!([])), 10).unwrap();
        let p2 = d.sync(&req("b", p1["seq"].as_i64().unwrap(), json!([])), 10).unwrap();
        assert_eq!((p1["more"].as_bool(), p2["more"].as_bool()), (Some(true), Some(false)));
        assert_eq!(p1["changes"].as_array().unwrap().len() + p2["changes"].as_array().unwrap().len(), all.len());
    }

    #[test]
    fn huge_records_come_in_small_pages() {
        let mut d = db();
        let big = "x".repeat(60_000);
        for part in 0..2 {
            let some: Vec<Value> = (0..100).map(|i| json!({ "kind": "video", "key": format!("{part}/{i}"), "updated": 5, "data": big })).collect();
            d.sync(&req("a", 0, json!(some)), 10).unwrap();
        }
        let (mut since, mut got, mut pages) = (0, 0, 0);
        loop {
            let p = d.sync(&req("b", since, json!([])), 10).unwrap();
            assert!(p.to_string().len() < PAGE_BYTES + 200_000);
            (since, got, pages) = (p["seq"].as_i64().unwrap(), got + p["changes"].as_array().unwrap().len(), pages + 1);
            if p["more"] == false {
                break;
            }
        }
        assert_eq!((got, pages), (200, 3));
        // Überholte Änderungen holen nicht beliebig viel zurück, und es wird dann nichts übernommen
        let many: Vec<Value> = (0..300).map(|i| json!({ "kind": "video", "key": format!("0/{}", i % 100), "updated": 1, "data": 1 })).chain([json!({ "kind": "video", "key": "neu", "updated": 5, "data": 1 })]).collect();
        assert!(d.exchange(&req("b", 0, json!(many)), 10).unwrap().is_none());
        assert!(d.owner("video", "neu").unwrap().is_none());
    }

    #[test]
    fn spelling_does_not_matter() {
        let mut d = db();
        let send = |d: &mut Db, data: &str| d.sync(&serde_json::from_str(&format!(r#"{{"device":"a","changes":[{{"kind":"video","key":"v","updated":5,"data":{data}}}]}}"#)).unwrap(), 10).unwrap()["seq"].as_i64();
        assert_eq!((send(&mut d, r#"{"a":1,"b":2}"#), send(&mut d, r#"{ "b": 2, "a": 1 }"#)), (Some(1), Some(1)));
    }

    #[test]
    fn restored_backup_leaves_no_gaps() {
        let dir = std::env::temp_dir().join(format!("hyp-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let many = |name: &str, n: i64| json!((0..n).map(|i| json!({ "kind": "video", "key": format!("{name}{i}"), "updated": 5, "data": { "n": i } })).collect::<Vec<_>>());
        let mut d = Db::open(&dir.join("sync.db")).unwrap();
        d.sync(&req("pc", 0, many("alt", 10)), 10).unwrap();
        d.backup(&dir.join("kopie")).unwrap();
        d.sync(&req("pc", 10, many("neu", 5)), 10).unwrap();
        assert_eq!(d.sync(&req("handy", 0, json!([])), 10).unwrap()["seq"], 15);
        assert!(Db::restore(&dir, &dir.join("kopie")).unwrap_err().contains("läuft noch"));
        drop(d);
        std::fs::write(dir.join("unsinn"), "keine Datenbank, nur etwas Text").unwrap();
        assert!(Db::restore(&dir, &dir.join("unsinn")).unwrap_err().contains("keine Sicherung"));
        std::fs::copy(dir.join("kopie"), dir.join("kopie2")).unwrap();
        let (one, two) = (Db::restore(&dir, &dir.join("kopie")).unwrap(), Db::restore(&dir, &dir.join("kopie2")).unwrap());
        assert_eq!((one.records, two.records), (10, 10));
        // Auch nach dem zweiten Mal ist der ursprüngliche Stand noch da
        assert_ne!(one.before, two.before);
        let first = Connection::open(one.before.unwrap()).unwrap();
        assert_eq!(first.query_row("SELECT count(*) FROM records", [], |r| r.get::<_, i64>(0)), Ok(15));
        drop(first);
        let mut d = Db::open(&dir.join("sync.db")).unwrap();
        // Der PC kommt zuerst und schickt mehr, als vorher da war
        assert_eq!(d.sync(&req("pc", 15, json!([])), 10).unwrap()["reset"], true);
        d.sync(&req("pc", 0, many("danach", 8)), 10).unwrap();
        // Das Handy steht bei 15, die Datenbank bei 18: trotzdem neu anfangen
        assert_eq!(d.sync(&req("handy", 15, json!([])), 10).unwrap()["reset"], true);
        assert_eq!(d.sync(&req("handy", 0, json!([])), 10).unwrap()["changes"].as_array().unwrap().len(), 18);
        assert!(d.sync(&req("handy", 18, json!([])), 10).unwrap()["reset"].is_null());
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_does_not_bring_back_revoked_access() {
        let dir = std::env::temp_dir().join(format!("hyp-revoked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = Db::open(&dir.join("sync.db")).unwrap();
        d.own("key").unwrap();
        d.add_key("bleibt", "h1", true, 1).unwrap();
        d.add_key("verloren", "h2", false, 1).unwrap();
        d.keep_session("s", 1000, 1).unwrap();
        for copy in ["kopie", "kopie2"] {
            d.backup(&dir.join(copy)).unwrap();
        }
        d.remove_key(2).unwrap();
        // Auch ein neuer Hauptschlüssel ändert nichts daran, welche Datenbank es ist
        d.renew("key").unwrap();
        drop(d);
        assert_eq!(Db::restore(&dir, &dir.join("kopie")).unwrap().keys, ["bleibt"]);
        let d = Db::open(&dir.join("sync.db")).unwrap();
        assert!(!d.kept_session("s", 1).unwrap());
        drop(d);
        // Leere, neue Datenbank: Sie weiß nichts über alte Schlüssel, also gelten die aus der Sicherung
        std::fs::remove_file(dir.join("sync.db")).unwrap();
        Db::open(&dir.join("sync.db")).unwrap().own("key").unwrap();
        assert_eq!(Db::restore(&dir, &dir.join("kopie2")).unwrap().keys, ["bleibt", "verloren"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn update_from_0_4_keeps_devices_in_step() {
        let mut d = db();
        d.sync(&req("a", 0, change(5, json!({}))), 10).unwrap();
        d.0.execute_batch("DROP TABLE positions").unwrap();
        let mut d = Db::init(d.0).unwrap();
        assert!(d.sync(&req("a", 1, json!([])), 10).unwrap()["reset"].is_null());
        // Entfernt und wieder da: kein Grund, neu anzufangen
        d.remove_device("a").unwrap();
        assert!(d.sync(&req("a", 1, json!([])), 10).unwrap()["reset"].is_null());
    }

    include!("../testfaelle.rs");

    #[test]
    fn shared_cases() {
        for (name, steps) in cases("server") {
            let mut d = db();
            for (i, s) in steps.iter().enumerate() {
                let got = d.sync(&serde_json::from_str(&s["anfrage"].to_string()).unwrap(), s["zeit"].as_i64().unwrap()).unwrap();
                assert!(matches(&s["antwort"], &got), "{name}, Schritt {}: {got}", i + 1);
            }
        }
    }

    #[test]
    fn key_is_stable() {
        let d = db();
        let k = d.own("key").unwrap();
        assert_eq!((k.len(), d.own("key").unwrap()), (64, k));
    }
}
