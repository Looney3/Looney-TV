//! Movie and show facts for the recommender, from JustWatch (keyless, like backfill.rs): the IMDb score and vote count,
//! clean genres, and JustWatch's own "similar titles" (with poster and where they stream, so a similar title the
//! catalog lacks can still be shown and played). One lookup every 2 s on a background thread, the user's own titles
//! (liked, watched, listed) first; answers go into raw('jw.json', key) and are asked again after REFRESH (empty ones
//! after RETRY_EMPTY). data.rs reads them on every build (`load`, `apply`).
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf, time::Duration};

const FILE: &str = "jw.json";
/// The whole answer with its similar-title cards (~11 KB a title, 58 MB over the catalog), read one title at a time;
/// FILE keeps only their names, because every start reads all of it.
const FULL: &str = "jwsim.json";
const REFRESH: i64 = 30 * 86400;
const RETRY_EMPTY: i64 = 7 * 86400;
/// Similar titles kept per title.
pub const SIM_MAX: usize = 20;
const Q: &str = "query($q:String!){popularTitles(country:US,first:5,filter:{searchQuery:$q}){edges{node{objectType ... on MovieOrShow{\
content(country:US,language:\"en\"){title originalReleaseYear genres{shortName} scoring{imdbScore imdbVotes}} \
offers(country:US,platform:WEB){monetizationType standardWebURL package{clearName}} \
similarTitlesV2(country:US,first:20){edges{node{objectType ... on MovieOrShow{content(country:US,language:\"en\"){title originalReleaseYear posterUrl shortDescription genres{shortName} scoring{imdbScore imdbVotes}} \
offers(country:US,platform:WEB){monetizationType standardWebURL package{clearName}}}}}}}}}}}";

/// What JustWatch knows about one title. `sim` cards are catalog-shaped JSON (title, year, kind, poster, summary,
/// genres, rating, targets) so data.rs can turn them into Items with its own `item()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts { pub imdb: f64, pub votes: i64, pub genres: Vec<String>, pub sim: Vec<Value>,
                   /// Where the title itself plays today with a plan or free (no rent / buy, no add-on channel): None = asked
                   /// before offers were recorded (data.rs then trusts the catalog).
                   pub offers: Option<Vec<String>>,
                   /// Which work the answer is about ("2014", "show"); "" = recorded before this was kept. The store has one answer
                   /// per title, so The Flash (2023) got the 2014 show's Netflix page behind Play.
                   pub year: String, pub kind: String }

/// Included offers only, on services the launcher knows: subscription (FLATRATE) or free (FREE / ADS). Rent and buy are
/// left out, and so are add-on channels ("MovieSphere+ Amazon Channel" links to watch.amazon.com but is not in Prime).
pub(crate) fn included(offers: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for o in offers.as_array().into_iter().flatten() {
        if !matches!(o["monetizationType"].as_str(), Some("FLATRATE" | "FREE" | "ADS")) { continue; }
        if o["package"]["clearName"].as_str().is_some_and(|n| n.to_lowercase().contains("channel")) { continue; }
        let Some(u) = o["standardWebURL"].as_str().filter(|u| crate::data::service_for(u).is_some()) else { continue };
        if !out.iter().any(|x| x == u) { out.push(u.to_string()); }
    }
    out
}

/// JustWatch genre codes in the store's own (lowercase) words, so THEMES and the taste model read them as before.
fn genre(code: &str) -> &'static [&'static str] {
    match code {
        "act" => &["action", "adventure"], "ani" => &["animation"], "cmy" => &["comedy"], "crm" => &["crime"], "doc" => &["documentary"],
        "drm" => &["drama"], "fnt" => &["fantasy"], "hst" => &["history"], "hrr" => &["horror"], "fml" => &["family"], "msc" => &["music"],
        "trl" => &["thriller"], "rma" => &["romance"], "scf" => &["sci-fi"], "spt" => &["sport"], "war" => &["war"], "wsn" => &["western"],
        "rly" => &["reality"], _ => &[],
    }
}

pub(crate) fn genres(c: &Value) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for g in c["genres"].as_array().into_iter().flatten().filter_map(|g| g["shortName"].as_str()).flat_map(genre) {
        if !v.iter().any(|x| x == g) { v.push(g.to_string()); }
    }
    v
}

fn kind(object_type: Option<&str>) -> &'static str { if object_type == Some("MOVIE") { "movie" } else { "show" } }

/// Latin accents folded ("Déjà Vu" -> "Deja Vu"): store::norm drops non-ASCII letters, so the catalog's "Deja Vu" and
/// JustWatch's "Déjà Vu" would never meet. Similar titles are stored folded for the same reason.
pub fn fold(t: &str) -> String {
    t.chars().map(|c| match c {
        'à'..='å' => 'a', 'À'..='Å' => 'A', 'ç' => 'c', 'Ç' => 'C', 'è'..='ë' => 'e', 'È'..='Ë' => 'E', 'ì'..='ï' => 'i', 'Ì'..='Ï' => 'I',
        'ñ' => 'n', 'Ñ' => 'N', 'ò'..='ö' | 'ø' | 'ō' => 'o', 'Ò'..='Ö' | 'Ø' | 'Ō' => 'O', 'ù'..='ü' | 'ū' => 'u', 'Ù'..='Ü' | 'Ū' => 'U', 'ý' | 'ÿ' => 'y',
        '’' => '\'', c => c,
    }).collect()
}

