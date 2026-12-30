//! Backdrop backfill: titles with no alternative art get one looked up in the background, the way the old hub's
//! backdrops.py did (keyless sources only): JustWatch for shows and movies, the AniList banner for anime.
//! One lookup every 2 s on its own thread; answers (empty ones too, retried after 3 days) go into the store's
//! `backdrops` table, so each title is asked once. Only https URLs on the image allowlist are kept.
//! Every backdrop JustWatch has (up to ART_MAX) is kept, merged with what the store had: the rest shuffle's variety.
//! Entries from before that (meta without "v": 2) are asked once more.
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};

const UA: &str = "Mozilla/5.0";
const RETRY_EMPTY: i64 = 3 * 86400;
/// Backdrops kept per title.
const ART_MAX: usize = 8;
const JW: &str = "query($q:String!){popularTitles(country:US,first:5,filter:{searchQuery:$q}){edges{node{objectType ... on MovieOrShow{content(country:US,language:\"en\"){title originalReleaseYear shortDescription posterUrl backdrops{backdropUrl}}}}}}}";

/// `kind` "movie" / "show" keeps JustWatch to that type (Jury Duty the 2023 series must not get the 1995 film's art); "" = any.
pub struct Want { pub title: String, pub anime: bool, pub year: String, pub kind: String }

/// Title key with a leading article dropped (hub `_tk`).
fn tk(t: &str) -> String {
    let k = store::norm(t);
    k.strip_prefix("the ").or_else(|| k.strip_prefix("a ")).map(String::from).unwrap_or(k)
}

pub(crate) fn post(url: &str, body: Value) -> Result<Value, ureq::Error> {
    if url.contains("justwatch") && crate::enrich::jw_off() { return Err(std::io::Error::other("QA: JustWatch is off").into()); }
    let r = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_secs(10)).build()
        .post(url).set("User-Agent", UA).set("Content-Type", "application/json").set("Accept", "application/json")
        .send_string(&body.to_string())?;
    Ok(serde_json::from_str(&r.into_string()?).unwrap_or(Value::Null))
}

/// AniList answers a search that finds nothing with HTTP 404: that is "no such anime" (Null), not a failure, so the lookup goes
/// on to JustWatch and the answer is stored. Rate limits and outages stay errors (asked again next start).
fn anilist(body: Value) -> Result<Value, ureq::Error> {
    match post("https://graphql.anilist.co", body) { Err(ureq::Error::Status(404, _)) => Ok(Value::Null), r => r }
}
/// JustWatch backdrops for `w` (first = best): title match by key, the closest year when several match.
pub fn justwatch_pick(w: &Want, r: &Value) -> Vec<String> { justwatch_all(w, r).unwrap_or_default() }

/// The JustWatch entry that is `w`: same title key and kind, the closest year when several match.
fn justwatch_match<'a>(w: &Want, r: &'a Value) -> Option<&'a Value> {
    let yr: i64 = w.year.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let want = tk(&w.title);
    let other = |n: &Value| matches!((w.kind.as_str(), n["objectType"].as_str()), ("movie", Some("SHOW")) | ("show", Some("MOVIE")));
    r["data"]["popularTitles"]["edges"].as_array()?.iter().map(|e| &e["node"])
        // (no year known: the kind was a guess too ("Crime in Progress", a series the player reported without an episode))
        .filter(|n| w.year.is_empty() || !other(n))
        .filter(|n| n["content"]["title"].as_str().is_some_and(|t| tk(t) == want))
        .min_by_key(|n| (other(n), n["content"]["originalReleaseYear"].as_i64().filter(|_| yr > 0).map_or(99, |y| (y - yr).abs())))
}

fn justwatch_all(w: &Want, r: &Value) -> Option<Vec<String>> {
    justwatch_match(w, r)?["content"]
        ["backdrops"].as_array()?.iter().filter_map(|b| b["backdropUrl"].as_str()).take(ART_MAX)
        .map(|u| format!("https://images.justwatch.com{}", u.replace("{profile}", "s1440").replace("{format}", "jpg"))).collect::<Vec<_>>().into()
}

/// Every backdrop found, best first: the AniList banner for anime, then JustWatch's.
fn lookup(w: &Want) -> Result<Vec<(String, &'static str)>, ureq::Error> {
    let mut out = vec![];
    if w.anime {
        let r = anilist(json!({"query": "query($s:String){Media(search:$s,type:ANIME){bannerImage}}", "variables": {"s": w.title}}))?;
        if let Some(b) = r["data"]["Media"]["bannerImage"].as_str() { out.push((b.to_string(), "anilist")); }
    }
    let r = post("https://apis.justwatch.com/graphql", json!({"query": JW, "variables": {"q": w.title}}))?;
    out.extend(justwatch_pick(w, &r).into_iter().map(|u| (u, "justwatch")));
    Ok(out)
}

