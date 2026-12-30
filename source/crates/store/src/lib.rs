//! SQLite store. Every user table carries profile_id (the old box's data is profile 1).
//! Typed tables are generated from SPECS: (profile_id, ord, k, <scalars>, meta) where `meta`
//! is a JSON object of the nested fields. Anything else goes to `raw`.
use anyhow::Result;
use rusqlite::Connection;
use std::path::Path;

pub mod safe;
pub mod sync;

pub struct Spec {
    pub file: &'static str,
    pub table: &'static str,
    /// None: file is a JSON object keyed by title key. Some(f): file is a list, key taken from field f.
    pub list_key: Option<&'static str>,
    pub scalars: &'static [&'static str],
    pub nested: &'static [&'static str],
}

const fn sp(file: &'static str, table: &'static str, list_key: Option<&'static str>,
            scalars: &'static [&'static str], nested: &'static [&'static str]) -> Spec {
    Spec { file, table, list_key, scalars, nested }
}

pub const SPECS: &[Spec] = &[
    sp("watched.json", "watched", None, &["title", "image", "site", "url", "ts", "s", "e", "sub", "t", "d", "finished"], &["item"]),
    sp("watchlist.json", "watchlist", Some("title"),
       &["title", "kind", "year", "poster", "summary", "url", "site", "page", "dub", "app", "anime", "aid", "rating",
         "added_at", "runtime", "trailer", "because", "eps", "alt_backdrop", "bd_luma", "accent", "accent_dark", "accent_src"],
       &["genres", "targets", "related", "backdrops"]),
    sp("ratings.json", "ratings", None, &["r", "ts", "title"], &["card"]),
    sp("cw-hidden.json", "cw_hidden", Some("v"), &["v"], &[]),
    sp("mac-continue.json", "mac_continue", Some("key"),
       &["title", "poster", "kind", "series", "pos", "dur", "ts", "url", "source", "device", "season", "episode", "sub",
         "progress", "origin", "stream", "svcItem", "service", "tv", "fromTV", "anime"], &[]),
    sp("libpos.json", "libpos", None, &["pos", "ts"], &[]),
    sp("searches.json", "searches", Some("v"), &["v"], &[]),
    sp("ap-queue.json", "ap_queue", Some("v"), &["v"], &[]),
    sp("uhd.json", "uhd", None, &["h", "w", "hdr", "dv", "ts", "first", "miss", "kind", "anime", "src", "title"], &[]),
    sp("backdrops.json", "backdrops", None, &["ts", "tr", "l", "retry"], &["b", "src"]),
    sp("accents.json", "accents", None, &["a", "d"], &[]),
    sp("youtube-history.json", "youtube_history", Some("id"),
       &["id", "t", "d", "plays", "title", "thumb", "channel", "ts", "done"], &["times", "src"]),
    // YouTube side data, keyed by video id / channel key; algo rows, feed cache and model stay whole in `raw` (nested shapes)
    sp("youtube-meta.json", "youtube_meta", None, &["channel", "channel_id", "duration_s", "views_n", "published", "live", "channel_url"], &[]),
    sp("youtube-thumbs.json", "youtube_thumbs", None, &["u", "ts"], &[]),
    sp("youtube-channels.json", "youtube_channels", None, &["id", "avatar", "ts"], &[]),
    sp("youtube-favourites.json", "youtube_favourites", Some("name"), &["name", "query", "weight", "quiet"], &["channel_ids", "titles"]),
    sp("twitch-favourites.json", "twitch_favourites", Some("login"), &["name", "login", "group"], &[]),
    // Settings > Sources: k = "svc:<service id>" or "site:<url>"; a removed site is kept as a tombstone (removed=1)
    // while sites.json still lists it, so a re-push does not bring it back. New on the v2 box (no old file).
    sp("sources.json", "sources", Some("id"), &["id", "enabled", "removed"], &[]),
];

/// Lowercase title key: ASCII alphanumerics only, single spaces ("Don't Toy" -> "don t toy").
/// Must stay byte-identical to the old box's key (hubapi.key: split on [^a-z0-9]+), so "Pokémon" -> "pok mon".
/// One pass, one allocation: a start of the launcher runs it ~100,000 times.
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    let mut put = |c: char| if c.is_ascii_alphanumeric() { if gap && !out.is_empty() { out.push(' '); } gap = false; out.push(c); } else { gap = true };
    for c in s.chars() { if c.is_ascii() { put(c.to_ascii_lowercase()) } else { c.to_lowercase().for_each(&mut put) } }
    out
}

#[test]
fn norm_is_the_old_boxs_key() {
    let old = |s: &str| s.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    for s in ["Don't Toy", "Pok\u{e9}mon", "  --A  b!!", "", "\u{212a}elvin \u{130}stanbul", "\u{30ca}\u{30eb}\u{30c8} 2", "WALL\u{b7}E", "x\u{3a3}"] { assert_eq!(norm(s), old(s), "{s}"); }
}

/// The only write path (My List, likes, Sources): replace the row `k` of a typed table with `obj`'s fields, appended last.
/// Fields outside the table's scalars/nested lists are dropped. The launcher's read path stays read-only.
pub fn upsert(db: &Connection, table: &str, k: &str, obj: &serde_json::Value) -> Result<()> { upsert_at(db, table, k, obj, sync::now_ms()) }