/// Title key with a leading article dropped.
fn tk(t: &str) -> String {
    let k = store::norm(&fold(t));
    k.strip_prefix("the ").or_else(|| k.strip_prefix("a ")).map(String::from).unwrap_or(k)
}

/// The search hit that is this title: same key and kind ("movie" / "show"; "" = any), the closest year.
fn pick<'a>(r: &'a Value, title: &str, year: &str, want_kind: &str) -> Option<&'a Value> {
    let yr: i64 = year.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let want = tk(title);
    r["data"]["popularTitles"]["edges"].as_array()?.iter().map(|e| &e["node"])
        .filter(|n| want_kind.is_empty() || kind(n["objectType"].as_str()) == want_kind)
        .filter(|n| n["content"]["title"].as_str().is_some_and(|t| tk(t) == want))
        .map(|n| (n["content"]["originalReleaseYear"].as_i64().filter(|_| yr > 0).map_or(99, |y| (y - yr).abs()), n))
        // years apart it is another work of the same name: its offers put the wrong film behind Play
        .filter(|(d, _)| *d <= 2 || *d == 99).min_by_key(|x| x.0).map(|x| x.1)
}

/// The facts in one search answer (None: JustWatch has no such title).
pub fn parse(r: &Value, title: &str, year: &str, want_kind: &str) -> Option<Facts> {
    let n = pick(r, title, year, want_kind)?;
    let c = &n["content"];
    let sim = n["similarTitlesV2"]["edges"].as_array().into_iter().flatten().map(|e| &e["node"]).filter_map(|s| {
        let c = &s["content"];
        let t = fold(c["title"].as_str().filter(|t| !t.is_empty())?);
        let poster = c["posterUrl"].as_str().map(|p| format!("https://images.justwatch.com{}", p.replace("{profile}", "s592").replace("{format}", "jpg")))?;
        // where it streams with the plan (no rent / buy), only on services the launcher knows
        let targets: Vec<Value> = included(&s["offers"]).into_iter().map(|u| json!({"url": u})).collect();
        Some(json!({"title": t, "year": c["originalReleaseYear"].as_i64().map(|y| y.to_string()).unwrap_or_default(),
                    "kind": kind(s["objectType"].as_str()), "poster": poster, "summary": c["shortDescription"].as_str().unwrap_or(""),
                    "genres": genres(c), "rating": c["scoring"]["imdbScore"].as_f64().unwrap_or(0.0),
                    "votes": c["scoring"]["imdbVotes"].as_f64().unwrap_or(0.0) as i64, "targets": targets}))
    }).take(SIM_MAX).collect();
    Some(Facts { imdb: c["scoring"]["imdbScore"].as_f64().unwrap_or(0.0), votes: c["scoring"]["imdbVotes"].as_f64().unwrap_or(0.0) as i64, genres: genres(c), sim, offers: Some(included(&n["offers"])),
                 year: c["originalReleaseYear"].as_i64().map(|y| y.to_string()).unwrap_or_default(), kind: kind(n["objectType"].as_str()).into() })
}

fn slim(mut v: Value) -> Value {
    if let Some(a) = v["sim"].as_array_mut() { for c in a { *c = json!({"title": store::norm(c["title"].as_str().unwrap_or_default())}); } }
    v
}

fn put(db: &rusqlite::Connection, key: &str, rec: Value) -> rusqlite::Result<()> {
    let sql = "INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)";
    if rec["sim"].as_array().is_some_and(|a| !a.is_empty()) { db.execute(sql, [FULL, key, &rec.to_string()])?; }
    db.execute(sql, [FILE, key, &slim(rec).to_string()])?;
    Ok(())
}

/// Facts from a whole list (apps.rs): kept only where no answer about the title is stored yet.
pub(crate) fn put_new(db: &rusqlite::Connection, key: &str, f: &Facts, now: i64) -> rusqlite::Result<()> {
    db.execute("INSERT OR IGNORE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", [FILE, key, &to_json(f, now).to_string()]).map(|_| ())
}

/// Once per store: answers saved whole under FILE (before FULL existed) are split, a few at a time so no other writer waits long.
fn split(db: &rusqlite::Connection) -> rusqlite::Result<usize> {
    let keys: Vec<String> = db.prepare("SELECT key FROM raw WHERE profile_id=1 AND file=?1 AND json_extract(json,'$.sim[0].poster') IS NOT NULL")?
        .query_map([FILE], |r| r.get(0))?.flatten().collect();
    for c in keys.chunks(100) {
        let t = db.unchecked_transaction()?;   // (an error drops it: rolled back, tried again at the next start)
        for k in c {
            let j: String = t.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=?1 AND key=?2", [FILE, k], |r| r.get(0))?;
            if let Ok(v) = serde_json::from_str(&j) { put(&t, k, v)?; }
        }
        t.commit()?;
    }
    Ok(keys.len())
}

