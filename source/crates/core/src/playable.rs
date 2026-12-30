//! Does a stream exist for this movie / show? Anime only ever lists titles with an English dub, so every anime card plays;
//! movies and shows listed titles our player has no stream for (Triangle, Tales from the Crypt: ~25 % of the catalog) and
//! Play ended in an error after a long wait. This asks cinevu (the backbone our player resolves through: TMDB search, then
//! its providers) in the background, one title every 2 s, visible rows first, and keeps the answer in `raw` ('playable',
//! title key) as {"ok", "ts"}. data::load hides a title with a fresh "no" unless an app of the box carries it.
//! "No" needs 3 definite 404s (the providers 502 now and then: that is "ask again later", never "missing").
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, path::PathBuf, time::Duration};

const API: &str = "https://api.cinevu.icu";
const SITE: &str = "https://cinevu.icu";
/// every provider cinevu's embed page lists, best first (same list as crates/resolve)
const SOURCES: [&str; 6] = ["gucci", "solis", "aether", "prada", "celine", "vale"];
/// a "no" is asked again after this (providers add titles), a "yes" after RECHECK_OK
const RETRY_NO: i64 = 7 * 86400;
const RECHECK_OK: i64 = 21 * 86400;

pub struct Want { pub title: String, pub year: String, pub kind: String }

#[derive(Debug, PartialEq)]
pub enum Answer { Yes, No, Unknown }

fn get(url: &str, referer: bool) -> Result<Value, i32> { get_from(url, if referer { "https://embed.cinevu.icu/" } else { "" }) }
fn get_from(url: &str, referer: &str) -> Result<Value, i32> {
    let mut r = ureq::AgentBuilder::new().redirects(2).timeout(Duration::from_secs(12)).build().get(url).set("User-Agent", "Mozilla/5.0");
    if !referer.is_empty() { r = r.set("Referer", referer); }
    match r.call() {
        Ok(r) => Ok(serde_json::from_str(&r.into_string().map_err(|_| 0)?).unwrap_or(Value::Null)),
        // "source_disabled": switched off at the provider, not a failure of this title (it was read as one: 3 of the 6 were off,
        // the others could then never give three "not found"s, and 1738 of 2338 probes in the PC's log ended in Unknown)
        Err(ureq::Error::Status(503, r)) => Err(if r.into_string().is_ok_and(|b| b.contains("source_disabled")) { OFF } else { 503 }),
        Err(ureq::Error::Status(c, _)) => Err(c as i32),
        Err(_) => Err(0),
    }
}
const OFF: i32 = -1;

/// Which providers are worth asking: one that is switched off, or failed 5 times in a row, rests before it is asked again.
#[derive(Default)]
struct Health { fails: u8, until: Option<std::time::Instant> }
static HEALTH: std::sync::Mutex<[Health; SOURCES.len()]> = std::sync::Mutex::new([const { Health { fails: 0, until: None } }; SOURCES.len()]);

fn resting(i: usize) -> bool { HEALTH.lock().unwrap_or_else(|e| e.into_inner())[i].until.is_some_and(|t| std::time::Instant::now() < t) }
fn heard(i: usize, r: &Result<Value, i32>) {
    let mut h = HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    let h = &mut h[i];
    let rest = |s| Some(std::time::Instant::now() + Duration::from_secs(s));
    match r {
        Err(OFF) => h.until = rest(6 * 3600),
        // (aether's 502 also means "not here")
        Err(c) if (*c == 0 || *c >= 500) && SOURCES[i] != "aether" => { h.fails += 1; if h.fails >= 5 { *h = Health { fails: 0, until: rest(1800) }; } }
        _ => h.fails = 0,
    }
}

