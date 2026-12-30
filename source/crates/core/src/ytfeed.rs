//! What the YouTube rows are kept fresh with, a request at a time. YouTube refuses a home that asks too much (ytgate), so there
//! is no "refresh everything": `step` does the one thing that is most due, and is called now and then while somebody is there.
//! Each followed channel has its public Atom feed read (no account, no key), its Live tab looked at, those watched most and
//! lately first; the rest is the Recommended and "Because you watched" rows and what a card lacks (whose video, a length, a
//! channel's picture). New videos are merged into the cards the YouTube section reads. What was opened or searched for is kept
//! (`keep`, `kept`) and shown at once the next time, with its age.
//! Durations are not in the feed: a channel with something new is read once more from its web page, which has them. Shorts
//! (/shorts/ links) are skipped.
use serde_json::{json, Value};
use crate::{yt::{self, Video, YRow}, ytacct, ytgate, ytweb};
use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf}, time::Duration};

const MAX_CHANNELS: usize = 120;
const PER_CHANNEL: usize = 15;
pub const SUBS_CAP: usize = 400;
const FAV_CAP: usize = 30;

#[derive(Debug, PartialEq)]
pub struct Entry { pub id: String, pub title: String, pub channel: String, pub channel_id: String, pub published: i64, pub views: i64 }

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let i = s.find(&format!("<{name}>"))? + name.len() + 2;
    Some(&s[i..i + s[i..].find(&format!("</{name}>"))?])
}
fn attr<'a>(s: &'a str, el: &str, a: &str) -> Option<&'a str> {
    let s = &s[s.find(&format!("<{el} "))?..];
    let s = &s[..s.find('>')?];
    let i = s.find(&format!("{a}=\""))? + a.len() + 2;
    Some(&s[i..i + s[i..].find('"')?])
}
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

/// Entries of one channel feed, newest first as served; Shorts and malformed entries are dropped.
pub fn parse(xml: &str) -> Vec<Entry> {
    xml.split("<entry>").skip(1).filter_map(|e| {
        let e = e.split("</entry>").next()?;
        let id = tag(e, "yt:videoId")?.to_string();
        let channel_id = tag(e, "yt:channelId")?.to_string();
        if !id_ok(&id) || e.contains("/shorts/") { return None; }
        Some(Entry {
            id, channel_id,
            title: unescape(tag(e, "title")?),
            channel: unescape(tag(tag(e, "author")?, "name")?),
            published: chrono::DateTime::parse_from_rfc3339(tag(e, "published")?).ok()?.timestamp(),
            views: attr(e, "media:statistics", "views").and_then(|v| v.parse().ok()).unwrap_or(0),
        })
    }).collect()
}