/// Answers kept before "which work is this about" was (year, kind) stood for every work of the name: The Vow (2012, a film)
/// got the 2020 series' page, The Addams Family of 1964 the 1991 film's. Whose an answer is shows in its own addresses: the
/// catalogs and the similar-title cards name the year and kind for each. Once per store.
/// ponytail: an answer whose addresses nothing else names (about 1 in 18) stays as it was, until it is asked again.
pub fn attribute(db: &rusqlite::Connection) -> rusqlite::Result<usize> {
    const DONE: &str = "jw-attributed";
    if db.query_row("SELECT 1 FROM raw WHERE profile_id=1 AND file=?1", [DONE], |_| Ok(())).is_ok() { return Ok(0); }
    let base = |u: &str| u.split("?utm").next().unwrap_or(u).to_string();
    let rows = |file: &str| -> rusqlite::Result<Vec<(String, Value)>> {
        let mut st = db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?1")?;
        let v = st.query_map([file], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.flatten().filter_map(|(k, j)| Some((k, serde_json::from_str(&j).ok()?))).collect();
        Ok(v)
    };
    // address -> the works that are named with it
    let mut own: HashMap<String, Vec<(String, i64, String)>> = HashMap::new();
    let mut add = |card: &Value, url: &Value| {
        let (Some(u), Some(t), Some(k)) = (url.as_str(), card["title"].as_str(), card["kind"].as_str().filter(|k| !k.is_empty())) else { return };
        let Some(y) = card["year"].as_str().and_then(|y| y.parse().ok()).or_else(|| card["year"].as_i64()) else { return };
        own.entry(base(u)).or_default().push((tk(t), y, k.to_string()));
    };
    for (_, v) in rows("providers.json")? {
        for c in v.as_object().into_iter().flat_map(|m| m.values()).flat_map(|p| p["rows"].as_array().into_iter().flatten()).flat_map(|r| r["items"].as_array().into_iter().flatten()) { add(c, &c["offer"]["url"]); }
    }
    for (_, v) in rows(crate::apps::FILE)? { for c in v["items"].as_array().into_iter().flatten() { add(c, &c["offer"]["url"]); } }
    for (_, v) in rows(FULL)? { for c in v["sim"].as_array().into_iter().flatten() { for t in c["targets"].as_array().into_iter().flatten() { add(c, &t["url"]); } } }
    let t = db.unchecked_transaction()?;
    let mut n = 0;
    for (key, mut v) in rows(FILE)? {
        if v["y"].as_str().is_some_and(|y| !y.is_empty()) { continue; }
        let title = tk(&key);
        let works: Vec<(i64, &str)> = v["o"].as_array().into_iter().flatten().filter_map(|u| own.get(&base(u.as_str()?))).flatten()
            .filter(|w| w.0 == title).map(|w| (w.1, w.2.as_str())).collect();
        // two works named for one answer: nothing is known
        let Some(&(year, kind)) = works.first().filter(|f| works.iter().all(|w| w.1 == f.1 && (w.0 - f.0).abs() <= 2)) else { continue };
        let (year, kind) = (year.to_string(), kind.to_string());
        v["y"] = year.into();
        v["k"] = kind.into();
        t.execute("UPDATE raw SET json=?3 WHERE profile_id=1 AND file=?1 AND key=?2", [FILE, &key, &v.to_string()])?;
        n += 1;
    }
    t.execute("INSERT INTO raw(profile_id, file, key, json) VALUES (1, ?1, 'done', '1')", [DONE])?;
    t.commit()?;
    Ok(n)
}

fn to_json(f: &Facts, ts: i64) -> Value { json!({"ts": ts, "imdb": f.imdb, "votes": f.votes, "g": f.genres, "sim": f.sim, "o": f.offers, "y": f.year, "k": f.kind}) }

fn from_json(v: &Value) -> Option<Facts> {
    if v["none"].as_bool() == Some(true) { return None; }
    Some(Facts { imdb: v["imdb"].as_f64().unwrap_or(0.0), votes: v["votes"].as_i64().unwrap_or(0),
                 genres: v["g"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect(),
                 sim: v["sim"].as_array().cloned().unwrap_or_default(),
                 offers: v["o"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(String::from)).collect()),
                 year: v["y"].as_str().unwrap_or_default().into(), kind: v["k"].as_str().unwrap_or_default().into() })
}

/// Every stored answer by title key (titles JustWatch did not know are left out). `sim` holds only {"title": normalised} here: the full
/// cards are ~18 KB a title (51 MB over the catalog, 5 s of parsing on the box); `sim_full` fetches them for the few that need them.
pub fn load(db: &rusqlite::Connection) -> HashMap<String, Facts> {
    #[derive(serde::Deserialize)] struct Sim { title: String, poster: Option<String> }
    #[derive(serde::Deserialize)] struct Row { imdb: Option<f64>, votes: Option<i64>, g: Option<Vec<String>>, sim: Option<Vec<Sim>>, o: Option<Vec<String>>, none: Option<bool>, y: Option<String>, k: Option<String> }
    let Ok(mut st) = db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?1") else { return HashMap::new() };
    let out = st.query_map([FILE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|rows| rows.flatten()
        .filter_map(|(k, j)| {
            let v: Row = serde_json::from_str(&j).ok()?;
            if v.none == Some(true) { return None; }
            Some((k, Facts { imdb: v.imdb.unwrap_or(0.0), votes: v.votes.unwrap_or(0), genres: v.g.unwrap_or_default(),
                sim: v.sim.into_iter().flatten().map(|s| json!({"title": if s.poster.is_some() { store::norm(&s.title) } else { s.title }})).collect(), offers: v.o, year: v.y.unwrap_or_default(), kind: v.k.unwrap_or_default() }))
        }).collect()).unwrap_or_default();
    out
}

/// The full similar-title cards of one title (what `load` leaves out).
pub fn sim_full(db: &rusqlite::Connection, key: &str) -> Vec<Value> {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file IN (?1, ?2) AND key=?3 ORDER BY file=?1 DESC LIMIT 1", [FULL, FILE, key], |r| r.get::<_, String>(0))
        .ok().and_then(|j| serde_json::from_str::<Value>(&j).ok()).and_then(|v| from_json(&v)).map(|f| f.sim).unwrap_or_default()
}

/// Bayesian IMDb score (votes pull it toward 6.5): 0 when unknown. A 7.9 with 300 votes ranks under a 7.6 with 400k.
pub fn quality(imdb: f64, votes: i64) -> f64 {
    if imdb <= 0.0 { return 0.0; }
    let (v, m) = (votes.max(0) as f64, 3000.0);
    (v * imdb + m * 6.5) / (v + m)
}

// ---- the PC's title page and search: people, cast, trailers and titles the catalog lacks. One request each (~0.2 s).

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Person { pub id: i64, pub name: String, pub role: String, pub image: String }

const CARD: &str = "objectType ... on MovieOrShow{content(country:US,language:\"en\"){title originalReleaseYear posterUrl shortDescription genres{shortName} scoring{imdbScore imdbVotes} \
clips{provider externalId} credits{name role characterName personId portraitUrl}} offers(country:US,platform:WEB){monetizationType standardWebURL package{clearName}}}";

fn picture(p: &Value, size: &str) -> String {
    p.as_str().map(|p| format!("https://images.justwatch.com{}", p.replace("{profile}", size).replace("{format}", "jpg"))).unwrap_or_default()
}

/// JustWatch gives a small AVIF; the same picture is there larger, as a JPEG.
fn portrait(u: &str) -> String {
    u.rsplit_once('/').and_then(|(u, _)| u.rsplit_once('/')).filter(|(u, _)| u.starts_with("https://images.justwatch.com/")).map(|(u, _)| format!("{u}/s332/image.jpg")).unwrap_or_default()
}

fn credits(c: &Value) -> Vec<Person> {
    let mut out: Vec<Person> = vec![];
    for x in c["credits"].as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (x["personId"].as_i64(), x["name"].as_str()) else { continue };
        if out.iter().any(|p| p.id == id) { continue; }
        let role = match x["role"].as_str() { Some("ACTOR") => x["characterName"].as_str().unwrap_or("").into(), Some("DIRECTOR") => "Director".into(), _ => continue };
        out.push(Person { id, name: name.into(), role, image: portrait(x["portraitUrl"].as_str().unwrap_or("")) });
    }
    out
}

/// A search hit as a card: it plays from its included offers, else (search false, no link) it only opens its page.
fn card(n: &Value) -> Option<crate::data::Item> {
    let c = &n["content"];
    let title = fold(c["title"].as_str().filter(|t| !t.is_empty())?);
    let links: Vec<crate::data::Link> = included(&n["offers"]).into_iter().map(|url| crate::data::Link { url, paid: false, en: None, search: false }).collect();
    Some(crate::data::Item { title, kind: kind(n["objectType"].as_str()).into(), year: c["originalReleaseYear"].as_i64().map(|y| y.to_string()).unwrap_or_default(),
        poster: picture(&c["posterUrl"], "s592"), summary: c["shortDescription"].as_str().unwrap_or("").into(), genres: genres(c), rating: c["scoring"]["imdbScore"].as_f64().unwrap_or(0.0),
        votes: c["scoring"]["imdbVotes"].as_f64().unwrap_or(0.0) as i64, trailer: trailer(c), link: links.first().map(|l| l.url.clone()), links, ..Default::default() })
}

fn trailer(c: &Value) -> String {
    c["clips"].as_array().into_iter().flatten().filter(|x| x["provider"] == "YOUTUBE").filter_map(|x| x["externalId"].as_str())
        .find(|i| i.len() == 11 && crate::yt::valid_id(i)).unwrap_or("").into()
}

fn nodes(r: &Value) -> Vec<&Value> { r["data"]["popularTitles"]["edges"].as_array().into_iter().flatten().map(|e| &e["node"]).collect() }

/// Titles and people for typed words. JustWatch answers a name with that person's titles, so the people are the credits whose
/// name fits the words. None: it could not be asked. Blocking.
pub fn find(q: &str) -> Option<(Vec<crate::data::Item>, Vec<Person>)> {
    let r = post(json!({"query": format!("query($q:String!){{popularTitles(country:US,first:20,filter:{{searchQuery:$q}}){{edges{{node{{{CARD}}}}}}}}}"), "variables": {"q": q.trim()}})).ok()?;
    r["data"]["popularTitles"].is_object().then(|| found(&r, q))
}

fn found(r: &Value, q: &str) -> (Vec<crate::data::Item>, Vec<Person>) {
    let n = nodes(r);
    let want = crate::search::Entry::new(q);
    // (person, how well the name fits, in how many of the titles)
    let mut people: Vec<(Person, u8, usize)> = vec![];
    for p in n.iter().flat_map(|n| credits(&n["content"])) {
        if let Some(x) = people.iter_mut().find(|x| x.0.id == p.id) { x.2 += 1; if x.0.image.is_empty() { x.0.image = p.image; } continue; }
        let t = crate::search::tier(&want, &crate::search::Entry::new(&p.name));
        if t >= 2 { people.push((p, t, 1)); }
    }
    people.sort_by(|a, b| (b.1, b.2).cmp(&(a.1, a.2)));
    (n.into_iter().filter_map(card).filter(|i| !i.poster.is_empty()).collect(), people.into_iter().take(8).map(|p| Person { role: String::new(), ..p.0 }).collect())
}

/// What a person is in, most popular first. Blocking.
pub fn filmography(id: i64) -> Option<Vec<crate::data::Item>> {
    let r = post(json!({"query": format!("query($p:ID!){{popularTitles(country:US,first:40,filter:{{personId:$p}}){{edges{{node{{{CARD}}}}}}}}}"), "variables": {"p": format!("tp{id}")}})).ok()?;
    r["data"]["popularTitles"].is_object().then(|| nodes(&r).into_iter().filter_map(card).filter(|i| !i.poster.is_empty()).collect())
}

/// The cast (and director) and the trailer of one title: kept in raw 'cast' for REFRESH. Blocking when it is not there yet.
pub fn cast(db: &std::path::Path, title: &str, year: &str, want_kind: &str) -> (Vec<Person>, String) {
    let key = format!("{want_kind}|{}|{year}", store::norm(title));
    let Ok(c) = store::open(db) else { return Default::default() };
    let _ = c.busy_timeout(Duration::from_secs(3));
    let old = c.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='cast' AND key=?1", [&key], |r| r.get::<_, String>(0)).ok().and_then(|j| serde_json::from_str::<Value>(&j).ok());
    let read = |v: &Value| (serde_json::from_value(v["cast"].clone()).unwrap_or_default(), v["trailer"].as_str().unwrap_or("").to_string());
    if let Some(v) = old.as_ref().filter(|v| crate::now() - v["ts"].as_i64().unwrap_or(0) < REFRESH) { return read(v); }
    let r = post(json!({"query": format!("query($q:String!){{popularTitles(country:US,first:5,filter:{{searchQuery:$q}}){{edges{{node{{{CARD}}}}}}}}}"), "variables": {"q": title}}));
    let Some(r) = r.ok().filter(|r| r["data"]["popularTitles"].is_object()) else { return old.as_ref().map(read).unwrap_or_default() };
    let (people, clip) = pick(&r, title, year, want_kind).map(|n| (credits(&n["content"]), trailer(&n["content"]))).unwrap_or_default();
    let v = json!({"ts": crate::now(), "cast": people.into_iter().take(20).collect::<Vec<_>>(), "trailer": clip});
    let _ = c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'cast', ?1, ?2)", rusqlite::params![key, v.to_string()]);
    read(&v)
}