/// `upsert` with the write's own clock (ms): the device-to-device sync (sync.rs) lands a row with the time it was made.
pub fn upsert_at(db: &Connection, table: &str, k: &str, obj: &serde_json::Value, ts_ms: i64) -> Result<()> {
    let s = SPECS.iter().find(|s| s.table == table).ok_or_else(|| anyhow::anyhow!("no table {table}"))?;
    remove_row(db, table, k)?;
    if sync::TABLES.contains(&table) { db.execute("INSERT OR REPLACE INTO sync_meta VALUES (?1, ?2, ?3, 0)", rusqlite::params![table, k, ts_ms])?; }
    let ord: i64 = db.query_row(&format!("SELECT COALESCE(MAX(ord)+1,0) FROM {table} WHERE profile_id=1"), [], |r| r.get(0))?;
    let cols: String = s.scalars.iter().map(|c| format!("\"{c}\",")).collect();
    let q = vec!["?"; s.scalars.len() + 4].join(",");
    let mut p: Vec<rusqlite::types::Value> = vec![1.into(), ord.into(), k.to_string().into()];
    for c in s.scalars {
        p.push(match &obj[*c] {
            serde_json::Value::Null => rusqlite::types::Value::Null,
            serde_json::Value::Bool(b) => (*b as i64).into(),
            serde_json::Value::Number(n) => n.as_i64().map(Into::into).unwrap_or_else(|| n.as_f64().unwrap_or(0.0).into()),
            serde_json::Value::String(x) => x.clone().into(),
            o => o.to_string().into(),
        });
    }
    let meta: serde_json::Map<_, _> = s.nested.iter().filter(|c| !obj[**c].is_null()).map(|c| (c.to_string(), obj[*c].clone())).collect();
    p.push(if meta.is_empty() { rusqlite::types::Value::Null } else { serde_json::Value::Object(meta).to_string().into() });
    db.execute(&format!("INSERT INTO {table}(profile_id, ord, k, {cols} meta) VALUES ({q})"), rusqlite::params_from_iter(p))?;
    Ok(())
}

pub fn remove(db: &Connection, table: &str, k: &str) -> Result<()> { remove_at(db, table, k, sync::now_ms()) }

/// Removing leaves a tombstone (sync_meta, dead=1) so the other device's copy does not bring the row back.
pub fn remove_at(db: &Connection, table: &str, k: &str, ts_ms: i64) -> Result<()> {
    remove_row(db, table, k)?;
    if sync::TABLES.contains(&table) { db.execute("INSERT OR REPLACE INTO sync_meta VALUES (?1, ?2, ?3, 1)", rusqlite::params![table, k, ts_ms])?; }
    Ok(())
}

fn remove_row(db: &Connection, table: &str, k: &str) -> Result<()> {
    anyhow::ensure!(SPECS.iter().any(|s| s.table == table), "no table {table}");
    db.execute(&format!("DELETE FROM {table} WHERE profile_id=1 AND k=?"), [k])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_is_ascii_like_the_old_key() {
        assert_eq!(norm("Pokémon"), "pok mon");
        assert_eq!(norm("Nausicaä of the Valley of the Wind"), "nausica of the valley of the wind");
        assert_eq!(norm("Don't Toy, Miss Nagatoro!"), "don t toy miss nagatoro");
        assert_eq!(norm("  --  "), "");
    }

    #[test]
    fn write_path_replaces_and_removes() {
        let db = open(Path::new(":memory:")).unwrap();
        let card = serde_json::json!({"title": "Orange", "kind": "show", "added_at": 5, "genres": ["romance"]});
        upsert(&db, "watchlist", "orange", &card).unwrap();
        upsert(&db, "watchlist", "orange", &serde_json::json!({"title": "Orange", "added_at": 9})).unwrap();
        let n: i64 = db.query_row("SELECT count(*) FROM watchlist", [], |r| r.get(0)).unwrap();
        let at: i64 = db.query_row("SELECT added_at FROM watchlist WHERE k='orange'", [], |r| r.get(0)).unwrap();
        assert_eq!((n, at), (1, 9));
        remove(&db, "watchlist", "orange").unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM watchlist", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert!(upsert(&db, "nope; drop", "x", &card).is_err());
    }
}

pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    let mut sql = String::from(
        "CREATE TABLE IF NOT EXISTS profiles(id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         INSERT OR IGNORE INTO profiles VALUES (1, 'main');
         CREATE TABLE IF NOT EXISTS raw(profile_id INTEGER NOT NULL, file TEXT NOT NULL, key TEXT NOT NULL, json TEXT NOT NULL,
                                        PRIMARY KEY(profile_id, file, key));
         CREATE TABLE IF NOT EXISTS sync_meta(tbl TEXT NOT NULL, k TEXT NOT NULL, ts INTEGER NOT NULL, dead INTEGER NOT NULL, PRIMARY KEY(tbl, k));",
    );
    for s in SPECS {
        let cols: String = s.scalars.iter().map(|c| format!("\"{c}\",")).collect();
        sql += &format!("CREATE TABLE IF NOT EXISTS {t}(profile_id INTEGER NOT NULL, ord INTEGER NOT NULL, k TEXT, {cols} meta TEXT,
                         PRIMARY KEY(profile_id, ord));", t = s.table);
    }
    db.execute_batch(&sql)?;
    Ok(db)
}