fn id_ok(s: &str) -> bool { s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

/// The card shape the section reads (see youtube.rs `Cx::video`): age comes from published_at.
pub fn card(e: &Entry) -> Value {
    let mut c = json!({"id": e.id, "title": e.title, "channel": e.channel, "channel_id": e.channel_id, "kind": "video",
        "thumb_hq": format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", e.id), "published_at": e.published,
        "live": false, "upcoming": false, "short": false});
    if e.views > 0 { c["views"] = format!("{} views", crate::yt::count(e.views)).into(); }
    c
}

/// The same card from the channel's web page (the feed answers 503 for days at a time); `i` = its place there, so videos
/// of the same "1 day ago" stay in the channel's order. It has the length, which the feed does not.
fn web_card(v: &crate::yt::Video, channel_id: &str, i: usize, now: i64) -> Option<Value> {
    if !id_ok(&v.id) || v.live { return None; }
    let mut c = card(&Entry { id: v.id.clone(), title: v.title.clone(), channel: v.channel.clone(), channel_id: channel_id.into(), published: now - crate::yt::age_secs(&v.age)? - i as i64, views: 0 });
    if !v.views.is_empty() { c["views"] = v.views.as_str().into(); }
    if !v.duration.is_empty() { c["duration"] = v.duration.as_str().into(); }
    Some(c)
}

/// New cards join, those that were there get today's views and a length they lacked; newest upload first (a channel followed
/// just now brings months-old ones), the row is capped.
pub fn merge(row: &mut Vec<Value>, fresh: &[Value], cap: usize) -> usize {
    for c in row.iter_mut() {
        let Some(f) = fresh.iter().find(|f| f["id"] == c["id"]) else { continue };
        if f["views"].is_string() { c["views"] = f["views"].clone(); }
        if !has_length(c) && has_length(f) { c["duration"] = f["duration"].clone(); }
    }
    let have: HashSet<String> = row.iter().filter_map(|c| c["id"].as_str().map(String::from)).collect();
    let mut seen = have;
    let new: Vec<Value> = fresh.iter().filter(|c| c["id"].as_str().is_some_and(|i| seen.insert(i.into()))).cloned().collect();
    let n = new.len();
    row.splice(0..0, new);
    row.sort_by_key(|c| -c["published_at"].as_i64().unwrap_or(0));
    row.truncate(cap);
    n
}

fn has_length(c: &Value) -> bool { c["duration_s"].as_i64().unwrap_or(0) > 0 || c["duration"].as_str().is_some_and(|d| !d.is_empty()) }

fn raw_get(db: &rusqlite::Connection, file: &str, key: &str) -> Option<Value> {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=?1 AND key=?2", [file, key], |r| r.get::<_, String>(0)).ok().and_then(|j| serde_json::from_str(&j).ok())
}
fn raw_set(db: &rusqlite::Connection, file: &str, key: &str, v: &Value) -> rusqlite::Result<()> {
    db.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", rusqlite::params![file, key, v.to_string()])?;
    Ok(())
}
fn slug(s: &str) -> String { s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase() }

fn fetch(id: &str) -> Result<String, u16> {
    if ytgate::offline() { return Err(0); }
    if !ytgate::take(ytgate::asker()) { return Err(429); }
    let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={id}");
    let got = match ytgate::fake() {
        Some(f) => f(&url, &Value::Null),
        None => ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build().get(&url).set("User-Agent", "Mozilla/5.0").call()
            .map_err(|e| if let ureq::Error::Status(c, _) = e { c } else { 0 }).and_then(|r| r.into_string().map_err(|_| 0)),
    };
    got.inspect_err(|c| if *c == 429 { ytgate::refused() })
}

/// Merge `per_channel` (channel id -> its cards) into the stored rows; returns how many new cards landed.
pub fn apply(db: &mut rusqlite::Connection, per_channel: &[(String, Vec<Value>)], now: i64) -> rusqlite::Result<usize> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let all: Vec<Value> = per_channel.iter().flat_map(|(_, c)| c.iter().cloned()).collect();
    let mut added = 0;
    if let Some(mut subs) = raw_get(&tx, "youtube-cache.json", "subscriptions") {
        if let Some(row) = subs["rows"].as_array_mut().and_then(|r| r.iter_mut().find(|r| r["id"] == "yt-subs-all")) {
            let mut items = row["items"].as_array().cloned().unwrap_or_default();
            added = merge(&mut items, &all, SUBS_CAP);
            row["items"] = items.into();
            raw_set(&tx, "youtube-cache.json", "subscriptions", &subs)?;
        }
    }
    if let Some(mut algo) = raw_get(&tx, "youtube-algo-rows.json", "rows") {
        // favourite name -> channel ids, matched to the row `yt-fav-<name>`; "Your favourites" takes all of them
        let favs: Vec<(String, Vec<String>)> = tx.prepare("SELECT name, meta FROM youtube_favourites WHERE profile_id=1").ok().map(|mut q| {
            q.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<String>>(1)?.unwrap_or_default())))
                .into_iter().flatten().flatten().map(|(n, m)| (n, serde_json::from_str::<Value>(&m).ok().map(|m| m["channel_ids"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default())).collect()
        }).unwrap_or_default();
        let from = |ids: &[String]| -> Vec<Value> { per_channel.iter().filter(|(c, _)| ids.contains(c)).flat_map(|(_, c)| c.iter().cloned()).collect() };
        let every: Vec<String> = favs.iter().flat_map(|f| f.1.clone()).collect();
        let mut changed = false;
        for row in algo.as_array_mut().into_iter().flatten() {
            let id = row["id"].as_str().unwrap_or("").to_string();
            let fresh = if id == "yt-favourites" { from(&every) }
                else if let Some(n) = id.strip_prefix("yt-fav-") { favs.iter().find(|f| slug(&f.0) == slug(n)).map(|f| from(&f.1)).unwrap_or_default() } else { continue };
            let mut items = row["items"].as_array().cloned().unwrap_or_default();
            if merge(&mut items, &fresh, if id == "yt-favourites" { FAV_CAP } else { 20 }) > 0 { row["items"] = items.into(); changed = true; }
        }
        if changed { raw_set(&tx, "youtube-algo-rows.json", "rows", &algo)?; }
    }
    // what the channels call themselves (the favourites' own names are the old box's guesses)
    let mut names = raw_get(&tx, "youtube-cache.json", crate::yt::NAMES).filter(|n| n.is_object()).unwrap_or_else(|| json!({}));
    for (id, c) in per_channel { if let Some(n) = c.first().and_then(|c| c["channel"].as_str()).filter(|n| !n.is_empty()) { names[id]["title"] = n.into(); } }
    raw_set(&tx, "youtube-cache.json", crate::yt::NAMES, &names)?;
    raw_set(&tx, "youtube-cache.json", "refresh", &json!({"ts": now, "added": added}))?;
    tx.commit()?;
    Ok(added)
}