/// Titles cinevu knows (TMDB: any movie or show, not only the catalog), as cards that play through our player: what Search adds when
/// the catalog has little or nothing for the query. Blocking (two requests); posters are TMDB's.
pub fn web_titles(q: &str) -> Vec<crate::data::Item> {
    let mut out = vec![];
    for (ty, kind) in [("movie", "movie"), ("tv", "show")] {
        let Ok(v) = get(&format!("{SITE}/api/search?query={}&type={ty}&page=1", crate::yt::enc(q.trim())), false) else { continue };
        for x in v["results"].as_array().into_iter().flatten().take(8) {
            let (Some(t), Some(p)) = (x["title"].as_str(), x["poster"].as_str().filter(|p| p.starts_with('/'))) else { continue };
            out.push(crate::data::Item { title: t.into(), kind: kind.into(), year: x["date"].as_str().and_then(|d| d.get(..4)).unwrap_or_default().into(),
                poster: format!("https://image.tmdb.org/t/p/w342{p}"), summary: x["overview"].as_str().unwrap_or_default().into(),
                rating: x["rating"].as_f64().unwrap_or(0.0), ..Default::default() });
        }
    }
    out
}

fn tk(t: &str) -> String { let k = store::norm(t); k.strip_prefix("the ").map(String::from).unwrap_or(k) }

/// The TMDB id cinevu's search gives this title: same title key, and the same year (+-1) when both are known.
pub fn pick(w: &Want, res: &Value) -> Option<(String, i64)> {
    let yr: i64 = w.year.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let want = tk(&w.title);
    res["results"].as_array()?.iter().take(10).filter(|x| x["title"].as_str().is_some_and(|t| tk(t) == want))
        .filter(|x| yr == 0 || x["date"].as_str().and_then(|d| d.get(..4)?.parse::<i64>().ok()).is_none_or(|y| (y - yr).abs() <= 1))
        .find_map(|x| Some((x["type"].as_str()?.to_string(), x["id"].as_i64()?)))
}

/// cinevu's TMDB hit for `w`: (type, id), None when the search finds no such title, Err when it could not be asked.
fn find(w: &Want) -> Result<Option<(String, i64)>, ()> {
    let ty = if w.kind == "movie" { "movie" } else { "tv" };
    // encoded: a bare "&" cut "Fast & Furious 6" to "Fast " (Fast X came back) and hid 19 of 80 playable titles (2026-12-20)
    get(&format!("{SITE}/api/search?query={}&type={ty}&page=1", crate::yt::enc(&w.title)), false).map(|v| pick(w, &v)).map_err(|_| ())
}

/// Movie series (TMDB collections, through cinevu): raw 'series', one row per title key of every part =
/// {"name": "The Hobbit Collection", "parts": [{"t","y","p","s","r"}...] in release order, "ts"}; name "" = no series.
/// Asked again after SERIES (new parts come out).
const SERIES: i64 = 30 * 86400;

pub fn series_known(db: &rusqlite::Connection, key: &str) -> Option<Value> {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='series' AND key=?1", [key], |r| r.get::<_, String>(0)).ok()
        .and_then(|j| serde_json::from_str(&j).ok())
}

/// The stored series as (name, parts): parts are bare movies that play through our player.
pub fn series_items(v: &Value) -> (String, Vec<crate::data::Item>) {
    let parts = v["parts"].as_array().into_iter().flatten().map(|x| {
        let s = |k: &str| x[k].as_str().unwrap_or_default().to_string();
        crate::data::Item { title: s("t"), kind: "movie".into(), year: s("y"), poster: s("p"), summary: s("s"), rating: x["r"].as_f64().unwrap_or(0.0), ..Default::default() }
    }).collect();
    (v["name"].as_str().unwrap_or_default().into(), parts)
}