/// Keys that need no lookup: a stored backdrop, or an empty answer younger than RETRY_EMPTY.
pub(crate) fn known(db: &rusqlite::Connection, now: i64) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut st = db.prepare("SELECT k, ts, meta FROM backdrops WHERE profile_id=1")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<f64>>(1)?, r.get::<_, Option<String>>(2)?)))?;
    Ok(rows.flatten().filter_map(|(k, ts, meta)| {
        let m = meta.and_then(|m| serde_json::from_str::<Value>(&m).ok()).unwrap_or(Value::Null);
        let has = m["b"].as_array().is_some_and(|b| !b.is_empty()) && m["v"].as_i64() == Some(2);
        (has || now - ts.unwrap_or(0.0) as i64 <= RETRY_EMPTY).then_some(k?)
    }).collect())
}

/// Store `found` for `key`, after whatever the store already had for it (that stays first: browse keeps its art).
pub(crate) fn save(db: &rusqlite::Connection, key: &str, now: i64, found: &[(String, &str)]) -> rusqlite::Result<()> {
    let old: Value = db.query_row("SELECT meta FROM backdrops WHERE profile_id=1 AND k=?1", [key], |r| r.get::<_, Option<String>>(0))
        .ok().flatten().and_then(|m| serde_json::from_str(&m).ok()).unwrap_or(Value::Null);
    let (mut b, mut src): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let old_b = old["b"].as_array().cloned().unwrap_or_default();
    for (i, u) in old_b.iter().enumerate() {
        if let Some(u) = u.as_str() { b.push(u.into()); src.push(old["src"][i].as_str().unwrap_or("").into()); }
    }
    for (u, s) in found { if !b.contains(u) { b.push(u.clone()); src.push(s.to_string()); } }
    b.truncate(ART_MAX + 2); src.truncate(ART_MAX + 2);
    let meta = json!({"b": b, "src": src, "v": 2});
    db.execute("DELETE FROM backdrops WHERE profile_id=1 AND k=?1", [key])?;
    db.execute("INSERT INTO backdrops(profile_id, ord, k, ts, meta) VALUES (1, (SELECT coalesce(max(ord), 0) + 1 FROM backdrops WHERE profile_id=1), ?1, ?2, ?3)",
               rusqlite::params![key, now, meta.to_string()])?;
    Ok(())
}

/// Look up backdrops for `want` (in priority order) on a background thread; `found(title, url)` runs on that thread.
pub fn spawn(db: PathBuf, want: Vec<Want>, allowed: fn(&str) -> bool, found: impl Fn(String, String) + Send + 'static) {
    std::thread::spawn(move || {
        let Ok(conn) = store::open(&db) else { return };
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let Ok(known) = known(&conn, now()) else { return };
        let mut seen = std::collections::HashSet::new();
        for w in want {
            let key = store::norm(&w.title);
            if known.contains(&key) || !seen.insert(key.clone()) { continue; }
            std::thread::sleep(Duration::from_secs(2));
            match lookup(&w) {
                Ok(hit) => {
                    let hit: Vec<_> = hit.into_iter().filter(|(u, _)| allowed(u)).collect();
                    let _ = save(&conn, &key, now(), &hit);
                    if let Some((u, _)) = hit.into_iter().next() { found(w.title, u); }
                }
                // offline or rate limited: nothing is stored, the title is asked again next start
                Err(_) => std::thread::sleep(Duration::from_secs(30)),
            }
        }
    });
}

/// AniList's description as plain text: a leading italic editor's note ("<i>Was bundled with the manga.</i>") dropped,
/// tags out ("<br>", "<i>"), the "(Source: ...)" credit and blank lines dropped.
pub fn plain(d: &str) -> String {
    let d = d.trim_start();
    let d = match d.strip_prefix("<i>").and_then(|r| r.split_once("</i>")) { Some((_, rest)) if !plain(rest).is_empty() => rest, _ => d };
    let mut out = String::new();
    let mut tag = false;
    for c in d.chars() {
        match c { '<' => tag = true, '>' if tag => { tag = false; out.push(' ') } _ if !tag => out.push(c), _ => {} }
    }
    let out = crate::data::entities(&out.split_whitespace().collect::<Vec<_>>().join(" "));
    let cut = ["(Source:", "[Written by", "(Note:"].iter().filter_map(|m| out.find(m)).min().unwrap_or(out.len());
    out[..cut].trim().to_string()
}