/// One channel's uploads into the rows, at once (it was followed just now). Blocking (network).
pub fn add_channel(path: &Path, id: &str) -> anyhow::Result<usize> {
    let c: Vec<Value> = crate::ytweb::uploads(id)?.iter().enumerate().take(PER_CHANNEL).filter_map(|(i, v)| web_card(v, id, i, now())).collect();
    let mut db = store::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let last = raw_get(&db, "youtube-cache.json", "refresh").and_then(|r| r["ts"].as_i64()).unwrap_or(0);
    Ok(apply(&mut db, &[(id.into(), c)], last)?)
}

// ------------------------------------------------------------------ recommended

/// The key of what `recommend` stored in youtube-cache.json: {ts, rows: [{id, title, items}]}, a row per video watched.
pub const RECS: &str = "recs";
/// The videos watched last that the recommendations are read beside.
const SEEDS: usize = 8;

/// Recommended: what YouTube shows beside each of the videos watched last, dealt one from each in turn. No account needed.
pub fn mix(recs: &Value) -> Vec<Value> {
    let rows: Vec<&Vec<Value>> = recs["rows"].as_array().into_iter().flatten().filter_map(|r| r["items"].as_array()).collect();
    let mut seen = HashSet::new();
    (0..rows.iter().map(|r| r.len()).max().unwrap_or(0)).flat_map(|i| rows.iter().filter_map(move |r| r.get(i)))
        .filter(|c| c["id"].as_str().is_some_and(|i| seen.insert(i.to_string()))).cloned().collect()
}

/// (id, title) of the videos watched last, newest first; one clicked away from at once says nothing.
fn seeds(db: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut h = crate::yt::keyed(db, "youtube_history", &["id", "title", "t", "d", "ts"]).into_iter().map(|x| x.1).collect::<Vec<_>>();
    h.retain(|h| id_ok(h["id"].as_str().unwrap_or("")) && (h["t"].as_f64().unwrap_or(0.0) >= 60.0));
    h.sort_by_key(|h| -h["ts"].as_i64().unwrap_or(0));
    h.iter().take(SEEDS).map(|h| (h["id"].as_str().unwrap_or("").into(), h["title"].as_str().unwrap_or("").into())).collect()
}

/// What YouTube shows beside one watched video, into the rows; the lists of the other seeds stay as they were read.
fn beside(db: &rusqlite::Connection, id: &str) -> anyhow::Result<()> {
    let now = now();
    let items: Vec<Value> = ytweb::related(id)?.iter().take(yt::MAX_ROW).map(|v| { let mut c = ytacct::video_json(v); c["at"] = now.into(); c }).collect();
    let mut had = raw_get(db, "youtube-cache.json", RECS).unwrap_or(Value::Null);
    let old = std::mem::take(&mut had["rows"]);
    // cards from before they carried their own time
    let whole = had["ts"].as_i64().unwrap_or(0);
    let row = |i: &str| -> Option<Value> { let mut r = old.as_array()?.iter().find(|r| r["id"] == i)?.clone(); for c in r["items"].as_array_mut()? { if c["at"].is_null() { c["at"] = whole.into(); } } Some(r) };
    let rows: Vec<Value> = seeds(db).into_iter().filter_map(|(i, title)| if i == id { Some(json!({"id": i, "title": title, "ts": now, "items": items})) } else { row(&i) }).collect();
    raw_set(db, "youtube-cache.json", RECS, &json!({"ts": now, "rows": rows}))?;
    Ok(())
}

fn now() -> i64 { ytgate::now() }

// ------------------------------------------------------------------ a request at a time

/// file of `raw`: channel id -> {f: feed read, p: its page read for lengths, want: it still is to be, l: Live tab looked at, never: it has none, on: [what is on]}
const ASKED: &str = "youtube-asked";
/// The channels watched most and lately: asked more often.
const TOP: usize = 12;
const FEED_TOP: i64 = 3 * 3600;
const FEED: i64 = 12 * 3600;
const LIVE_TOP: i64 = 3600;
const LIVE: i64 = 4 * 3600;
/// A channel without a Live tab may get one.
const NEVER: i64 = 7 * 86400;
const BESIDE: i64 = 3 * 86400;
/// What was on air this long ago says nothing any more.
pub const LIVE_OLD: i64 = 3 * 3600;