/// Which series is this movie part of? Asks cinevu (its details carry TMDB's collection; cinevu has no collection list, so
/// the parts are its searches for the series' name and the movie's own, each checked against that collection), then stores
/// it for every part. Blocking (20-40 requests, ~10 s). True when a series was stored.
pub fn fetch_series(db: &std::path::Path, it: &crate::data::Item) -> bool {
    let Ok(conn) = store::open(db) else { return false };
    let key = store::norm(&it.title);
    if series_known(&conn, &key).is_some_and(|v| now() - v["ts"].as_i64().unwrap_or(0) < SERIES) { return false; }
    let put = |k: &str, v: &Value| { let _ = conn.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'series', ?1, ?2)", rusqlite::params![k, v.to_string()]); };
    let none = || put(&key, &json!({"name": "", "ts": now()}));
    let id = match find(&Want { title: it.title.clone(), year: it.year.clone(), kind: "movie".into() }) {
        Ok(Some((_, id))) => id, Ok(None) => { none(); return false } Err(_) => return false,
    };
    let coll = |id: i64| get(&format!("{SITE}/api/details?id={id}&type=movie"), false).map(|d| d["belongs_to_collection"].clone());
    let Ok(c) = coll(id) else { return false };
    let (Some(cid), Some(name)) = (c["id"].as_i64(), c["name"].as_str()) else { none(); return false };
    let stem = name.trim_end_matches(" Collection");
    let this_year = 1970 + now() / 31_556_952;
    let mut seen = HashSet::new();
    let mut parts = vec![(it.year.clone(), json!({"t": it.title, "y": it.year.get(..4).unwrap_or_default(), "p": it.poster, "s": it.summary, "r": it.rating}))];
    let mut qs = vec![stem.to_string(), stem.trim_start_matches("The ").to_string(), it.title.clone()];
    qs.dedup();
    for q in qs { for page in 1..=2 {
        let Ok(v) = get(&format!("{SITE}/api/search?query={}&type=movie&page={page}", crate::yt::enc(&q)), false) else { continue };
        for x in v["results"].as_array().into_iter().flatten() {
            let (Some(xid), Some(t), Some(d)) = (x["id"].as_i64(), x["title"].as_str(), x["date"].as_str()) else { continue };
            // this movie: only its release date, for the order
            if xid == id { if seen.insert(xid) { parts[0].0 = d.to_string(); } continue; }
            // unreleased parts have nothing to play yet
            if !seen.insert(xid) || d.get(..4).and_then(|y| y.parse::<i64>().ok()).is_none_or(|y| y > this_year) { continue; }
            if coll(xid).ok().and_then(|c| c["id"].as_i64()) != Some(cid) { continue; }
            let p = x["poster"].as_str().filter(|p| p.starts_with('/')).map(|p| format!("https://image.tmdb.org/t/p/w342{p}")).unwrap_or_default();
            parts.push((d.to_string(), json!({"t": t, "y": &d[..4], "p": p, "s": x["overview"], "r": x["rating"]})));
        }
    } }
    if parts.len() < 2 { none(); return false; }
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    let v = json!({"name": name, "parts": parts.iter().map(|p| &p.1).collect::<Vec<_>>(), "ts": now()});
    for p in &parts { put(&store::norm(p.1["t"].as_str().unwrap_or_default()), &v); }
    true
}

/// vixsrc and vidvault (crates/resolve sites.rs, added 2026-12-19): the sources that carry most of the old network shows cinevu
/// lacks (M*A*S*H, Babylon 5, Smallville). Each is one quick request; an answer from either is a yes.
fn has_new(path: &str) -> bool {
    get_from(&format!("https://vixsrc.to/api/{path}"), &format!("https://vixsrc.to/{path}")).is_ok_and(|v| v["src"].as_str().is_some_and(|s| s.starts_with("/embed/")))
        || get_from(&format!("https://vidvault.to/api/{path}"), "https://vidvault.to/").is_ok_and(|v| v["files"].as_array().is_some_and(|f| !f.is_empty()))
}