/// Season -> the services that carry it today with a plan or for free (JustWatch's own per-season offers). A season that is not in
/// here is one nothing is known about.
pub type Seasons = HashMap<i64, Vec<String>>;
const SEASONS: &str = "jwseasons";

fn seasons_of(n: &Value) -> Seasons {
    n["seasons"].as_array().into_iter().flatten().filter_map(|s| Some((s["content"]["seasonNumber"].as_i64()?, {
        let mut v: Vec<String> = included(&s["offers"]).iter().filter_map(|u| crate::data::service_for(u)).map(|x| x.id.to_string()).collect();
        v.sort(); v.dedup();
        v
    }))).collect()
}

fn seasons_row(c: &rusqlite::Connection, key: &str) -> Option<Value> {
    c.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=?1 AND key=?2", [SEASONS, key], |r| r.get::<_, String>(0)).ok().and_then(|j| serde_json::from_str(&j).ok())
}
fn seasons_key(title: &str, year: &str) -> String { format!("{}|{year}", store::norm(title)) }
fn seasons_read(v: &Value) -> Seasons { serde_json::from_value(v["s"].clone()).unwrap_or_default() }

/// What is stored about a show's seasons (empty: nothing).
pub fn seasons(c: &rusqlite::Connection, title: &str, year: &str) -> Seasons { seasons_row(c, &seasons_key(title, year)).map(|v| seasons_read(&v)).unwrap_or_default() }