#[derive(Clone, Debug, PartialEq)]
pub enum Job { Feed(String), /** the page of a channel whose new videos came without theirs */ Lengths(String), Live(String), Beside(String), About(String), Face(String) }

/// The followed channels, those watched most and lately first; how many of them were watched at all.
fn ranked(db: &rusqlite::Connection, now: i64) -> (Vec<Video>, usize) {
    let whose: HashMap<String, String> = yt::keyed(db, "youtube_meta", &["channel_id"]).into_iter().map(|(k, v)| (k, yt::st(&v["channel_id"]))).collect();
    let mut score: HashMap<String, f64> = HashMap::new();
    for (_, h) in yt::keyed(db, "youtube_history", &["id", "channel", "ts", "t"]) {
        if h["t"].as_f64().unwrap_or(0.0) < 60.0 { continue; }
        // half as much for every two weeks
        let w = 0.5f64.powf((now - h["ts"].as_i64().unwrap_or(0)).max(0) as f64 / (14.0 * 86400.0));
        for k in HashSet::from([yt::st(&h["channel"]).to_lowercase(), whose.get(&yt::st(&h["id"])).cloned().unwrap_or_default()]) { if !k.is_empty() { *score.entry(k).or_default() += w; } }
    }
    let of = |c: &Video| score.get(&c.id).copied().unwrap_or(0.0).max(score.get(&c.title.to_lowercase()).copied().unwrap_or(0.0));
    let mut all = yt::followed(db);
    all.truncate(MAX_CHANNELS);
    all.sort_by(|a, b| of(b).total_cmp(&of(a)));
    let watched = all.iter().filter(|c| of(c) > 0.05).count();
    (all, watched)
}

fn asked(db: &rusqlite::Connection) -> HashMap<String, Value> {
    let Ok(mut q) = db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file=?1") else { return Default::default() };
    q.query_map([ASKED], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).into_iter().flatten().flatten().filter_map(|(k, j)| Some((k, serde_json::from_str(&j).ok()?))).collect()
}
fn mark(db: &rusqlite::Connection, ch: &str, set: impl FnOnce(&mut Value)) -> rusqlite::Result<()> {
    let mut v = raw_get(db, ASKED, ch).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    set(&mut v);
    raw_set(db, ASKED, ch, &v)
}

/// Everything that is due, the most pressing first.
pub fn due(db: &rusqlite::Connection, now: i64) -> Vec<Job> {
    let (chs, watched) = ranked(db, now);
    let had = asked(db);
    let mut all: Vec<(f64, Job)> = vec![];
    // how overdue it is; what was never asked is as overdue as it gets, in the channels' order
    let need = |at: &Value, every: i64, rank: usize| ((now - at.as_i64().unwrap_or(0)) as f64 / every.max(1) as f64).min(3.0) - rank as f64 * 0.01;
    for (n, c) in chs.iter().enumerate() {
        let (top, a) = (n < TOP.min(watched.max(4)), had.get(&c.id).unwrap_or(&Value::Null));
        let mut push = |every: i64, at: &Value, plus: f64, j: Job| if now - at.as_i64().unwrap_or(0) >= every { all.push((need(at, every, n) + plus, j)) };
        if a["want"] == true { push(0, &Value::Null, 1.5, Job::Lengths(c.id.clone())); }
        push(if top { FEED_TOP } else { FEED }, &a["f"], if top { 1.0 } else { 0.0 }, Job::Feed(c.id.clone()));
        push(if a["never"] == true { NEVER } else if top { LIVE_TOP } else { LIVE }, &a["l"], if top { 0.7 } else { -0.3 }, Job::Live(c.id.clone()));
        if n < 24 && c.thumb.is_empty() && now - a["face"].as_i64().unwrap_or(0) > 86400 { all.push((2.0 - n as f64 * 0.01, Job::Face(c.id.clone()))); }
    }
    let recs = raw_get(db, "youtube-cache.json", RECS).unwrap_or(Value::Null);
    for (n, (id, _)) in seeds(db).into_iter().enumerate() {
        let at = recs["rows"].as_array().into_iter().flatten().find(|r| r["id"] == id.as_str()).map(|r| r["ts"].as_i64().or(recs["ts"].as_i64()).unwrap_or(0));
        // the one watched last goes before everything: its row is what changed
        match at { None => all.push((if n == 0 { 9.0 } else { 2.5 - n as f64 * 0.1 }, Job::Beside(id))), Some(t) if now - t > BESIDE => all.push((1.0, Job::Beside(id))), _ => {} }
    }
    for (n, id) in unknown(db).into_iter().take(12).enumerate() { all.push((3.2 - n as f64 * 0.15, Job::About(id))); }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().map(|x| x.1).collect()
}