/// Does any provider have `path` (movie/<id> or tv/<id>/<s>/<e>)? No = three definite "not found"s and no stream.
fn has(path: &str) -> Answer {
    if has_new(path) { return Answer::Yes }
    let (mut no, mut failed, mut core, mut aether) = (0, 0, 0, false);
    let live: Vec<usize> = (0..SOURCES.len()).filter(|i| !resting(*i)).collect();
    for i in live {
        let s = SOURCES[i];
        let u = format!("{API}/api/{path}{}?source={s}&format=json", if s == "gucci" { "/" } else { "" });
        // a 5xx / time-out is asked once more, as the resolver does (cjget): it is noise more often than an answer
        let r = match get(&u, true) { Err(c) if c == 0 || c >= 500 => { std::thread::sleep(Duration::from_millis(400)); get(&u, true) } r => r };
        heard(i, &r);
        match r {
            Ok(v) if v["url"].as_str().is_some_and(|u| !u.is_empty()) => return Answer::Yes,
            Ok(_) | Err(404) => { no += 1; if s == "gucci" || s == "celine" { core += 1 } }
            Err(OFF) => {}
            Err(_) if s == "aether" => aether = true,
            Err(_) => failed += 1,
        }
    }
    // gucci and celine both "not found": the title may still be on aether only (10 of 42 titles that played on the box were), and aether
    // answers 502 for a title it lacks (14 of 14 dead shows) but also for a flaky moment. So ask aether twice more.
    if aether && core == 2 && no < 3 {
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(800));
            match get(&format!("{API}/api/{path}?source=aether&format=json"), true) { Ok(v) if v["url"].as_str().is_some_and(|u| !u.is_empty()) => return Answer::Yes, Err(c) if c == 0 || c >= 500 => {} _ => break }
        }
    }
    verdict(no, failed, core)
}

/// The providers' answers put together: `no` definite "not found"s, `failed` that did not answer (those switched off count as
/// neither), `core` how many of the two best (gucci, celine) said "not found". Both of those, or three of any, or everyone who
/// is on: the title is not there. Else nobody knows.
fn verdict(no: usize, failed: usize, core: usize) -> Answer {
    if core == 2 || no >= 3 || (no >= 2 && failed == 0) { Answer::No } else { Answer::Unknown }
}

pub fn probe(w: &Want) -> Answer {
    match find(w) {
        Err(()) => Answer::Unknown,
        Ok(None) => Answer::No,
        Ok(Some((ty, id))) => has(&if ty == "tv" { format!("tv/{id}/1/1") } else { format!("movie/{id}") }),
    }
}

fn now() -> i64 { crate::now() }

fn fresh(ok: bool, ts: i64, now: i64) -> bool { now - ts < if ok { RECHECK_OK } else { RETRY_NO } }
/// Nobody could tell: asked again after a day (it was asked again at every start, twice, for hours).
const RETRY_UNKNOWN: i64 = 86400;
/// Answers from before vixsrc / vidvault were asked (no "v"): a "no" there is not trusted (it hid M*A*S*H and Babylon 5).
const V: i64 = 3;   // 3: the search query is URL-encoded (2026-12-20); a "no" made before that is asked again
fn fresh_v(v: &Value, t: i64) -> bool {
    let Some(ok) = v["ok"].as_bool() else { return t - v["ts"].as_i64().unwrap_or(0) < RETRY_UNKNOWN };
    (ok || v["v"].as_i64().unwrap_or(0) >= V) && fresh(ok, v["ts"].as_i64().unwrap_or(0), t)
}

