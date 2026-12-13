//! SQLite history store (same file, schema and checksums as Pastry 1.0) with retention.
use rusqlite::{params, Connection, OptionalExtension};

use crate::ffi::checksum;

pub const THUMB_UTI: &str = "com.manavchordia.pastry.thumbnail"; // PNG preview stored next to a copied image *file* (never pasted back)
pub const T_STRING: &str = "public.utf8-plain-text";
pub const T_RTF: &str = "public.rtf";
pub const T_HTML: &str = "public.html";
pub const T_PNG: &str = "public.png";
pub const T_TIFF: &str = "public.tiff";
pub const T_FILE_URL: &str = "public.file-url";

pub type Flavors = Vec<(String, Vec<u8>)>;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub app: String,
    pub bundle: String,
    pub created: f64,
    pub pin: Option<String>,
    pub preview: String,
    pub meta: String,
}
impl Row {
    /// The text a card shows / ranks on.
    pub fn text(&self) -> &str { if self.preview.is_empty() { &self.title } else { &self.preview } }
}

pub struct Store { db: Connection, pub path: String }

pub fn default_path() -> String {
    std::env::var("PASTRY_DB").or_else(|_| std::env::var("PASTECLONE_DB"))
        .unwrap_or_else(|_| format!("{}/Library/Application Support/Pastry/history.sqlite", std::env::var("HOME").unwrap_or_default()))
}
pub fn unix_now() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) }

/// Retention settings, passed in so the store stays testable.
#[derive(Clone, Copy)]
pub struct Retention { pub days: i64, pub max_items: i64, pub keep_pinned: bool }
impl Retention {
    pub fn current() -> Self { Retention { days: crate::prefs::retention_days(), max_items: crate::prefs::max_items(), keep_pinned: crate::prefs::keep_pinned() } }
}

pub enum Upsert { New(i64), Bumped(i64) }