/// Whose the videos watched last are, their views and dates, for those nothing here knows (they were played from a link, or
/// the feed they came from has moved on). Asked once a video.
fn unknown(db: &rusqlite::Connection) -> Vec<String> {
    // a video that is gone has its row too (no channel, 0 views): not asked for again
    let had: HashSet<String> = yt::keyed(db, "youtube_meta", &["channel", "views_n"]).into_iter().filter(|(_, m)| m["views_n"].is_i64()).map(|x| x.0).collect();
    let mut h = yt::keyed(db, "youtube_history", &["id", "ts"]).into_iter().map(|x| x.1).collect::<Vec<_>>();
    h.retain(|h| h["id"].as_str().is_some_and(|i| id_ok(i) && !had.contains(i)));
    h.sort_by_key(|h| -h["ts"].as_i64().unwrap_or(0));
    h.iter().take(40).map(|h| h["id"].as_str().unwrap_or("").to_string()).collect()
}

/// What a step came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Did { /** nothing is due, or nothing may be asked now */ Nothing, /** asked, and the rows are as they were */ Same, /** the store has something new */ News }

/// The one thing most due, in the background (one request; at most two for a channel with something new). Blocking (network).
pub fn step(path: &Path) -> anyhow::Result<Did> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if ytgate::offline() || !ytgate::awake() || ytgate::paused() { return Ok(Did::Nothing); }
    let mut db = store::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let Some(job) = due(&db, now()).into_iter().next() else { return Ok(Did::Nothing) };
    ytgate::behind(|| run(&mut db, path, &job))
}

/// The gate said no, or nothing got through: not the channel's fault, the same thing is due again.
fn not_now(e: &str) -> bool { matches!(e, "http 429" | "http 0") }