/// Every show's, by "norm title|year" (the whole table: not for the UI thread).
pub fn all_seasons(c: &rusqlite::Connection) -> HashMap<String, Seasons> {
    let Ok(mut q) = c.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?1") else { return Default::default() };
    q.query_map([SEASONS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|r| r.flatten()
        .filter_map(|(k, j)| Some((k, seasons_read(&serde_json::from_str(&j).ok()?)))).collect()).unwrap_or_default()
}

/// Ask JustWatch which service has which season, a week apart. Blocking.
pub fn fetch_seasons(db: &std::path::Path, title: &str, year: &str) {
    let key = seasons_key(title, year);
    let Ok(c) = store::open(db) else { return };
    let _ = c.busy_timeout(Duration::from_secs(3));
    if seasons_row(&c, &key).is_some_and(|v| crate::now() - v["ts"].as_i64().unwrap_or(0) < 7 * 86400) { return; }
    const Q: &str = "query($q:String!){popularTitles(country:US,first:5,filter:{searchQuery:$q,objectTypes:[SHOW]}){edges{node{objectType ... on Show{content(country:US,language:\"en\"){title originalReleaseYear} \
seasons{content(country:US,language:\"en\"){seasonNumber} offers(country:US,platform:WEB){monetizationType standardWebURL package{clearName}}}}}}}}";
    static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if REFUSED.load(std::sync::atomic::Ordering::Relaxed) { return; }
    let Some(r) = post(json!({"query": Q, "variables": {"q": title}})).ok().filter(|r| r["data"]["popularTitles"].is_object()) else {
        return REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);   // not again before the next start
    };
    let mut s = pick(&r, title, year, "show").map(seasons_of).unwrap_or_default();
    if s.values().all(|v| v.is_empty()) { s.clear(); }   // it plays somewhere by the title's own offers: these say nothing
    let _ = c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", rusqlite::params![SEASONS, key, json!({"ts": crate::now(), "s": s}).to_string()]);
}