/// The "no" answers in memory: what `missing` last read of one store, kept current by `save`. Key presses ask here, never the
/// store: opening it, or waiting for a probe's commit to let go of it, held the UI thread 3 to 90 ms.
static NO: std::sync::Mutex<Option<(std::path::PathBuf, HashSet<String>)>> = std::sync::Mutex::new(None);
fn no() -> std::sync::MutexGuard<'static, Option<(std::path::PathBuf, HashSet<String>)>> { NO.lock().unwrap_or_else(|e| e.into_inner()) }
/// Title keys with a fresh "no", read from the store (the whole table: not for the UI thread). Empty when nothing was probed yet.
pub fn missing(db: &std::path::Path) -> HashSet<String> {
    let set = answers(db, false);
    *no() = Some((db.to_path_buf(), set.clone()));
    set
}
/// One title: does it have a fresh "no"? From memory; false until `missing` has read this store (data::load does).
pub fn is_missing(db: &std::path::Path, key: &str) -> bool { no().as_ref().is_some_and(|(d, s)| d == db && s.contains(key)) }
/// Title keys with a fresh "yes": a stream was found for them within the last weeks.
pub fn proven(db: &std::path::Path) -> HashSet<String> { answers(db, true) }

fn answers(db: &std::path::Path, want: bool) -> HashSet<String> {
    let Ok(c) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Default::default() };
    let Ok(mut q) = c.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file='playable'") else { return Default::default() };
    let t = now();
    q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|r| r.flatten().filter_map(|(k, j)| {
        let v: Value = serde_json::from_str(&j).ok()?;
        (v["ok"].as_bool() == Some(want) && fresh_v(&v, t)).then_some(k)
    }).collect()).unwrap_or_default()
}

fn known(c: &rusqlite::Connection, key: &str) -> bool {
    c.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='playable' AND key=?1", [key], |r| r.get::<_, String>(0)).ok()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .is_some_and(|v| fresh_v(&v, now()))
}

/// Remember an answer (not `Unknown`).
pub fn save(c: &rusqlite::Connection, key: &str, ok: bool) -> rusqlite::Result<usize> {
    if let Some((_, s)) = no().as_mut() { if ok { s.remove(key); } else { s.insert(key.into()); } }
    c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'playable', ?1, ?2)", rusqlite::params![key, json!({"ok": ok, "ts": now(), "v": V}).to_string()])
}

fn save_unknown(c: &rusqlite::Connection, key: &str) {
    if let Some((_, s)) = no().as_mut() { s.remove(key); }
    let _ = c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'playable', ?1, ?2)", rusqlite::params![key, json!({"ok": null, "ts": now()}).to_string()]);
}

/// A show's newest seasons (newest first, at most 3 asked): a season whose first episode no provider has is remembered
/// ('playable-season', "<title key>|<season>") and `gone_seasons` takes its episodes off the page. The first season
/// that has a stream (or an unclear answer) ends the walk: older ones are assumed to be there.
pub fn seasons(db: &std::path::Path, w: &Want, newest_first: &[i64]) {
    let Ok(c) = store::open(db) else { return };
    let Ok(Some((_, id))) = find(w) else { return };
    for s in newest_first.iter().filter(|s| **s >= 1).take(3) {
        let key = format!("{}|{s}", store::norm(&w.title));
        let ok = match has(&format!("tv/{id}/{s}/1")) { Answer::Yes => true, Answer::No => false, Answer::Unknown => return };
        let _ = c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'playable-season', ?1, ?2)", rusqlite::params![key, json!({"ok": ok, "ts": now(), "v": V}).to_string()]);
        if ok { return; }
    }
}

/// Seasons of `title_key` whose first episode no provider had within the last week.
pub fn gone_seasons(c: &rusqlite::Connection, title_key: &str) -> HashSet<i64> { gone_like(c, &format!("{title_key}|%")).remove(title_key).unwrap_or_default() }
/// The same for every title (not for the UI thread).
pub fn all_gone_seasons(c: &rusqlite::Connection) -> HashMap<String, HashSet<i64>> { gone_like(c, "%") }