/// A summary for `w` (the catalog has none): AniList for anime, JustWatch's short description for the rest. "" = none.
fn describe(w: &Want) -> Result<String, ureq::Error> {
    if w.anime {
        let r = anilist(json!({"query": "query($s:String){Media(search:$s,type:ANIME){description(asHtml:false)}}", "variables": {"s": w.title}}))?;
        let d = plain(r["data"]["Media"]["description"].as_str().unwrap_or(""));
        if !d.is_empty() { return Ok(d); }
    }
    let r = post("https://apis.justwatch.com/graphql", json!({"query": JW, "variables": {"q": w.title}}))?;
    Ok(justwatch_match(w, &r).and_then(|n| n["content"]["shortDescription"].as_str()).map(plain).unwrap_or_default())
}

/// Summaries the catalog lacks (the Anime page had titles with an empty description), looked up the same way as the
/// backdrops: one every 2 s on its own thread, kept in `raw` ('summaries', title key) as {"d", "ts", "v": 2} (older entries are asked again); data.rs reads
/// them at the next start. Empty answers are asked again after RETRY_EMPTY.
pub fn spawn_summaries(db: PathBuf, want: Vec<Want>) {
    std::thread::spawn(move || {
        let Ok(conn) = store::open(&db) else { return };
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut seen = std::collections::HashSet::new();
        for w in want {
            let key = store::norm(&w.title);
            if !seen.insert(key.clone()) || summary_known(&conn, &key, now()) { continue; }
            std::thread::sleep(Duration::from_secs(2));
            match describe(&w) {
                Ok(d) => { let _ = save_summary(&conn, &key, &d, now()); }
                Err(_) => std::thread::sleep(Duration::from_secs(30)),
            }
        }
    });
}

/// A poster for a title the catalog has none for (My List showed "Domestic Girlfriend" as bare text): the AniList cover for
/// anime, JustWatch's poster otherwise, then TVmaze's for a show. Stored in `raw` ('posters', title key) as {"p", "k" kind, "y" year, "ts"}; an empty answer is asked
/// again after RETRY_EMPTY. data::load uses it when the title has no poster of its own.
pub fn spawn_posters(db: PathBuf, want: Vec<Want>, allowed: fn(&str) -> bool) {
    std::thread::spawn(move || {
        let Ok(conn) = store::open(&db) else { return };
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut seen = std::collections::HashSet::new();
        for w in want {
            let key = store::norm(&w.title);
            if !seen.insert(key.clone()) || poster_known(&conn, &key, now()) { continue; }
            std::thread::sleep(Duration::from_secs(2));
            match find_poster(&w) {
                Ok(f) => { let (p, k, y) = f.filter(|f| allowed(&f.0)).unwrap_or_default();
                    let _ = conn.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'posters', ?1, ?2)", rusqlite::params![key, json!({"p": p, "k": k, "y": y, "ts": now(), "v": 2}).to_string()]); }
                Err(_) => std::thread::sleep(Duration::from_secs(30)),
            }
        }
    });
}
/// (poster, "movie" / "show", year)
type Poster = (String, String, String);
fn find_poster(w: &Want) -> Result<Option<Poster>, ureq::Error> {
    if w.anime {
        let r = anilist(json!({"query": "query($s:String){Media(search:$s,type:ANIME){coverImage{extraLarge}}}", "variables": {"s": w.title}}))?;
        if let Some(p) = r["data"]["Media"]["coverImage"]["extraLarge"].as_str() { return Ok(Some((p.to_string(), String::new(), String::new()))); }
    }
    let jw = post("https://apis.justwatch.com/graphql", json!({"query": JW, "variables": {"q": w.title}}));
    if let Some(p) = jw.as_ref().ok().and_then(|r| justwatch_poster(w, r)) { return Ok(Some(p)); }
    if !w.anime && (w.kind != "movie" || w.year.is_empty()) {
        let r = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build().get("https://api.tvmaze.com/search/shows").query("q", &w.title).call()?;
        if let Some(p) = tvmaze_poster(w, &serde_json::from_str(&r.into_string()?).unwrap_or(Value::Null)) { return Ok(Some(p)); }
    }
    jw.map(|_| None)
}
fn justwatch_poster(w: &Want, r: &Value) -> Option<Poster> {
    let n = justwatch_match(w, r)?;
    let u = n["content"]["posterUrl"].as_str()?;
    let kind = match n["objectType"].as_str() { Some("MOVIE") => "movie", Some("SHOW") => "show", _ => "" };
    Some((format!("https://images.justwatch.com{}", u.replace("{profile}", "s718").replace("{format}", "jpg")), kind.into(),
          n["content"]["originalReleaseYear"].as_i64().map(|y| y.to_string()).unwrap_or_default()))
}
/// The show of exactly this name (and year, when one is known).
fn tvmaze_poster(w: &Want, r: &Value) -> Option<Poster> {
    r.as_array()?.iter().map(|x| &x["show"]).find_map(|s| {
        let year = s["premiered"].as_str()?.get(..4)?;
        if tk(s["name"].as_str()?) != tk(&w.title) || !(w.year.is_empty() || w.year.starts_with(year)) { return None; }
        Some((s["image"]["medium"].as_str()?.to_string(), "show".into(), year.to_string()))
    })
}
fn poster_known(db: &rusqlite::Connection, key: &str, now: i64) -> bool {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='posters' AND key=?1", [key], |r| r.get::<_, String>(0)).ok()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .is_some_and(|v| v["p"].as_str().is_some_and(|p| !p.is_empty()) || v["v"].as_i64() == Some(2) && now - v["ts"].as_i64().unwrap_or(0) <= RETRY_EMPTY)
}

