//! Device-to-device merge of the user's own data (the Fire TV Stick and the X96 box swap it, launcher/src/peer.rs).
//! Per row the newest write wins; a removal is a tombstone (sync_meta, dead=1) that beats older copies and is dropped
//! after 90 days. Nothing here deletes a row the other side merely lacks. All of one merge lands in one transaction:
//! a merge that fails changes nothing, and merging the same bundle twice changes nothing.
use anyhow::Result;
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Value};

/// What is the user's own and small: progress, My List, likes / not-for-me, hidden Continue rows, follows and favourites.
pub const TABLES: &[&str] = &["watched", "watchlist", "ratings", "cw_hidden", "mac_continue", "libpos", "youtube_history", "youtube_favourites", "twitch_favourites"];
const TOMB_KEEP_MS: i64 = 90 * 86_400_000;

pub fn now_ms() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64) }

/// A row's own clock in ms: its time field (seconds) when it has one.
fn field_ms(table: &str, row: &Value) -> i64 {
    let f = if table == "watchlist" { "added_at" } else { "ts" };
    row[f].as_i64().unwrap_or(0).saturating_mul(1000)
}

fn rows(db: &Connection, table: &str) -> Result<Vec<(String, Value)>> {
    let mut q = db.prepare(&format!("SELECT * FROM {table} WHERE profile_id=1 ORDER BY ord"))?;
    let names: Vec<String> = q.column_names().iter().map(|s| s.to_string()).collect();
    let out = q.query_map([], |r| {
        let (mut k, mut obj) = (String::new(), serde_json::Map::new());
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i)? { ValueRef::Null => Value::Null, ValueRef::Integer(x) => x.into(), ValueRef::Real(x) => x.into(), ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned().into(), ValueRef::Blob(_) => Value::Null };
            match n.as_str() {
                "profile_id" | "ord" => {}
                "k" => k = v.as_str().unwrap_or("").to_string(),
                "meta" => if let Some(Value::Object(m)) = v.as_str().and_then(|s| serde_json::from_str(s).ok()) { obj.extend(m) },
                _ => if !v.is_null() { obj.insert(n.clone(), v); }
            }
        }
        Ok((k, Value::Object(obj)))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

/// One state per key: (ms, dead, row). Rows without a stamp (older data) take their own time field.
fn state(db: &Connection, table: &str) -> Result<std::collections::HashMap<String, (i64, bool, Value)>> {
    let mut m = std::collections::HashMap::new();
    let mut q = db.prepare("SELECT k, ts, dead FROM sync_meta WHERE tbl=?")?;
    let metas: Vec<(String, i64, bool)> = q.query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?.collect::<rusqlite::Result<_>>()?;
    for (k, row) in rows(db, table)? { if !k.is_empty() { let t = field_ms(table, &row); m.insert(k, (t, false, row)); } }
    for (k, ts, dead) in metas {
        if dead { m.insert(k, (ts, true, Value::Null)); }
        else if let Some(e) = m.get_mut(&k) { e.0 = e.0.max(ts); }
    }
    Ok(m)
}

/// Everything this device holds of the synced tables, as `{table: [{k, ts, dead, row}]}`.
pub fn export(db: &Connection) -> Result<Value> {
    let floor = now_ms() - TOMB_KEEP_MS;
    let mut out = serde_json::Map::new();
    for t in TABLES {
        let mut v: Vec<_> = state(db, t)?.into_iter().filter(|(_, (ts, dead, _))| !*dead || *ts >= floor).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        out.insert(t.to_string(), v.into_iter().map(|(k, (ts, dead, row))| json!({"k": k, "ts": ts, "dead": dead, "row": row})).collect());
    }
    Ok(Value::Object(out))
}

/// Does `p` (ts, dead, row) beat `l`? Newer wins; on a tie a removal wins, then the larger text, so both devices choose alike.
fn beats(p: &(i64, bool, Value), l: &(i64, bool, Value)) -> bool {
    p.0 != l.0 && p.0 > l.0 || p.0 == l.0 && (p.1 != l.1 && p.1 || p.1 == l.1 && p.2.to_string() > l.2.to_string())
}

/// Merge `tables` (an `export`) in; `keep(table, row)` says whether a row has the proof it needs (the caller's profile rule).
/// Returns how many rows or tombstones changed here.
pub fn merge(db: &mut Connection, tables: &Value, keep: &dyn Fn(&str, &Value) -> bool) -> Result<usize> {
    let tx = db.transaction()?;
    let (mut n, floor) = (0, now_ms() - TOMB_KEEP_MS);
    for t in TABLES {
        let Some(list) = tables[*t].as_array() else { continue };
        let mine = state(&tx, t)?;
        for e in list {
            let (Some(k), Some(ts)) = (e["k"].as_str().filter(|k| !k.is_empty()), e["ts"].as_i64()) else { continue };
            let dead = e["dead"].as_bool().unwrap_or(false);
            if dead && ts < floor { continue }
            if !dead && !(e["row"].is_object() && keep(t, &e["row"])) { continue }
            let p = (ts, dead, if dead { Value::Null } else { e["row"].clone() });
            if mine.get(k).is_some_and(|l| !beats(&p, l)) { continue }
            if dead { crate::remove_at(&tx, t, k, ts)? } else { crate::upsert_at(&tx, t, k, &p.2, ts)? }
            n += 1;
        }
    }
    tx.execute("DELETE FROM sync_meta WHERE dead=1 AND ts<?", [floor])?;
    tx.commit()?;
    Ok(n)
}

const STATS: (&str, &str) = ("recs.json", "stats");   // {"t": {title: [shown, opened, ts]}, "r": {row: [...]}}
const IMPS: &str = "youtube-impressions.json";         // one raw row per video: [n, ts, x]

fn raw_get(db: &Connection, file: &str, key: &str) -> Option<Value> {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=? AND key=?", [file, key], |r| r.get::<_, String>(0)).ok().and_then(|j| serde_json::from_str(&j).ok())
}

/// The recommendation inputs: what the home rows showed and what was opened, and YouTube impressions.
pub fn export_recs(db: &Connection) -> Value {
    let mut q = db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?").and_then(|mut q| q.query_map([IMPS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|m| m.flatten().collect::<Vec<_>>())).unwrap_or_default();
    q.sort();
    json!({"stats": raw_get(db, STATS.0, STATS.1).unwrap_or(Value::Null), "imps": q.into_iter().filter_map(|(k, j)| Some((k, serde_json::from_str::<Value>(&j).ok()?))).collect::<serde_json::Map<_, _>>()})
}

/// Per key the entry with the newest time (the last number of a stats entry, the second of an impression) wins.
pub fn merge_recs(db: &mut Connection, recs: &Value) -> Result<usize> {
    let tx = db.transaction()?;
    let mut n = 0;
    let newer = |a: &Value, b: &Value, i: usize| a.as_array().is_some_and(|a| a.len() > i && a[i].is_number()) && a[i].as_f64() > b.get(i).and_then(Value::as_f64);
    if recs["stats"].is_object() {
        let mut st = raw_get(&tx, STATS.0, STATS.1).filter(Value::is_object).unwrap_or_else(|| json!({}));
        let before = st.clone();
        for part in ["t", "r"] {
            let (Some(theirs), true) = (recs["stats"][part].as_object(), st[part].is_object() || st[part].is_null()) else { continue };
            if st[part].is_null() { st[part] = json!({}); }
            for (k, v) in theirs { if st[part].get(k).is_none_or(|l| newer(v, l, 2)) && v.as_array().is_some_and(|a| a.len() == 3) { st[part][k] = v.clone(); } }
        }
        if st != before { tx.execute("INSERT OR REPLACE INTO raw VALUES (1, ?1, ?2, ?3)", rusqlite::params![STATS.0, STATS.1, st.to_string()])?; n += 1; }
    }
    for (k, v) in recs["imps"].as_object().into_iter().flatten() {
        if raw_get(&tx, IMPS, k).is_none_or(|l| newer(v, &l, 1)) && v.as_array().is_some_and(|a| a.len() >= 2) {
            tx.execute("INSERT OR REPLACE INTO raw VALUES (1, ?1, ?2, ?3)", rusqlite::params![IMPS, k, v.to_string()])?; n += 1;
        }
    }
    tx.commit()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Connection { crate::open(std::path::Path::new(":memory:")).unwrap() }
    fn all(_: &str, _: &Value) -> bool { true }
    fn put(c: &Connection, t: &str, k: &str, ts: i64, extra: Value) {
        let mut o = extra; o["title"] = k.into(); o["ts"] = (ts / 1000).into();
        crate::upsert_at(c, t, k, &o, ts).unwrap();
    }
    fn keys(c: &Connection, t: &str) -> Vec<String> { let mut v: Vec<_> = rows(c, t).unwrap().into_iter().map(|r| r.0).collect(); v.sort(); v }

    #[test]
    fn newest_wins_both_ways_and_nothing_is_lost() {
        let (mut a, mut b) = (db(), db());
        put(&a, "watched", "x", 2000, json!({"t": 900}));   put(&b, "watched", "x", 1000, json!({"t": 100}));
        put(&a, "watched", "only-a", 500, json!({}));        put(&b, "watched", "only-b", 600, json!({}));
        put(&a, "ratings", "r", 1000, json!({"r": 1}));      put(&b, "ratings", "r", 3000, json!({"r": -1}));
        let (ea, eb) = (export(&a).unwrap(), export(&b).unwrap());
        merge(&mut a, &eb, &all).unwrap(); merge(&mut b, &ea, &all).unwrap();
        assert_eq!(keys(&a, "watched"), ["only-a", "only-b", "x"]);
        assert_eq!(export(&a).unwrap(), export(&b).unwrap(), "both devices hold the same");
        let w = rows(&a, "watched").unwrap().into_iter().find(|r| r.0 == "x").unwrap().1;
        assert_eq!(w["t"], 900, "the newer progress");
        assert_eq!(rows(&a, "ratings").unwrap()[0].1["r"], -1);
    }

    #[test]
    fn a_removal_is_carried_and_a_later_add_beats_it() {
        let (mut a, mut b) = (db(), db());
        let n = now_ms() - 100_000;
        put(&a, "watchlist", "show", n + 1000, json!({})); put(&b, "watchlist", "show", n + 1000, json!({}));
        crate::remove_at(&a, "watchlist", "show", n + 2000).unwrap();
        merge(&mut b, &export(&a).unwrap(), &all).unwrap();
        assert!(keys(&b, "watchlist").is_empty(), "the tombstone removes it on the other side");
        put(&b, "watchlist", "show", n + 3000, json!({}));   // added again later
        merge(&mut a, &export(&b).unwrap(), &all).unwrap();
        assert_eq!(keys(&a, "watchlist"), ["show"]);
        // a peer that merely lacks a row never deletes it
        let c = db(); merge(&mut a, &export(&c).unwrap(), &all).unwrap();
        assert_eq!(keys(&a, "watchlist"), ["show"]);
        // an old copy does not resurrect a newer removal
        crate::remove_at(&a, "watchlist", "show", n + 4000).unwrap();
        merge(&mut a, &export(&b).unwrap(), &all).unwrap();
        assert!(keys(&a, "watchlist").is_empty());
    }

    #[test]
    fn merging_twice_changes_nothing_and_old_tombstones_go() {
        let (mut a, mut b) = (db(), db());
        put(&b, "ratings", "r", 1000, json!({"r": 1})); put(&b, "cw_hidden", "u", 1000, json!({"v": "u"}));
        crate::remove_at(&b, "ratings", "gone", now_ms()).unwrap();
        crate::remove_at(&b, "ratings", "ancient", 5).unwrap();
        let e = export(&b).unwrap();
        assert!(!e.to_string().contains("ancient"), "tombstones older than 90 days are not sent");
        assert_eq!(merge(&mut a, &e, &all).unwrap(), 3);
        let once = export(&a).unwrap();
        assert_eq!(merge(&mut a, &e, &all).unwrap(), 0);
        assert_eq!(export(&a).unwrap(), once);
    }

    #[test]
    fn a_failed_merge_changes_nothing_and_unproven_rows_are_dropped() {
        let mut a = db();
        put(&a, "watched", "keep", 1000, json!({}));
        let bad = json!({"watched": [{"k": "new", "ts": 9000, "dead": false, "row": {"title": "new", "ts": 9}}], "ratings": [{"k": "x", "ts": 1, "dead": false, "row": {"r": 1}}]});
        a.execute_batch("DROP TABLE ratings").unwrap();   // the second table fails after the first applied
        assert!(merge(&mut a, &bad, &all).is_err());
        assert_eq!(keys(&a, "watched"), ["keep"], "rolled back");
        let mut c = db();
        let two = json!({"watched": [{"k": "hulu", "ts": 5, "dead": false, "row": {"title": "h"}}, {"k": "ok", "ts": 5, "dead": false, "row": {"title": "o"}}]});
        merge(&mut c, &two, &|_, r| r["title"] != "h").unwrap();
        assert_eq!(keys(&c, "watched"), ["ok"]);
    }

    #[test]
    fn recs_inputs_keep_the_newest_per_key() {
        let (mut a, mut b) = (db(), db());
        let st = |c: &Connection, j: Value| { c.execute("INSERT INTO raw VALUES (1,'recs.json','stats',?)", [j.to_string()]).unwrap(); };
        st(&a, json!({"t": {"x": [1.0, 0.0, 100.0], "only-a": [1.0, 1.0, 5.0]}, "r": {}}));
        st(&b, json!({"t": {"x": [3.0, 2.0, 200.0], "only-b": [1.0, 1.0, 7.0]}, "r": {}}));
        a.execute("INSERT INTO raw VALUES (1,'youtube-impressions.json','v',?)", ["[2,100,0]"]).unwrap();
        b.execute("INSERT INTO raw VALUES (1,'youtube-impressions.json','v',?)", ["[5,300,0]"]).unwrap();
        assert_eq!(merge_recs(&mut a, &export_recs(&b)).unwrap(), 2);
        assert_eq!(merge_recs(&mut a, &export_recs(&b)).unwrap(), 0, "idempotent");
        let s = raw_get(&a, "recs.json", "stats").unwrap();
        assert_eq!(s["t"]["x"][0], 3.0); assert!(s["t"]["only-a"].is_array() && s["t"]["only-b"].is_array());
        assert_eq!(raw_get(&a, IMPS, "v").unwrap()[0], 5);
        assert_eq!(merge_recs(&mut b, &export_recs(&a)).unwrap(), 1, "the other way brings only-a");
    }
}