fn gone_like(c: &rusqlite::Connection, like: &str) -> HashMap<String, HashSet<i64>> {
    let mut all: HashMap<String, HashSet<i64>> = HashMap::new();
    let Ok(mut q) = c.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file='playable-season' AND key LIKE ?1") else { return all };
    let t = now();
    if let Ok(rows) = q.query_map([like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        for (k, j) in rows.flatten() {
            let Ok(v) = serde_json::from_str::<Value>(&j) else { continue };
            if v["ok"].as_bool() != Some(false) || !fresh_v(&v, t) { continue; }
            if let Some((title, Ok(s))) = k.rsplit_once('|').map(|(a, b)| (a, b.parse())) { all.entry(title.into()).or_default().insert(s); }
        }
    }
    all
}

/// Play ended with "no stream" for this title: ask again right now whatever the stored answer was (a stale "yes" keeps a dead title
/// in the rows). Blocking; the caller runs it on a thread.
pub fn recheck(db: &std::path::Path, w: &Want) {
    let Ok(c) = store::open(db) else { return };
    let key = store::norm(&w.title);
    match probe(w) { Answer::Yes => { let _ = save(&c, &key, true); } Answer::No => { let _ = save(&c, &key, false); } Answer::Unknown => {} }
}

/// Focus / page-open check: answer this one title now if the background queue has not got to it, and look at a show's
/// newest seasons. Once per title per run (the caller keeps the set).
pub fn focus(db: &std::path::Path, w: Want, newest_seasons: Vec<i64>) {
    if let Ok(c) = store::open(db) {
        let key = store::norm(&w.title);
        if !known(&c, &key) {
            match probe(&w) { Answer::Yes => { let _ = save(&c, &key, true); } Answer::No => { let _ = save(&c, &key, false); } Answer::Unknown => save_unknown(&c, &key) }
        }
    }
    if w.kind != "movie" { seasons(db, &w, &newest_seasons); }
}

/// Probe `want` (priority order) off the UI thread, 4 at a time. What nobody could tell is left for a day; when no provider is
/// left to ask, the rest of the queue waits for the next start.
pub fn spawn(db: PathBuf, want: Vec<Want>) {
    // 4 workers on one queue: a probe mostly waits on the providers (502s and 12 s time-outs), so one at a time took ~3 s a title
    let mut seen = HashSet::new();
    let queue: std::collections::VecDeque<Want> = want.into_iter().filter(|w| seen.insert(store::norm(&w.title))).collect();
    let queue = std::sync::Arc::new(std::sync::Mutex::new(queue));
    let count = std::sync::Arc::new(std::sync::Mutex::new([0usize; 3]));
    for _ in 0..4 {
        let (db, queue, count) = (db.clone(), queue.clone(), count.clone());
        std::thread::spawn(move || {
            let Ok(c) = store::open(&db) else { return };
            let _ = c.busy_timeout(Duration::from_secs(5));
            loop {
                let next = if (0..SOURCES.len()).all(resting) { None } else { queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front() };
                let Some(w) = next else { break };
                let key = store::norm(&w.title);
                if known(&c, &key) { continue; }
                let i = match probe(&w) {
                    Answer::Yes => { let _ = save(&c, &key, true); 0 }
                    Answer::No => { let _ = save(&c, &key, false); 1 }
                    Answer::Unknown => { save_unknown(&c, &key); 2 }
                };
                count.lock().unwrap_or_else(|e| e.into_inner())[i] += 1;
                std::thread::sleep(Duration::from_millis(300));
            }
            // the last worker out says how it went, in one line
            if std::sync::Arc::strong_count(&count) == 1 {
                let [yes, no, unknown] = *count.lock().unwrap_or_else(|e| e.into_inner());
                if yes + no + unknown > 0 { eprintln!("playable check: {yes} play, {no} do not, {unknown} could not be told, {} left for the next start", queue.lock().unwrap_or_else(|e| e.into_inner()).len()); }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_search_hit_is_the_same_title_and_year() {
        let res = json!({"results": [
            {"id": 10908, "type": "movie", "title": "Inferno", "date": "1999-09-25"},
            {"id": 207932, "type": "movie", "title": "Inferno", "date": "2016-10-13"},
            {"id": 5919, "type": "movie", "title": "The Towering Inferno", "date": "1974-12-14"}]});
        let w = |t: &str, y: &str| Want { title: t.into(), year: y.into(), kind: "movie".into() };
        assert_eq!(pick(&w("Inferno", "2016"), &res), Some(("movie".into(), 207932)));
        assert_eq!(pick(&w("Inferno", ""), &res), Some(("movie".into(), 10908)), "no year: the first exact title");
        assert_eq!(pick(&w("Dante's Inferno", "2016"), &res), None, "a different title is not a hit");
        assert_eq!(pick(&w("The Inferno", "2016"), &res), Some(("movie".into(), 207932)), "a leading The is dropped");
    }
    #[test]
    fn providers_that_are_off_do_not_block_an_answer() {
        assert_eq!(verdict(3, 1, 0), Answer::No);
        assert_eq!(verdict(2, 1, 2), Answer::No, "both of the best");
        assert_eq!(verdict(2, 0, 1), Answer::No, "everyone who is on said no");
        assert_eq!(verdict(2, 1, 1), Answer::Unknown);
        assert_eq!(verdict(0, 0, 0), Answer::Unknown, "nobody is on");
        let i = 1;
        heard(i, &Err(502)); assert!(!resting(i));
        for _ in 0..4 { heard(i, &Err(0)); }
        assert!(resting(i), "five failures in a row");
        heard(5, &Err(OFF)); assert!(resting(5));
    }
    #[test]
    fn a_no_is_known_without_the_store() {
        let file = std::env::temp_dir().join(format!("ltv-no-{}.db", std::process::id()));
        let db = store::open(&file).unwrap();
        save(&db, "triangle", false).unwrap();
        assert!(missing(&file).contains("triangle") && is_missing(&file, "triangle"));
        save(&db, "triangle", true).unwrap();
        assert!(!is_missing(&file, "triangle"), "a later yes is heard at once");
        drop(db);
        let _ = std::fs::remove_file(file);
    }
    #[test]
    fn answers_age_out() {
        assert!(fresh(false, 100, 100 + RETRY_NO - 1) && !fresh(false, 100, 100 + RETRY_NO));
        let db = store::open(std::path::Path::new(":memory:")).unwrap();
        save(&db, "triangle", false).unwrap();
        assert!(known(&db, "triangle") && !known(&db, "other"));
        let old = |ok: bool| json!({"ok": ok, "ts": now()});
        assert!(!fresh_v(&old(false), now()), "a no from before the new sources is asked again");
        assert!(fresh_v(&old(true), now()), "an old yes still stands");
        save_unknown(&db, "murky");
        assert!(known(&db, "murky"), "not asked again today");
        assert!(!fresh_v(&json!({"ok": null, "ts": now() - RETRY_UNKNOWN}), now()));
    }
    /// live: `cargo test -p ltv-core --lib live_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_probe() {
        let w = |t: &str, y: &str, k: &str| Want { title: t.into(), year: y.into(), kind: k.into() };
        eprintln!("Inferno {:?}", probe(&w("Inferno", "2016", "movie")));
        eprintln!("Breaking Bad {:?}", probe(&w("Breaking Bad", "2008", "show")));
        eprintln!("Triangle {:?}", probe(&w("Triangle", "", "show")));
        eprintln!("M*A*S*H {:?}", probe(&w("M*A*S*H", "1972", "show")));
        for (t, y) in [("Fast & Furious 6", "2013"), ("Léon: The Professional", "1994"), ("Bill & Ted's Bogus Journey", "1991"), ("Full Metal Jacket", "1987")] { eprintln!("{t} {:?}", probe(&w(t, y, "movie"))); }
        eprintln!("Babylon 5 {:?}", probe(&w("Babylon 5", "1993", "show")));
        for t in ["Curb Your Enthusiasm", "Frasier", "Reba", "Party Down", "Coven Academy"] { eprintln!("{t} {:?}", probe(&w(t, "", "show"))); }
    }
}