fn summary_known(db: &rusqlite::Connection, key: &str, now: i64) -> bool {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='summaries' AND key=?1", [key], |r| r.get::<_, String>(0)).ok()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .is_some_and(|v| v["v"].as_i64() == Some(2) && (v["d"].as_str().is_some_and(|d| !d.is_empty()) || now - v["ts"].as_i64().unwrap_or(0) <= RETRY_EMPTY))
}

fn save_summary(db: &rusqlite::Connection, key: &str, d: &str, now: i64) -> rusqlite::Result<usize> {
    db.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'summaries', ?1, ?2)", rusqlite::params![key, json!({"d": d, "ts": now, "v": 2}).to_string()])
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_summaries_are_cleaned_and_asked_once() {
        assert_eq!(plain("Oreki is asked to <i>find</i> it.<br><br>\n(Source: Crunchyroll)"), "Oreki is asked to find it.");
        assert_eq!(plain("Tom &amp; Jerry"), "Tom & Jerry");
        assert_eq!(plain("<i>Was bundled with volume 3.</i><br>\n<br>\nOreki goes to the pool."), "Oreki goes to the pool.", "the editor's note goes");
        assert_eq!(plain("<i>Only a note.</i>"), "Only a note.", "an all-italic description stays");
        let db = store::open(std::path::Path::new(":memory:")).unwrap();
        save_summary(&db, "hyouka", "Oreki...", 1000).unwrap();
        save_summary(&db, "nope", "", 1000).unwrap();
        assert!(summary_known(&db, "hyouka", 1000 + 10 * RETRY_EMPTY));
        assert!(summary_known(&db, "nope", 1000 + 5) && !summary_known(&db, "nope", 1000 + RETRY_EMPTY + 5), "an empty answer is retried later");
        assert!(!summary_known(&db, "other", 1000));
        db.execute("INSERT OR REPLACE INTO raw VALUES (1, 'summaries', 'old', '{\"d\":\"Was bundled...\",\"ts\":1000}')", []).unwrap();
        assert!(!summary_known(&db, "old", 1001), "a first-version answer is asked again");
    }

    use super::*;

    #[test]
    fn justwatch_matches_title_then_nearest_year() {
        let r = json!({"data": {"popularTitles": {"edges": [
            {"node": {"content": {"title": "Other Show", "originalReleaseYear": 2011, "backdrops": [{"backdropUrl": "/backdrop/1/{profile}/x.{format}"}]}}},
            {"node": {"content": {"title": "The Office", "originalReleaseYear": 2001, "backdrops": [{"backdropUrl": "/backdrop/uk/{profile}/o.{format}"}]}}},
            {"node": {"content": {"title": "Office", "originalReleaseYear": 2005, "backdrops": [{"backdropUrl": "/backdrop/us/{profile}/o.{format}"}]}}},
        ]}}});
        let w = Want { title: "The Office".into(), anime: false, year: "2005".into(), kind: String::new() };
        assert_eq!(justwatch_pick(&w, &r), ["https://images.justwatch.com/backdrop/us/s1440/o.jpg"]);
        assert!(justwatch_pick(&Want { title: "Nope".into(), anime: false, year: String::new(), kind: String::new() }, &r).is_empty());
    }

    #[test]
    fn justwatch_keeps_to_the_kind() {
        let r = json!({"data": {"popularTitles": {"edges": [
            {"node": {"objectType": "MOVIE", "content": {"title": "Jury Duty", "originalReleaseYear": 1995, "backdrops": [{"backdropUrl": "/backdrop/film/{profile}/j.{format}"}]}}},
            {"node": {"objectType": "SHOW", "content": {"title": "Jury Duty", "originalReleaseYear": 2023, "backdrops": [{"backdropUrl": "/backdrop/show/{profile}/j.{format}"}]}}},
        ]}}});
        let w = |kind: &str| Want { title: "Jury Duty".into(), anime: false, year: String::new(), kind: kind.into() };
        assert_eq!(justwatch_pick(&w("show"), &r), ["https://images.justwatch.com/backdrop/show/s1440/j.jpg"]);
        assert_eq!(justwatch_pick(&w("movie"), &r), ["https://images.justwatch.com/backdrop/film/s1440/j.jpg"]);
        assert_eq!(justwatch_pick(&w(""), &r).len(), 1);
    }

    #[test]
    fn justwatch_poster_is_the_titles_own() {
        let r = json!({"data": {"popularTitles": {"edges": [
            {"node": {"objectType": "SHOW", "content": {"title": "Other", "posterUrl": "/poster/1/{profile}/o.{format}"}}},
            {"node": {"objectType": "SHOW", "content": {"title": "Domestic Girlfriend", "posterUrl": "/poster/2/{profile}/d.{format}"}}},
        ]}}});
        let w = Want { title: "Domestic Girlfriend".into(), anime: false, year: String::new(), kind: "show".into() };
        assert_eq!(justwatch_poster(&w, &r).map(|p| p.0).as_deref(), Some("https://images.justwatch.com/poster/2/s718/d.jpg"));
        // a guessed kind (no year) finds the series; a known film does not become one
        let film = |year: &str| Want { title: "Domestic Girlfriend".into(), anime: false, year: year.into(), kind: "movie".into() };
        assert_eq!(justwatch_poster(&film(""), &r).unwrap().1, "show");
        assert_eq!(justwatch_poster(&film("2019"), &r), None);
        let tv = json!([{"show": {"name": "Crime in Progress: More", "premiered": "2020-01-01", "image": {"medium": "https://static.tvmaze.com/1.jpg"}}},
            {"show": {"name": "Crime in Progress", "premiered": "2026-01-01", "image": {"medium": "https://static.tvmaze.com/2.jpg"}}}]);
        let c = |year: &str| Want { title: "Crime in Progress".into(), anime: false, year: year.into(), kind: "movie".into() };
        assert_eq!(tvmaze_poster(&c(""), &tv), Some(("https://static.tvmaze.com/2.jpg".into(), "show".into(), "2026".into())));
        assert_eq!(tvmaze_poster(&c("1999"), &tv), None);
        assert_eq!(justwatch_poster(&Want { title: "Nope".into(), ..w }, &r), None);
    }

    #[test]
    fn answers_are_stored_once() {
        let p = std::env::temp_dir().join(format!("ltv-backfill-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let db = store::open(&p).unwrap();
        save(&db, "a", 1000, &[("https://images.justwatch.com/x.jpg".into(), "justwatch")]).unwrap();
        save(&db, "a", 1000, &[("https://images.justwatch.com/y.jpg".into(), "justwatch"), ("https://images.justwatch.com/x.jpg".into(), "justwatch")]).unwrap();
        let m: String = db.query_row("SELECT meta FROM backdrops WHERE k='a'", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&m).unwrap()["b"], json!(["https://images.justwatch.com/x.jpg", "https://images.justwatch.com/y.jpg"]), "merged, old art first");
        save(&db, "b", 1000, &[]).unwrap();
        save(&db, "b", 1000 + RETRY_EMPTY + 5, &[]).unwrap(); // re-asked: still one row
        let k = known(&db, 1000 + RETRY_EMPTY + 10).unwrap();
        assert!(k.contains("a") && k.contains("b"));
        assert!(!known(&db, 1000 + 2 * RETRY_EMPTY + 10).unwrap().contains("b"), "an empty answer is retried later");
        let n: i64 = db.query_row("SELECT count(*) FROM backdrops", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let _ = std::fs::remove_file(&p);
    }
}