impl Store {
    pub fn open(path: &str) -> Store {
        if let Some(dir) = std::path::Path::new(path).parent() { let _ = std::fs::create_dir_all(dir); }
        let db = Connection::open(path).unwrap_or_else(|e| panic!("cannot open db {path}: {e}"));
        let _ = db.pragma_update(None, "journal_mode", "WAL");
        let _ = db.execute_batch(
            "CREATE TABLE IF NOT EXISTS item(id INTEGER PRIMARY KEY, checksum TEXT UNIQUE, kind TEXT, title TEXT,
               app_bundle TEXT, app_name TEXT, created REAL, pinboard TEXT, preview TEXT, meta TEXT);
             CREATE TABLE IF NOT EXISTS item_data(item_id INTEGER REFERENCES item(id) ON DELETE CASCADE, uti TEXT, data BLOB);
             CREATE INDEX IF NOT EXISTS item_created ON item(created DESC);
             CREATE INDEX IF NOT EXISTS item_data_item ON item_data(item_id);
             PRAGMA foreign_keys=ON;",
        );
        // migrate older DBs (fails harmlessly if present)
        let _ = db.execute("ALTER TABLE item ADD COLUMN preview TEXT", []);
        let _ = db.execute("ALTER TABLE item ADD COLUMN meta TEXT", []);
        Store { db, path: path.to_string() }
    }
    /// A second, read-only connection for background readers (WAL allows concurrent reads).
    pub fn open_reader(path: &str) -> Option<Connection> {
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()
    }

    pub fn count(&self) -> i64 { self.db.query_row("SELECT COUNT(*) FROM item", [], |r| r.get(0)).unwrap_or(0) }

    pub fn upsert(&self, kind: &str, title: &str, preview: &str, meta: &str, app: (&str, &str), flavors: &Flavors, ret: Retention) -> Upsert {
        let sum = checksum(flavors.iter().map(|(t, d)| (t.as_str(), d.as_slice())));
        let now = unix_now();
        if let Ok(Some(id)) = self.db.query_row("SELECT id FROM item WHERE checksum=?", [&sum], |r| r.get::<_, i64>(0)).optional() {
            let _ = self.db.execute("UPDATE item SET created=? WHERE id=?", params![now, id]); // duplicate: bump to top
            return Upsert::Bumped(id);
        }
        let tx = self.db.unchecked_transaction().ok();
        let _ = self.db.execute("INSERT INTO item(checksum,kind,title,app_bundle,app_name,created,preview,meta) VALUES(?,?,?,?,?,?,?,?)",
            params![sum, kind, title, app.0, app.1, now, preview, meta]);
        let id = self.db.last_insert_rowid();
        if let Ok(mut st) = self.db.prepare_cached("INSERT INTO item_data VALUES(?,?,?)") {
            for (t, d) in flavors { let _ = st.execute(params![id, t, d]); }
        }
        if let Some(tx) = tx { let _ = tx.commit(); }
        self.enforce(ret, now);
        Upsert::New(id)
    }

    /// Retention: drop items older than the age limit, then trim to the max count. Pinned items are exempt when keepPinned.
    pub fn enforce(&self, ret: Retention, now: f64) -> i64 {
        let before = self.count();
        let guard = if ret.keep_pinned { " AND pinboard IS NULL" } else { "" };
        if ret.days > 0 {
            let _ = self.db.execute(&format!("DELETE FROM item WHERE created < ?{guard}"), [now - ret.days as f64 * 86400.0]);
        }
        let _ = self.db.execute(&format!("DELETE FROM item WHERE 1{guard} AND id NOT IN (SELECT id FROM item WHERE 1{guard} ORDER BY created DESC LIMIT ?)"), [ret.max_items]);
        self.purged(before)
    }
    pub fn clear_all(&self, keep_pinned: bool) -> i64 {
        let before = self.count();
        let _ = self.db.execute(&format!("DELETE FROM item WHERE 1{}", if keep_pinned { " AND pinboard IS NULL" } else { "" }), []);
        self.purged(before)
    }
    fn purged(&self, before: i64) -> i64 {
        let n = before - self.count();
        if n > 0 {
            // orphaned flavors (rows written without foreign_keys enforcement)
            let _ = self.db.execute("DELETE FROM item_data WHERE item_id NOT IN (SELECT id FROM item)", []);
            let _ = self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            crate::util::log(format!("removed {n} item(s) from history"));
        }
        n
    }

    pub fn search(&self, q: &str, pinned_only: bool) -> Vec<Row> {
        let mut sql = String::from("SELECT id,kind,title,app_name,created,pinboard,preview,meta,app_bundle FROM item");
        let q = q.trim();
        let pat = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let mut cond = vec![];
        if !q.is_empty() { cond.push("(title LIKE ?1 ESCAPE '\\' OR app_name LIKE ?1 ESCAPE '\\' OR preview LIKE ?1 ESCAPE '\\')"); }
        if pinned_only { cond.push("pinboard IS NOT NULL"); }
        if !cond.is_empty() { sql += " WHERE "; sql += &cond.join(" AND "); }
        sql += " ORDER BY created DESC LIMIT 200";
        let Ok(mut st) = self.db.prepare_cached(&sql) else { return vec![] };
        let map = |r: &rusqlite::Row| -> rusqlite::Result<Row> {
            let s = |i: usize| r.get::<_, Option<String>>(i).map(|v| v.unwrap_or_default());
            Ok(Row { id: r.get(0)?, kind: s(1)?, title: s(2)?, app: s(3)?, created: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                     pin: r.get(5)?, preview: s(6)?, meta: s(7)?, bundle: s(8)? })
        };
        let rows = if q.is_empty() { st.query_map([], map) } else { st.query_map([&pat], map) };
        rows.map(|it| it.flatten().collect()).unwrap_or_default()
    }
    pub fn flavors(&self, id: i64) -> Flavors {
        let Ok(mut st) = self.db.prepare_cached("SELECT uti,data FROM item_data WHERE item_id=? ORDER BY rowid") else { return vec![] };
        st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default())))
            .map(|it| it.flatten().collect()).unwrap_or_default()
    }
    pub fn flavor(&self, id: i64, uti: &str) -> Option<Vec<u8>> {
        self.db.query_row("SELECT data FROM item_data WHERE item_id=? AND uti=? LIMIT 1", params![id, uti], |r| r.get::<_, Option<Vec<u8>>>(0)).ok().flatten()
    }
    pub fn delete(&self, id: i64) {
        let _ = self.db.execute("DELETE FROM item_data WHERE item_id=?", [id]);
        let _ = self.db.execute("DELETE FROM item WHERE id=?", [id]);
    }
    /// Replace a text/link item's content in place (id, pin, app, time stay). Rich flavors are dropped; the checksum follows the new text unless that would collide.
    pub fn update_text(&self, id: i64, text: &str) {
        let t = text.trim();
        if t.is_empty() { return; }
        let sum = checksum([(T_STRING, t.as_bytes())]);
        let tx = self.db.unchecked_transaction().ok();
        let _ = self.db.execute("DELETE FROM item_data WHERE item_id=?", [id]);
        let _ = self.db.execute("INSERT INTO item_data VALUES(?,?,?)", params![id, T_STRING, t.as_bytes()]);
        let kind = if is_web_url(t) { "link" } else { "text" };
        let n = t.chars().count();
        let _ = self.db.execute("UPDATE OR IGNORE item SET kind=?, title=?, preview=?, meta=?, checksum=? WHERE id=?",
            params![kind, title_of(t), prefix(t, 1500), chars_meta(n), sum, id]);
        if let Some(tx) = tx { let _ = tx.commit(); }
    }
    pub fn toggle_pin(&self, id: i64) {
        let _ = self.db.execute("UPDATE item SET pinboard = CASE WHEN pinboard IS NULL THEN 'Pinned' ELSE NULL END WHERE id=?", [id]);
    }
}