/// One catalog title to look up (the user's own liked / watched / listed titles are read from the store and asked first).
pub struct Want { pub title: String, pub year: String, pub kind: String }

/// QA runs (LOONEYTV_JW_OFFLINE): JustWatch is not asked.
pub(crate) fn jw_off() -> bool { std::env::var_os("LOONEYTV_JW_OFFLINE").is_some() }
fn post(body: Value) -> Result<Value, ureq::Error> {
    if jw_off() { return Err(std::io::Error::other("QA: JustWatch is off").into()); }
    let r = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_secs(15)).build()
        .post("https://apis.justwatch.com/graphql").set("User-Agent", "Mozilla/5.0").set("Content-Type", "application/json")
        .send_string(&body.to_string())?;
    Ok(serde_json::from_str(&r.into_string()?).unwrap_or(Value::Null))
}

/// Keys answered recently enough (REFRESH, or RETRY_EMPTY for "not found").
fn fresh(db: &rusqlite::Connection, now: i64) -> std::collections::HashSet<String> {
    let Ok(mut st) = db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?1") else { return Default::default() };
    let out = st.query_map([FILE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|rows| rows.flatten().filter_map(|(k, j)| {
        let v: Value = serde_json::from_str(&j).ok()?;
        let age = now - v["ts"].as_i64().unwrap_or(0);
        let none = v["none"].as_bool() == Some(true);
        if !none && !v["o"].is_array() { return None; }   // recorded before offers were: ask again
        (age < if none { RETRY_EMPTY } else { REFRESH }).then_some(k)
    }).collect()).unwrap_or_default();
    out
}

/// The user's own movies and shows (no anime), most recent first: likes, history, My List. Asked before the catalog.
fn seeds(db: &rusqlite::Connection) -> Vec<Want> {
    let mut out = vec![];
    for sql in ["SELECT coalesce(json_extract(meta,'$.card.title'), title, k), '', '' FROM ratings WHERE profile_id=1 AND r>0 AND coalesce(json_extract(meta,'$.card.anime'),0)=0 ORDER BY ts DESC",
                "SELECT title, '', '' FROM watched WHERE profile_id=1 AND coalesce(json_extract(meta,'$.item.anime'),0)=0 ORDER BY ts DESC",
                "SELECT title, coalesce(year,''), coalesce(kind,'') FROM watchlist WHERE profile_id=1 AND coalesce(anime,0)=0 ORDER BY added_at DESC"] {
        let Ok(mut st) = db.prepare(sql) else { continue };
        if let Ok(rows) = st.query_map([], |r| Ok(Want { title: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                                                         year: r.get::<_, Option<String>>(1)?.unwrap_or_default(), kind: r.get::<_, Option<String>>(2)?.unwrap_or_default() })) {
            out.extend(rows.flatten().filter(|w| !w.title.is_empty()));
        };
    }
    out
}

/// Look up `catalog` (movies and shows, no anime) on a background thread, the user's own titles first.
pub fn spawn(db: PathBuf, catalog: Vec<Want>) { std::thread::spawn(move || run(&db, catalog, Duration::from_secs(2))); }

/// The lookup loop itself, one title per `gap` (examples/enrich_db.rs runs it on a laptop copy of the store).
pub fn run(db: &std::path::Path, catalog: Vec<Want>, gap: Duration) {
    {
        let Ok(conn) = store::open(db) else { return };
        let _ = conn.busy_timeout(Duration::from_secs(5)); // backfill.rs writes the same file from its own thread
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        match split(&conn) { Ok(0) => {} Ok(n) => eprintln!("enrich: {n} answers split"), Err(e) => eprintln!("enrich split: {e}") }
        match attribute(&conn) { Ok(0) => {} Ok(n) => eprintln!("enrich: {n} answers given their year"), Err(e) => eprintln!("enrich attribute: {e}") }
        let done = fresh(&conn, now());
        let mut seen = std::collections::HashSet::new();
        for w in seeds(&conn).into_iter().chain(catalog) {
            let key = store::norm(&w.title);
            if key.is_empty() || done.contains(&key) || !seen.insert(key.clone()) { continue; }
            std::thread::sleep(gap);
            match post(json!({"query": Q, "variables": {"q": w.title}})) {
                Ok(r) if r["data"].is_object() => {
                    let rec = parse(&r, &w.title, &w.year, &w.kind).map_or_else(|| json!({"ts": now(), "none": true}), |f| to_json(&f, now()));
                    let _ = put(&conn, &key, rec);
                }
                // offline, rate limited or a schema change: nothing stored, asked again next start
                _ => std::thread::sleep(Duration::from_secs(60)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_season_is_on_the_services_that_carry_it() {
        let o = |k: &str, u: &str| json!({"monetizationType": k, "standardWebURL": u, "package": {"clearName": "X"}});
        let n = json!({"seasons": [{"content": {"seasonNumber": 1}, "offers": [o("FLATRATE", "https://www.netflix.com/title/1"), o("FLATRATE", "https://play.hbomax.com/show/1")]},
            {"content": {"seasonNumber": 2}, "offers": [o("BUY", "https://www.netflix.com/title/1"), o("ADS", "https://play.hbomax.com/show/1")]}, {"content": {"seasonNumber": 3}, "offers": []}]});
        let s = seasons_of(&n);
        assert_eq!((s[&1].join(" "), s[&2].join(" "), s[&3].len(), s.get(&4)), ("max netflix".into(), "max".into(), 0, None), "bought is not carried");
    }

    /// `LTV_SHOWS="Psych|2006;..." cargo test ... season_offers_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn season_offers_live() {
        let db = std::env::var("LTV_DB").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join(format!("ltv-seasons-{}.db", std::process::id())));
        for x in std::env::var("LTV_SHOWS").unwrap_or("Psych|2006".into()).split(';') {
            let (t, y) = x.split_once('|').unwrap();
            fetch_seasons(&db, t, y);
            let s: std::collections::BTreeMap<_, _> = seasons(&store::open(&db).unwrap(), t, y).into_iter().collect();
            println!("{t}: {s:?}");
        }
    }

    fn answer() -> Value {
        json!({"data": {"popularTitles": {"edges": [
            {"node": {"objectType": "SHOW", "content": {"title": "Déjà Vu", "originalReleaseYear": 2013, "genres": [{"shortName": "drm"}], "scoring": {"imdbScore": 6.9, "imdbVotes": 18}}}},
            {"node": {"objectType": "MOVIE", "content": {"title": "Déjà Vu", "originalReleaseYear": 2006, "genres": [{"shortName": "act"}, {"shortName": "trl"}, {"shortName": "eur"}],
                "scoring": {"imdbScore": 7.1, "imdbVotes": 350039}},
              "offers": [{"monetizationType": "FLATRATE", "standardWebURL": "https://watch.amazon.com/detail?gti=c", "package": {"clearName": "MovieSphere+ Amazon Channel"}},
                         {"monetizationType": "RENT", "standardWebURL": "https://watch.amazon.com/detail?gti=r", "package": {"clearName": "Amazon Video"}},
                         {"monetizationType": "FLATRATE", "standardWebURL": "https://www.netflix.com/title/9", "package": {"clearName": "Netflix"}}],
              "similarTitlesV2": {"edges": [
                {"node": {"objectType": "MOVIE", "content": {"title": "Man on Fire", "originalReleaseYear": 2004, "posterUrl": "/poster/1/{profile}/man.{format}",
                    "shortDescription": "x", "genres": [{"shortName": "crm"}], "scoring": {"imdbScore": 7.7, "imdbVotes": 400000}},
                  "offers": [{"monetizationType": "FLATRATE", "standardWebURL": "https://www.hulu.com/movie/m"}, {"monetizationType": "RENT", "standardWebURL": "https://www.netflix.com/title/1"},
                             {"monetizationType": "FLATRATE", "standardWebURL": "https://evil.example/x"}, {"monetizationType": "FLATRATE", "standardWebURL": "https://www.hulu.com/movie/m"}]}},
                {"node": {"objectType": "MOVIE", "content": {"title": "No Poster", "originalReleaseYear": 2001}}}]}}}]}}})
    }

    #[test]
    fn picks_the_movie_and_keeps_only_streaming_offers() {
        let f = parse(&answer(), "Deja Vu", "2006", "movie").expect("found");
        assert_eq!((f.imdb, f.votes), (7.1, 350039));
        assert_eq!(f.genres, ["action", "adventure", "thriller"], "eur is not a genre");
        assert_eq!(f.sim.len(), 1, "a similar title without a poster is dropped");
        let s = &f.sim[0];
        assert_eq!(s["poster"], "https://images.justwatch.com/poster/1/s592/man.jpg");
        assert_eq!(s["targets"], json!([{"url": "https://www.hulu.com/movie/m"}]), "no rent, no unknown hosts, no dupes");
        assert_eq!(f.offers.as_deref(), Some(&["https://www.netflix.com/title/9".to_string()][..]), "no add-on channel, no rent");
        assert_eq!(parse(&answer(), "Deja Vu", "", "show").unwrap().votes, 18, "kind decides");
        assert!(parse(&answer(), "Nope", "", "").is_none());
        assert_eq!(fold("Déjà Vu: Amélie’s"), "Deja Vu: Amelie's");
        assert_eq!(from_json(&to_json(&f, 1)), Some(f));
    }

    #[test]
    fn another_years_title_of_the_same_name_is_not_it() {
        assert!(parse(&answer(), "Deja Vu", "1997", "movie").is_none());
        assert_eq!(parse(&answer(), "Deja Vu", "2007", "movie").unwrap().votes, 350039);
    }

    #[test]
    fn a_name_finds_the_person_and_their_titles() {
        let who = |n: &str, id: i64, role: &str| json!({"name": n, "personId": id, "role": role, "characterName": "X", "portraitUrl": "https://images.justwatch.com/portrait/1/s150/image.avif"});
        let film = |t: &str, c: Value| json!({"node": {"objectType": "MOVIE", "content": {"title": t, "originalReleaseYear": 1994, "posterUrl": "/p/1/{profile}/x.{format}", "credits": c,
            "clips": [{"provider": "YOUTUBE", "externalId": "bLvqoHBptjg"}]}, "offers": [{"monetizationType": "FLATRATE", "standardWebURL": "https://www.paramountplus.com/movies/1", "package": {"clearName": "Paramount Plus"}}]}});
        let r = json!({"data": {"popularTitles": {"edges": [film("Forrest Gump", json!([who("Tom Hanks", 1, "ACTOR"), who("Robin Wright", 2, "ACTOR"), who("Y", 3, "PRODUCER")])),
            film("Greyhound", json!([who("Tom Hanks", 1, "ACTOR"), who("Tom Hansen", 4, "ACTOR")]))]}}});
        let (t, p) = found(&r, "tom hnaks");
        assert_eq!((t.len(), t[0].link.as_deref(), t[0].trailer.as_str()), (2, Some("https://www.paramountplus.com/movies/1"), "bLvqoHBptjg"));
        assert_eq!((p[0].name.as_str(), p[0].image.as_str()), ("Tom Hanks", "https://images.justwatch.com/portrait/1/s332/image.jpg"));
        assert!(!p.iter().any(|p| p.name == "Robin Wright"));
    }

    #[test]
    fn old_answers_are_split_and_nothing_is_lost() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT, PRIMARY KEY(profile_id, file, key))").unwrap();
        let f = parse(&answer(), "Deja Vu", "2006", "movie").unwrap();
        db.execute("INSERT INTO raw VALUES (1, ?1, 'deja vu', ?2)", [FILE, &to_json(&f, 1).to_string()]).unwrap();
        let before = sim_full(&db, "deja vu");
        assert_eq!((split(&db).unwrap(), split(&db).unwrap()), (1, 0), "once");
        assert_eq!(sim_full(&db, "deja vu"), before);
        let l = &load(&db)["deja vu"];
        assert_eq!((l.votes, l.sim.len(), l.sim[0]["title"].as_str(), l.offers.clone()), (f.votes, 1, Some("man on fire"), f.offers));
        let n: i64 = db.query_row("SELECT length(json) FROM raw WHERE file=?1", [FILE], |r| r.get(0)).unwrap();
        assert!(n < 300, "{n}");
    }

    #[test]
    fn an_old_answer_is_given_the_year_its_addresses_say() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT, PRIMARY KEY(profile_id, file, key))").unwrap();
        let put = |f: &str, k: &str, v: Value| db.execute("INSERT INTO raw VALUES (1, ?1, ?2, ?3)", [f, k, &v.to_string()]).unwrap();
        put(FILE, "the vow", json!({"o": ["https://play.hbomax.com/video/watch/v?utm_source=x"]}));
        put(FILE, "heat", json!({"o": ["https://www.hulu.com/movie/unknown"]}));
        put(FULL, "leaving neverland", json!({"sim": [{"title": "The Vow", "year": "2020", "kind": "show", "targets": [{"url": "https://play.hbomax.com/video/watch/v"}]}]}));
        assert_eq!((attribute(&db).unwrap(), attribute(&db).unwrap()), (1, 0), "once");
        let l = load(&db);
        assert_eq!((l["the vow"].year.as_str(), l["the vow"].kind.as_str(), l["heat"].year.as_str()), ("2020", "show", ""));
    }

    /// A copy of a real store: `LTV_DB=<looney.db copy> cargo test --release real_works -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_works() {
        let db = PathBuf::from(std::env::var("LTV_DB").unwrap());
        const NAMES: [&str; 6] = ["Predator", "The Vow", "The Recruit", "The A-Team", "The Addams Family", "The Wolf of Wall Street"];
        let show = |when: &str| {
            let h = crate::data::load(&db).unwrap();
            let mut seen = std::collections::BTreeSet::new();
            for i in h.sections.iter().flatten().flat_map(|r| &r.items).chain(&h.catalog) {
                if NAMES.iter().any(|n| store::norm(n) == store::norm(&i.title)) {
                    seen.insert(format!("{} | {} {} | {}", i.title, i.year, i.kind, i.links.iter().map(|l| format!("{}{}", &l.url[8..l.url.len().min(60)], if l.search { " (search)" } else { "" })).collect::<Vec<_>>().join(" , ")));
                }
            }
            println!("---- {when}");
            for s in seen { println!("{s}"); }
        };
        show("before");
        let t = std::time::Instant::now();
        println!("{} answers given their year in {:?}", attribute(&store::open(&db).unwrap()).unwrap(), t.elapsed());
        show("after");
    }

    #[test]
    fn quality_trusts_votes() {
        assert!(quality(7.6, 400_000) > quality(7.9, 300));
        assert_eq!(quality(0.0, 10), 0.0);
    }
}