fn run(db: &mut rusqlite::Connection, path: &Path, job: &Job) -> anyhow::Result<Did> {
    let now = now();
    match job {
        Job::Feed(ch) => {
            let down = raw_get(db, ASKED, "feeds").and_then(|v| v["down"].as_i64()).unwrap_or(0);
            let cards: Vec<Value> = match if now - down < FEED { Err(503) } else { fetch(ch) } {
                Ok(x) => {
                    let mut c: Vec<Value> = parse(&x).iter().take(PER_CHANNEL).map(card).collect();
                    let known: HashMap<String, bool> = raw_get(db, "youtube-cache.json", "subscriptions").into_iter().flat_map(|s| s["rows"].as_array().cloned().unwrap_or_default())
                        .flat_map(|r| r["items"].as_array().cloned().unwrap_or_default()).filter_map(|c| Some((c["id"].as_str()?.to_string(), has_length(&c)))).collect();
                    let paged = raw_get(db, ASKED, ch).and_then(|a| a["p"].as_i64()).unwrap_or(0);
                    // something of these two weeks without its length: the channel's page has it (one that never gets any, a
                    // broadcast to come, is looked for once a day)
                    let lacks = |c: &Value| now - c["published_at"].as_i64().unwrap_or(0) < 14 * 86400 && match known.get(c["id"].as_str().unwrap_or("")) { None => true, Some(l) => !l && now - paged > 86400 };
                    if c.iter().any(lacks) {
                        match ytweb::uploads(ch) {
                            Ok(page) => {
                                for c in &mut c { if let Some(v) = page.iter().find(|v| c["id"] == v.id.as_str()) { c["duration"] = v.duration.as_str().into(); } }
                                mark(db, ch, |a| { a["p"] = now.into(); a["want"] = false.into(); })?;
                            }
                            // no room for a second request now: it is the next thing to do
                            Err(e) => mark(db, ch, |a| a["want"] = not_now(&e.to_string()).into())?,
                        }
                    }
                    c
                }
                Err(c @ (0 | 429)) => anyhow::bail!("http {c}"),
                // the feeds are down for days at a time: the channel's page then, and no more tries at the feed for hours
                Err(c) => {
                    if c >= 500 && now - down >= FEED { raw_set(db, ASKED, "feeds", &json!({"down": now}))?; }
                    match ytweb::uploads(ch) {
                        Ok(v) => v.iter().enumerate().take(PER_CHANNEL).filter_map(|(i, v)| web_card(v, ch, i, now)).collect(),
                        Err(e) if not_now(&e.to_string()) => return Err(e),
                        Err(_) => vec![],
                    }
                }
            };
            mark(db, ch, |a| a["f"] = now.into())?;
            Ok(if apply(db, &[(ch.clone(), cards)], now)? > 0 { Did::News } else { Did::Same })
        }
        Job::Lengths(ch) => {
            let page = match ytweb::uploads(ch) { Ok(v) => v, Err(e) if not_now(&e.to_string()) => return Err(e), Err(_) => vec![] };
            mark(db, ch, |a| { a["p"] = now.into(); a["want"] = false.into(); })?;
            let cards: Vec<Value> = page.iter().enumerate().take(PER_CHANNEL).filter_map(|(i, v)| web_card(v, ch, i, now)).collect();
            apply(db, &[(ch.clone(), cards)], now)?;
            Ok(Did::News)
        }
        Job::Live(ch) => {
            let on = match ytweb::on_air(ch) { Ok(v) => v, Err(e) if not_now(&e.to_string()) => return Err(e), Err(_) => Some(vec![]) };
            let new: Vec<Value> = on.iter().flatten().map(ytacct::video_json).collect();
            let old = raw_get(db, ASKED, ch).map(|a| a["on"].clone()).unwrap_or(Value::Null);
            let ids = |v: &[Value]| v.iter().map(|x| x["id"].clone()).collect::<Vec<_>>();
            let same = ids(&new) == ids(old.as_array().map_or(&[][..], |v| v));
            mark(db, ch, |a| { a["l"] = now.into(); a["never"] = on.is_none().into(); a["on"] = new.into(); })?;
            Ok(if same { Did::Same } else { Did::News })
        }
        Job::Beside(id) => match beside(db, id) {
            Ok(()) => Ok(Did::News),
            Err(e) if not_now(&e.to_string()) => Err(e),
            // nothing beside it (a video that is gone): an empty row, so that it is not asked for ever
            Err(_) => { let mut r = raw_get(db, "youtube-cache.json", RECS).filter(|r| r["rows"].is_array()).unwrap_or_else(|| json!({"ts": now, "rows": []}));
                if let Some(rows) = r["rows"].as_array_mut() { rows.retain(|r| r["id"] != id.as_str()); rows.push(json!({"id": id, "ts": now, "items": []})); }
                raw_set(db, "youtube-cache.json", RECS, &r)?; Ok(Did::Same) }
        },
        Job::About(id) => {
            let m = match ytweb::about(id) { Ok(m) => m, Err(e) if not_now(&e.to_string()) => return Err(e), Err(_) => json!({"channel": "", "views_n": 0}) };
            store::upsert(db, "youtube_meta", id, &m)?;
            Ok(Did::News)
        }
        Job::Face(ch) => {
            mark(db, ch, |a| a["face"] = now.into())?;
            let (name, thumb) = ytweb::face(ch)?;
            Ok(if yt::learn(path, ch, &name, &thumb)? { Did::News } else { Did::Same })
        }
    }
}

/// The Live tab was opened: the channels watched most whose last look is older than ten minutes, now (`n` at most).
pub fn look_live(path: &Path, n: usize) -> anyhow::Result<Did> {
    let mut db = store::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let (had, now) = (asked(&db), now());
    let chs: Vec<String> = ranked(&db, now).0.into_iter().map(|c| c.id).filter(|c| had.get(c).is_none_or(|a| a["never"] != true && now - a["l"].as_i64().unwrap_or(0) >= 600)).take(n).collect();
    let mut did = Did::Nothing;
    for c in chs { match run(&mut db, path, &Job::Live(c))? { Did::News => did = Did::News, d => if did == Did::Nothing { did = d } } }
    Ok(did)
}

/// What the followed channels had on air when they were last looked at.
pub fn on_air(db: &rusqlite::Connection) -> Vec<Video> {
    let had = asked(db);
    let now = now();
    ranked(db, now).0.into_iter().flat_map(|c| { let a = had.get(&c.id).cloned().unwrap_or(Value::Null);
        rows_of(&json!([{"id": "on", "items": a["on"]}]), now - a["l"].as_i64().unwrap_or(0)).into_iter().flat_map(|r| r.items).map(move |v| Video { channel: c.title.clone(), channel_id: c.id.clone(), ..v }).collect::<Vec<_>>() }).collect()
}

// ------------------------------------------------------------------ what was opened and searched for

const PAGES: &str = "youtube-pages";
const PAGES_KEPT: i64 = 120;