pub fn prefix(s: &str, n: usize) -> String { s.chars().take(n).collect() }
pub fn title_of(t: &str) -> String { prefix(t, 300).replace('\n', " ") }
pub fn chars_meta(n: usize) -> String { format!("{n} character{}", if n == 1 { "" } else { "s" }) }
/// "https://…" / "http://…" with no whitespace.
pub fn is_web_url(t: &str) -> bool {
    let t = t.trim();
    let Some((scheme, rest)) = t.split_once(':') else { return false };
    scheme.to_ascii_lowercase().starts_with("http") && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        && !rest.is_empty() && !t.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> Store {
        let p = std::env::temp_dir().join(format!("pastry-test-{}-{}.sqlite", std::process::id(), rand_suffix()));
        Store::open(p.to_str().unwrap())
    }
    /// unique per test (parallel tests started within the clock's resolution used to share one file)
    fn rand_suffix() -> usize { static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0); N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }
    const R: Retention = Retention { days: 0, max_items: 1000, keep_pinned: true };
    fn text(s: &Store, t: &str) -> i64 {
        match s.upsert("text", t, t, "", ("com.x", "X"), &vec![(T_STRING.into(), t.as_bytes().to_vec())], R) { Upsert::New(i) | Upsert::Bumped(i) => i }
    }
    #[test]
    fn dedupe_bumps_and_search() {
        let s = tmp();
        let a = text(&s, "hello world");
        let _b = text(&s, "second");
        assert!(matches!(s.upsert("text", "hello world", "hello world", "", ("", ""), &vec![(T_STRING.into(), b"hello world".to_vec())], R), Upsert::Bumped(x) if x == a));
        assert_eq!(s.search("", false)[0].id, a);
        assert_eq!(s.search("WORLD", false).len(), 1);
        assert_eq!(s.search("100%", false).len(), 0);
        s.toggle_pin(a);
        assert_eq!(s.search("", true).len(), 1);
        assert_eq!(s.clear_all(true), 1);
        assert_eq!(s.count(), 1);
    }
    #[test]
    fn trim_keeps_pinned() {
        let s = tmp();
        let first = text(&s, "pinned one");
        s.toggle_pin(first);
        for i in 0..15 { text(&s, &format!("item {i}")); }
        s.enforce(Retention { days: 0, max_items: 10, keep_pinned: true }, unix_now());
        assert_eq!(s.count(), 11);
        assert!(s.search("pinned one", false).len() == 1);
    }
    #[test]
    fn edit_text() {
        let s = tmp();
        let id = text(&s, "draft");
        s.update_text(id, "  https://example.com/x  ");
        let r = &s.search("", false)[0];
        assert_eq!((r.kind.as_str(), r.title.as_str()), ("link", "https://example.com/x"));
        assert_eq!(s.flavors(id), vec![(T_STRING.to_string(), b"https://example.com/x".to_vec())]);
    }
    #[test]
    fn urls() {
        assert!(is_web_url("https://apple.com/macos"));
        assert!(!is_web_url("https://apple.com and more"));
        assert!(!is_web_url("ftp://x"));
        assert!(!is_web_url("http"));
    }
}

#[cfg(test)]
mod compat {
    use super::*;
    /// `PASTRY_DB=<copy of a Pastry 1.0 database> cargo test -- --ignored checksums`: items written by the Swift app
    /// must hash the same way here, or re-copying them would duplicate instead of bumping.
    #[test]
    #[ignore]
    fn checksums_match_existing_db() {
        let path = std::env::var("PASTRY_DB").expect("set PASTRY_DB");
        let s = Store::open(&path); // run it on a copy: opening applies the (additive) migrations
        let rows: Vec<(i64, String, String)> = s.db.prepare("SELECT id, kind, checksum FROM item").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect();
        let (mut ok, mut bad) = (0, vec![]);
        for (id, kind, sum) in rows {
            let f = s.flavors(id);
            let mine = checksum(f.iter().map(|(t, d)| (t.as_str(), d.as_slice())));
            if mine == sum { ok += 1 } else { bad.push((id, kind, f.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>())) }
        }
        println!("checksums: {ok} match, {} differ: {:?}", bad.len(), bad.iter().take(10).collect::<Vec<_>>());
        assert!(bad.is_empty());
    }
}