/// Keep an answer (a channel's page, a search) under `key`, with the time.
pub fn keep(path: &Path, key: &str, mut v: Value) -> anyhow::Result<()> {
    v["ts"] = now().into();
    let db = store::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    raw_set(&db, PAGES, key, &v)?;
    db.execute("DELETE FROM raw WHERE profile_id=1 AND file=?1 AND key NOT IN (SELECT key FROM raw WHERE profile_id=1 AND file=?1 ORDER BY json_extract(json, '$.ts') DESC LIMIT ?2)", rusqlite::params![PAGES, PAGES_KEPT])?;
    Ok(())
}
/// The kept answer and how old it is (seconds).
pub fn kept(path: &Path, key: &str) -> Option<(Value, i64)> {
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let v = raw_get(&db, PAGES, key)?;
    let old = (now() - v["ts"].as_i64()?).max(0);
    Some((v, old))
}
/// `ytacct::rows_json`'s rows as they are `old` seconds later.
pub fn rows_of(rows: &Value, old: i64) -> Vec<YRow> {
    ytacct::rows_parse(&json!({"rows": rows})).into_iter().map(|r| YRow { items: r.items.into_iter().filter_map(|v| aged(v, old)).collect(), ..r }).filter(|r| !r.items.is_empty()).collect()
}
/// A card says what was true when it was read: its age goes on, a broadcast says when it was seen, for a few hours.
fn aged(v: Video, old: i64) -> Option<Video> {
    if v.live { return (old < LIVE_OLD).then(|| if old < 600 { v } else { Video { age: format!("as of {}", yt::ago(old)), ..v } }); }
    Some(match yt::age_secs(&v.age) { Some(a) if old > 3600 => Video { age: yt::ago(a + old), ..v }, _ => v })
}

/// Background thread for an app with nothing else to say when (the Mac): one step every five minutes.
pub fn spawn(path: PathBuf) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(300));
        let _ = step(&path);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0"?><feed><yt:channelId>x</yt:channelId><title>Chan</title><author><name>Chan</name></author>
 <entry><id>yt:video:aaaaaaaaaaa</id><yt:videoId>aaaaaaaaaaa</yt:videoId><yt:channelId>UCaaaaaaaaaaaaaaaaaaaaaa</yt:channelId>
  <title>Tom &amp; Jerry &quot;live&quot;</title><link rel="alternate" href="https://www.youtube.com/watch?v=aaaaaaaaaaa"/>
  <author><name>Chan</name></author><published>2026-11-14T01:30:23+00:00</published>
  <media:group><media:community><media:statistics views="1569631"/></media:community></media:group></entry>
 <entry><yt:videoId>bbbbbbbbbbb</yt:videoId><yt:channelId>UCaaaaaaaaaaaaaaaaaaaaaa</yt:channelId><title>No stats</title>
  <author><name>Chan</name></author><published>2026-11-13T15:00:37+00:00</published></entry>
 <entry><yt:videoId>ccccccccccc</yt:videoId><yt:channelId>UCaaaaaaaaaaaaaaaaaaaaaa</yt:channelId><title>A short</title>
  <link rel="alternate" href="https://www.youtube.com/shorts/ccccccccccc"/><author><name>Chan</name></author><published>2026-11-13T10:00:00+00:00</published></entry>
</feed>"#;

    #[test]
    fn parses_entries_and_skips_shorts() {
        let e = parse(FEED);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0], Entry { id: "aaaaaaaaaaa".into(), title: "Tom & Jerry \"live\"".into(), channel: "Chan".into(), channel_id: "UCaaaaaaaaaaaaaaaaaaaaaa".into(), published: 1794619823, views: 1569631 });
        assert_eq!(e[1].views, 0);
        let c = card(&e[0]);
        assert_eq!(c["views"], "1.6M views");
        assert_eq!(c["thumb_hq"], "https://i.ytimg.com/vi/aaaaaaaaaaa/hqdefault.jpg");
        assert!(card(&e[1]).get("views").is_none());
    }

    #[test]
    fn the_channel_page_makes_the_same_cards() {
        assert_eq!({ let a = crate::yt::age_secs; (a("9 days ago"), a("1 hour ago"), a("Premieres soon"), a("")) }, (Some(9 * 86400), Some(3600), None, None));
        let v = crate::yt::Video { id: "aaaaaaaaaaa".into(), title: "T".into(), channel: "Chan".into(), views: "1.2M views".into(), age: "1 day ago".into(), duration: "12:05".into(), ..Default::default() };
        let c = web_card(&v, "UCaaaaaaaaaaaaaaaaaaaaaa", 2, 1_000_000).unwrap();
        assert_eq!((c["published_at"].as_i64(), c["views"].as_str(), c["duration"].as_str(), c["channel"].as_str()), (Some(1_000_000 - 86400 - 2), Some("1.2M views"), Some("12:05"), Some("Chan")));
        assert!(web_card(&crate::yt::Video { age: String::new(), ..v }, "UC", 0, 0).is_none(), "an upcoming video has no age");
    }

    #[test]
    fn merge_dedupes_orders_and_caps() {
        let mut row = vec![json!({"id": "old1", "published_at": 0}), json!({"id": "aaaaaaaaaaa", "duration_s": 99})];
        let fresh: Vec<Value> = parse(FEED).iter().map(card).collect();
        assert_eq!(merge(&mut row, &fresh, 3), 1, "the known id is not re-added");
        let ids: Vec<_> = row.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["bbbbbbbbbbb", "old1", "aaaaaaaaaaa"]);
        assert_eq!(row[2]["duration_s"], 99, "existing cards are untouched");
        assert_eq!(merge(&mut row, &fresh, 3), 0);
        let mut row = vec![json!({"id": "new", "published_at": 9}), json!({"id": "mid", "published_at": 5})];
        merge(&mut row, &[json!({"id": "old", "published_at": 1}), json!({"id": "six", "published_at": 6})], 3);
        assert_eq!(row.iter().map(|c| c["id"].as_str().unwrap()).collect::<Vec<_>>(), ["new", "six", "mid"], "a newly followed channel's old videos do not push out this week's");
    }

    #[test]
    fn merge_fills_in_a_length_and_new_views() {
        let mut row = vec![json!({"id": "a", "views": "1 view"}), json!({"id": "b", "duration": "1:00"})];
        merge(&mut row, &[json!({"id": "a", "views": "2K views", "duration": "9:00"}), json!({"id": "b", "duration": "2:00"})], 9);
        assert_eq!((row[0]["views"].as_str(), row[0]["duration"].as_str(), row[1]["duration"].as_str()), (Some("2K views"), Some("9:00"), Some("1:00")));
    }

    #[test]
    fn recommended_deals_one_from_each_watched_video() {
        let r = json!({"rows": [{"items": [{"id": "a"}, {"id": "b"}, {"id": "c"}]}, {"items": [{"id": "x"}, {"id": "a"}]}, {"items": [{"id": "y"}]}]});
        assert_eq!(mix(&r).iter().map(|c| c["id"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "x", "y", "b", "c"]);
        assert!(mix(&Value::Null).is_empty());
    }

    #[test]
    fn apply_writes_the_rows_the_section_reads() {
        let p = std::env::temp_dir().join(format!("ltv-ytfeed-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let mut db = store::open(&p).unwrap();
        store::upsert(&db, "youtube_favourites", "Chan", &json!({"name": "Chan", "channel_ids": ["UCaaaaaaaaaaaaaaaaaaaaaa"]})).unwrap();
        raw_set(&db, "youtube-cache.json", "subscriptions", &json!({"rows": [{"id": "yt-subs-all", "items": [{"id": "old1"}]}]})).unwrap();
        raw_set(&db, "youtube-algo-rows.json", "rows", &json!([{"id": "yt-fav-chan", "items": [{"id": "old1"}]}, {"id": "yt-trending", "items": []}])).unwrap();
        assert_eq!(yt::followed(&db)[0].id, "UCaaaaaaaaaaaaaaaaaaaaaa");
        let cards: Vec<Value> = parse(FEED).iter().map(card).collect();
        assert_eq!(apply(&mut db, &[("UCaaaaaaaaaaaaaaaaaaaaaa".into(), cards)], 5).unwrap(), 2);
        let subs = raw_get(&db, "youtube-cache.json", "subscriptions").unwrap();
        assert_eq!(subs["rows"][0]["items"].as_array().unwrap().len(), 3);
        let algo = raw_get(&db, "youtube-algo-rows.json", "rows").unwrap();
        assert_eq!(algo[0]["items"][0]["id"], "aaaaaaaaaaa");
        assert_eq!(algo[1]["items"].as_array().unwrap().len(), 0);
        assert_eq!(raw_get(&db, "youtube-cache.json", "refresh").unwrap()["ts"], 5);
        assert_eq!(crate::yt::followed(&db)[0].title, "Chan");
        let _ = std::fs::remove_file(&p);
    }

    /// One live request: `LTV_LIVE_FEED=UC... cargo test -p launcher --lib ytfeed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_feed() {
        let Ok(id) = std::env::var("LTV_LIVE_FEED") else { return };
        let e = parse(&fetch(&id).unwrap());
        for x in &e { println!("{x:?}"); }
        assert!(!e.is_empty());
    }
}
