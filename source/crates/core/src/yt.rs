//! YouTube data (no UI): the user's rows from the store (the old box's algorithm output, feed cache and history), card
//! formatting, the play handoff URL, per-visit variety. The launcher's youtube.rs and the Mac app draw it.
use crate::twitch;
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, path::Path};

/// Where YouTube plays: SmartTube Looney (~/smarttube-looney, the launcher's look); the plain SmartTube is the fallback.
pub const SMARTTUBE: &str = "org.smarttube.looney";
pub const SMARTTUBE_OLD: &str = "org.smarttube.stable";
pub const TABS: [&str; 5] = ["Home", "Subscriptions", "Live", "Search", "Library"];
pub const LIVE: usize = 2;
/// An algorithm row with fewer videos looks broken on a TV (old hub MIN_ROW).
pub const MIN_ROW: usize = 4;
pub const MAX_ROW: usize = 40;
pub const CARD: (u32, u32) = (416, 234);
pub const AVATAR: (u32, u32) = (64, 64);
pub const HERO: (u32, u32) = (760, 428);
pub const BACKDROP: (u32, u32) = (1280, 720);
pub const SHORT_S: i64 = 62;
/// Playlist videos handed to the player after the one picked (the intent URL stays small).
pub const QUEUE: usize = 50;
/// The rows a search or a playlist opens: `RESULTS` on top of the Search tab, `PLAYLIST<id>` under the playlist card.
pub const RESULTS: &str = "yt-results";
pub const PLAYLIST: &str = "yt-pl:";
pub const SEARCH_TAB: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind { #[default] Video, Playlist, Channel, Twitch, SignIn, Search }

impl Kind {
    pub fn name(self, live: bool) -> &'static str {
        match self { Kind::Video if live => "live", Kind::Video => "video", Kind::Playlist => "playlist", Kind::Channel => "channel", Kind::Twitch => "twitch", Kind::SignIn => "signin", Kind::Search => "search" }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Video {
    pub kind: Kind,
    /// Video id, playlist id, Twitch login, or the search query.
    pub id: String,
    pub title: String,
    pub channel: String,
    /// `UC...`; empty when the card did not say (ytweb::channel_of asks)
    pub channel_id: String,
    pub avatar: String,
    pub thumb: String,
    pub views: String,
    pub age: String,
    pub duration: String,
    pub reason: String,
    pub live: bool,
    pub progress: f32,
}

impl Video {
    /// The small line under the hero's channel.
    pub fn meta(&self) -> String {
        let secs = self.duration.split(':').try_fold(0i64, |a, p| p.parse::<i64>().ok().map(|n| a * 60 + n)).unwrap_or(0);
        let left = (!self.live && self.progress > 0.0 && self.progress < 1.0 && secs > 0).then(|| {
            let m = ((secs as f32 * (1.0 - self.progress)) / 60.0).ceil() as i64;
            if m >= 60 { format!("{} h {} min left", m / 60, m % 60) } else { format!("{m} min left") }
        }).unwrap_or_default();
        // a word badge ("Mix") is already on the art and in the title: only a length or a count repeats here
        let d = if self.live || !self.duration.bytes().any(|b| b.is_ascii_digit()) { "" } else { self.duration.as_str() };
        let p: Vec<&str> = [self.views.as_str(), self.age.as_str(), d, left.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
        p.join("  ·  ")
    }
}

#[derive(Clone, Debug)]
pub struct YRow { pub id: String, pub title: String, pub items: Vec<Video> }

#[derive(Default)]
pub struct Library {
    pub tabs: [Vec<YRow>; 5],
    pub twitch_favs: Vec<twitch::Fav>,
    /// Channel key -> watch affinity (youtube-model.json), the "most watched" signal for Twitch ranking.
    pub aff: HashMap<String, f64>,
    pub account: String,
    pub account_avatar: String,
    /// Video id -> how much of it was watched here (1 = all): any card anywhere gets its bar from it.
    pub seen: HashMap<String, f32>,
    /// The channels followed here (`followed`), as cards.
    pub follows: Vec<Video>,
}

// ------------------------------------------------------------------ formatting

pub fn https(u: &str) -> String { if let Some(r) = u.strip_prefix("//") { format!("https://{r}") } else { u.to_string() } }

pub fn count(n: i64) -> String {
    let f = n as f64;
    let (v, s) = if n >= 1_000_000_000 { (f / 1e9, "B") } else if n >= 1_000_000 { (f / 1e6, "M") } else if n >= 1_000 { (f / 1e3, "K") } else { return n.to_string() };
    if v < 10.0 { format!("{:.1}{s}", v).replace(".0", "") } else { format!("{}{s}", v as i64) }
}

pub fn ago(secs: i64) -> String {
    let (n, u) = match secs.max(0) {
        s if s < 3600 => ((s / 60).max(1), "minute"),
        s if s < 86_400 => (s / 3600, "hour"),
        s if s < 7 * 86_400 => (s / 86_400, "day"),
        s if s < 30 * 86_400 => (s / (7 * 86_400), "week"),
        s if s < 365 * 86_400 => (s / (30 * 86_400), "month"),
        s => (s / (365 * 86_400), "year"),
    };
    format!("{n} {u}{} ago", if n == 1 { "" } else { "s" })
}

/// "9 days ago" -> seconds. None for anything else.
pub fn age_secs(s: &str) -> Option<i64> {
    let mut w = s.split_whitespace();
    let n: i64 = w.next()?.parse().ok()?;
    let unit = match w.next()?.trim_end_matches('s') { "second" => 1, "minute" => 60, "hour" => 3600, "day" => 86400, "week" => 7 * 86400, "month" => 30 * 86400, "year" => 365 * 86400, _ => return None };
    (w.next() == Some("ago")).then_some(n.checked_mul(unit)?)
}

pub fn clock(s: i64) -> String {
    if s <= 0 { return String::new(); }
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// A topic row's name as people write it: the two top terms as the phrase they form in the titles ("Kai Cenat",
/// "Surviving 24 Hours"), at most 4 words; else the fallback. Port of ytmodel.topic_title.
pub fn topic_title(terms: &[String], titles: &[String], fallback: &str) -> String {
    let want: Vec<&str> = terms.iter().take(2).map(String::as_str).filter(|t| !t.is_empty()).collect();
    if want.len() < 2 { return fallback.into(); }
    let mut seen: Vec<(String, usize, String)> = vec![];
    for title in titles {
        let ws = words(title);
        let low: Vec<String> = ws.iter().map(|w| w.to_lowercase()).collect();
        for (i, w) in low.iter().enumerate() {
            if w != want[0] { continue; }
            for j in i.saturating_sub(3)..(i + 4).min(ws.len()) {
                if j == i || low[j] != want[1] { continue; }
                let p = ws[i.min(j)..=i.max(j)].iter().map(|x| {
                    if x.len() > 4 && x.chars().all(|c| !c.is_lowercase()) && x.chars().any(|c| c.is_uppercase()) {
                        let l = x.to_lowercase(); let mut c = l.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
                    } else { x.clone() }
                }).collect::<Vec<_>>().join(" ");
                let k: String = p.to_lowercase().chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                let k = { let mut s = String::new(); for c in k.chars() { if !(c == '#' && s.ends_with('#')) { s.push(c) } } s };
                match seen.iter_mut().find(|e| e.0 == k) { Some(e) => e.1 += 1, None => seen.push((k, 1, p)) }
            }
        }
    }
    let Some(best) = seen.iter().fold(None::<&(String, usize, String)>, |b, e| match b {
        Some(b) if (b.1, std::cmp::Reverse(b.2.len())) >= (e.1, std::cmp::Reverse(e.2.len())) => Some(b),
        _ => Some(e),
    }) else { return fallback.into() };
    let mut c = best.2.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Words as the old regex `[A-Za-z0-9][\w'$]*` finds them, after dropping URLs, #tags, [..] and (..).
pub fn words(title: &str) -> Vec<String> {
    let mut clean = String::new();
    let mut depth = (0, 0);
    for tok in title.split_whitespace() {
        if tok.starts_with("http://") || tok.starts_with("https://") || (tok.starts_with('#') && tok.len() > 1) { clean.push(' '); continue; }
        for c in tok.chars() {
            match c { '[' => depth.0 += 1, ']' if depth.0 > 0 => { depth.0 -= 1; continue } '(' => depth.1 += 1, ')' if depth.1 > 0 => { depth.1 -= 1; continue } _ => {} }
            clean.push(if depth == (0, 0) { c } else { ' ' });
        }
        clean.push(' ');
    }
    let mut out = vec![];
    let mut cur = String::new();
    for c in clean.chars() {
        let cont = c.is_alphanumeric() || c == '_' || c == '\'' || c == '$';
        if cur.is_empty() { if c.is_ascii_alphanumeric() { cur.push(c) } }
        else if cont { cur.push(c) } else { out.push(std::mem::take(&mut cur)) }
    }
    if !cur.is_empty() { out.push(cur) }
    out
}

/// Titles as the TV font can draw them: emoji and pictographs dropped (Inter has none, and the fallback glyph
/// breaks line layout), whitespace collapsed.
pub fn clean(s: &str) -> String {
    let pict = |c: char| matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0x200D | 0x20E3 | 0xE0000..=0xE007F);
    // "fancy text" titles (𝐏𝐥𝐚𝐲𝐥𝐢𝐬𝐭, Ｎｉｇｈｔ) are tofu in Inter: back to plain letters and digits
    let plain = |c: char| -> char {
        let u = c as u32;
        let (base, n) = match u { 0x1D400..=0x1D6A3 => (0x1D400, 52), 0x1D7CE..=0x1D7FF => (0x1D7CE, 10), 0xFF01..=0xFF5E => return char::from_u32(u - 0xFEE0).unwrap_or(c), 0x3000 => return ' ', _ => return c };
        let k = (u - base) % n;
        char::from_u32(if n == 10 { '0' as u32 + k } else if k < 26 { 'A' as u32 + k } else { 'a' as u32 + k - 26 }).unwrap_or(c)
    };
    // direction overrides and invisible characters turn a line around or break it; a letter under a pile of accents runs over its neighbours
    let odd = |c: char| matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF) || (c.is_control() && !c.is_whitespace());
    let mut marks = 0;
    let mut pile = |c: char| { marks = if matches!(c as u32, 0x0300..=0x036F | 0x0489) { marks + 1 } else { 0 }; marks > 2 };
    s.chars().map(plain).filter(|c| !pict(*c) && !odd(*c) && !pile(*c)).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn valid_id(s: &str) -> bool { !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

/// A channel's id: `UC` and 22 more.
pub fn channel_ok(s: &str) -> bool { s.len() == 24 && s.starts_with("UC") && valid_id(s) }

/// What a YouTube address is about, so that it opens in our page or player and never as a web page.
#[derive(Clone, Debug, PartialEq)]
pub enum Link { Video(String, i64), Playlist(String), /** `UC...` or `@name` */ Channel(String), Search(String), Home }

pub fn is_youtube(u: &str) -> bool {
    url::Url::parse(u).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none())
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|h| ["youtu.be", "youtube.com", "youtube-nocookie.com"].iter().any(|d| h == *d || h.strip_suffix(d).is_some_and(|x| x.ends_with('.'))))
}

/// "90", "90s", "1h2m3s" -> seconds
fn time_param(t: &str) -> i64 {
    let (mut all, mut n) = (0i64, 0i64);
    for c in t.chars() { match c { '0'..='9' => n = (n * 10 + c as i64 - 48).min(1_000_000), 'h' => { all += n * 3600; n = 0 } 'm' => { all += n * 60; n = 0 } 's' => { all += n; n = 0 } _ => return 0 } }
    all + n
}

pub fn link(u: &str) -> Link {
    let Some(p) = url::Url::parse(u).ok().filter(|_| is_youtube(u)) else { return Link::Home };
    let q = |k: &str| p.query_pairs().find(|x| x.0 == k).map(|x| x.1.into_owned()).unwrap_or_default();
    let seg: Vec<&str> = p.path_segments().into_iter().flatten().filter(|s| !s.is_empty()).collect();
    let video = |id: &str| (id.len() == 11 && valid_id(id)).then(|| Link::Video(id.into(), time_param(&if q("t").is_empty() { q("start") } else { q("t") })));
    let short = p.host_str().is_some_and(|h| h.eq_ignore_ascii_case("youtu.be"));
    let got = match seg[..] {
        ["watch", ..] => video(&q("v")),
        ["shorts" | "live" | "embed" | "v", id, ..] => video(id),
        ["playlist", ..] => Some(q("list")).filter(|l| valid_id(l)).map(Link::Playlist),
        ["results", ..] => Some(q("search_query")).filter(|s| !s.is_empty()).map(Link::Search),
        ["channel", id, ..] if channel_ok(id) => Some(Link::Channel(id.into())),
        [id] if short => video(id),
        [name, ..] if name.len() > 1 && name.starts_with('@') => Some(Link::Channel(name.into())),
        _ => None,
    };
    got.or_else(|| Some(q("list")).filter(|l| valid_id(l)).map(Link::Playlist)).unwrap_or(Link::Home)
}

pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else if b == b' ' { "+".into() } else { format!("%{b:02X}") }).collect()
}

/// Who plays it: videos go to our player (WEB_PKG; its WebActivity hands youtube.com URLs to PlayerActivity, with the
/// title and channel in the #looney= fragment so the loader names the video at once, and `queue`: the playlist videos
/// that come after it, played next in order). Playlists and searches that could not be opened here go to SmartTube.
pub fn handoff(v: &Video, resume: i64, queue: &[Video]) -> Option<(&'static str, String)> {
    let url = watch_url(v, resume)?;
    if v.kind != Kind::Video { return Some((SMARTTUBE, url)); }
    let mut req = serde_json::json!({ "title": v.title, "channel": v.channel });
    let q = self::queue(queue);
    if !q.is_empty() { req["queue"] = q.into(); }
    if v.live { req["live"] = true.into(); }
    let req = req.to_string();
    Some((crate::data::WEB_PKG, format!("{url}#looney={}", enc(&req).replace('+', "%20"))))   // Uri.decode keeps '+'
}

/// The videos of a row as the player's queue.
pub fn queue(v: &[Video]) -> Vec<Value> {
    v.iter().filter(|x| x.kind == Kind::Video && x.id.len() == 11 && valid_id(&x.id)).take(QUEUE)
        .map(|x| { let mut q = serde_json::json!({ "id": x.id, "title": x.title, "channel": x.channel }); if x.live { q["live"] = true.into(); } q }).collect()
}

/// The handoff URL SmartTube opens (its VIEW filter takes youtube.com URLs). None for ids that do not look like ids.
pub fn watch_url(v: &Video, resume: i64) -> Option<String> {
    match v.kind {
        Kind::Video if valid_id(&v.id) && v.id.len() == 11 => Some(format!("https://www.youtube.com/watch?v={}{}", v.id, if resume > 0 { format!("&t={resume}s") } else { String::new() })),
        Kind::Playlist if valid_id(&v.id) => Some(format!("https://www.youtube.com/playlist?list={}", v.id)),
        Kind::Search if v.id.is_empty() => Some(String::new()),
        Kind::Search => Some(format!("https://www.youtube.com/results?search_query={}", enc(&v.id))),
        _ => None,
    }
}

// ------------------------------------------------------------------ loading the rows

pub fn st(v: &Value) -> String { match v { Value::String(s) => s.clone(), Value::Number(n) => n.to_string(), _ => String::new() } }

pub struct Cx {
    now: i64,
    /// channels no longer followed: their uploads leave "New from the channels you follow"
    dropped: HashSet<String>,
    thumbs: HashMap<String, String>,
    meta: HashMap<String, Value>,
    avatars: HashMap<String, String>,
    progress: HashMap<String, f32>,
    hidden: HashSet<String>,
}

impl Cx {
    /// `at`: when the card was read, unless it carries that itself (0 = just now, or it says so itself). What it says ("LIVE", "3 days ago") was true then.
    fn video(&self, v: &Value, at: i64) -> Option<Video> {
        let at = v["at"].as_i64().unwrap_or(at);
        let old = if at > 0 { (self.now - at).max(0) } else { 0 };
        let id = st(&v["id"]);
        let kind = match v["kind"].as_str().unwrap_or("video") { "video" => Kind::Video, "playlist" => Kind::Playlist, _ => return None };
        if !valid_id(&id) || self.hidden.contains(&id) || v["upcoming"].as_bool() == Some(true) { return None; }
        let m = self.meta.get(&id).cloned().unwrap_or(Value::Null);
        let dur_s = v["duration_s"].as_i64().filter(|d| *d > 0).or(m["duration_s"].as_i64()).unwrap_or(0);
        // nothing but emoji, or nothing at all: a card still needs a name
        let title = Some(clean(&st(&v["title"]))).filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled".into());
        if v["short"].as_bool() == Some(true) || (dur_s > 0 && dur_s <= SHORT_S) || title.to_lowercase().contains("#short") { return None; }
        let channel = clean(&Some(st(&v["channel"])).filter(|c| !c.is_empty()).unwrap_or_else(|| st(&m["channel"])));
        let thumb = [self.thumbs.get(&id).cloned().unwrap_or_default(), st(&v["thumb_hq"]), st(&v["thumb"])].into_iter().map(|u| https(&u))
            .find(|u| u.starts_with("https://")).unwrap_or_else(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"));
        let avatar = Some(https(&st(&v["channel_avatar"]))).filter(|a| a.starts_with("https://"))
            .or_else(|| self.avatars.get(&twitch::ckey(&channel)).cloned()).unwrap_or_default();
        let live = v["live"].as_bool().unwrap_or(false) || v["is_live"].as_bool().unwrap_or(false);
        // a stream ends: one seen hours ago is not "live" and its card leads nowhere
        if live && old >= crate::ytfeed::LIVE_OLD { return None; }
        let views = Some(st(&v["views"])).filter(|s| !s.is_empty()).or_else(|| m["views_n"].as_i64().filter(|n| *n > 0).map(|n| format!("{} views", count(n)))).unwrap_or_default();
        let published = v["published_at"].as_i64().filter(|t| *t > 0)
            .or_else(|| m["published"].as_str().and_then(|p| chrono::DateTime::parse_from_rfc3339(p).ok()).map(|d| d.timestamp()));
        let age = Some(st(&v["age"])).filter(|s| !s.is_empty() && !live).map(|s| match age_secs(&s) { Some(a) if old > 3600 => ago(a + old), _ => s }).or_else(|| published.filter(|_| !live).map(|t| ago(self.now - t))).unwrap_or_default();
        let progress = (v["progress"].as_f64().unwrap_or(0.0) as f32).max(self.progress.get(&id).copied().unwrap_or(0.0));
        Some(Video {
            kind, title, channel, avatar, thumb, views, age, live, progress,
            channel_id: [st(&v["channel_id"]), st(&m["channel_id"])].into_iter().find(|c| channel_ok(c)).unwrap_or_default(),
            duration: Some(st(&v["duration"])).filter(|s| !s.is_empty()).unwrap_or_else(|| clock(dur_s)),
            reason: st(&v["reason"]), id,
        })
    }

    fn videos<'a>(&self, items: impl IntoIterator<Item = &'a Value>, at: i64) -> Vec<Video> { self.some(items, at, MAX_ROW) }
    fn some<'a>(&self, items: impl IntoIterator<Item = &'a Value>, at: i64, n: usize) -> Vec<Video> {
        let mut seen = HashSet::new();
        items.into_iter().filter_map(|v| self.video(v, at)).filter(|v| seen.insert(v.id.clone())).take(n).collect()
    }
}

pub fn raw(db: &Connection, file: &str, key: &str) -> Value {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=? AND key=?", [file, key], |r| r.get::<_, String>(0))
        .ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null)
}

/// key -> row as JSON object, for a typed table; empty when the table is missing (a DB from an older migrator).
pub fn keyed(db: &Connection, table: &str, cols: &[&str]) -> Vec<(String, Value)> {
    let sql = format!("SELECT k, {} FROM {table} WHERE profile_id=1 ORDER BY ord", cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(","));
    let Ok(mut q) = db.prepare(&sql) else { return vec![] };
    let rows = q.query_map([], |r| {
        let mut o = serde_json::Map::new();
        for (i, c) in cols.iter().enumerate() {
            use rusqlite::types::ValueRef as V;
            let v = match r.get_ref(i + 1)? { V::Integer(x) => x.into(), V::Real(x) => x.into(), V::Text(t) => Value::String(String::from_utf8_lossy(t).into()), _ => Value::Null };
            o.insert(c.to_string(), v);
        }
        Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), Value::Object(o)))
    });
    rows.map(|r| r.flatten().collect()).unwrap_or_default()
}

pub fn load(path: &Path) -> Result<Library> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let now = twitch::now() as i64;
    let model = Value::Object(["channels", "hidden"].iter().map(|k| (k.to_string(), raw(&db, "youtube-model.json", k))).collect());
    let history: Vec<Value> = keyed(&db, "youtube_history", &["id", "t", "d", "title", "thumb", "channel", "ts", "done"]).into_iter().map(|x| x.1).collect();
    let frac = |h: &Value| { let (t, d) = (h["t"].as_f64().unwrap_or(0.0), h["d"].as_f64().unwrap_or(0.0)); if d > 0.0 { t / d } else { 0.0 } };
    let done = |h: &Value| h["done"].as_i64() == Some(1) || frac(h) >= 0.92;
    let cx = Cx {
        now,
        dropped: follow_edits(&db).1,
        thumbs: keyed(&db, "youtube_thumbs", &["u"]).into_iter().map(|(k, v)| (k, st(&v["u"]))).collect(),
        meta: keyed(&db, "youtube_meta", &["channel", "channel_id", "duration_s", "views_n", "published", "live"]).into_iter().collect(),
        avatars: keyed(&db, "youtube_channels", &["avatar"]).into_iter().filter_map(|(k, v)| Some((k, https(v["avatar"].as_str()?)))).collect(),
        progress: history.iter().filter(|h| frac(h) > 0.0).map(|h| (st(&h["id"]), if done(h) { 1.0 } else { frac(h) as f32 })).collect(),
        hidden: model["hidden"].as_array().into_iter().flatten().map(st).collect(),
    };
    let done_ids: HashSet<String> = history.iter().filter(|h| done(h)).map(|h| st(&h["id"])).collect();
    let cache = |k: &str| raw(&db, "youtube-cache.json", k);
    let algo: Vec<Value> = raw(&db, "youtube-algo-rows.json", "rows").as_array().cloned().unwrap_or_default();
    let algo_rows = |g: &'static str| algo.iter().filter(move |r| r["group"].as_str() == Some(g));
    let algo_at = raw(&db, "youtube-algo-rows.json", "ts").as_i64().unwrap_or(0);
    let items = |r: &Value| -> Vec<Video> { cx.videos(r["items"].as_array().into_iter().flatten(), algo_at) };
    let at = |v: &Value| v["ts"].as_i64().unwrap_or(0);
    let row = |id: &str, title: &str, items: Vec<Video>| YRow { id: id.into(), title: title.into(), items };
    let algo_title = |r: &Value| -> String {
        let t = st(&r["title"]);
        if r["group"].as_str() != Some("topic") { return t; }
        let terms: Vec<String> = r["terms"].as_array().into_iter().flatten().map(st).collect();
        let titles: Vec<String> = r["items"].as_array().into_iter().flatten().map(|c| st(&c["title"])).collect();
        topic_title(&terms, &titles, &t)
    };

    // known cards (any cached feed or algo row) give history entries their channel, views and art
    let mut known: HashMap<String, Value> = HashMap::new();
    if let Ok(mut q) = db.prepare("SELECT json FROM raw WHERE profile_id=1 AND file='youtube-cache.json'") {
        for j in q.query_map([], |r| r.get::<_, String>(0)).into_iter().flatten().flatten() {
            let v: Value = serde_json::from_str(&j).unwrap_or(Value::Null);
            for c in v["cards"].as_array().into_iter().chain(v["rows"].as_array().into_iter().flatten().filter_map(|r| r["items"].as_array())).flatten() { known.entry(st(&c["id"])).or_insert_with(|| c.clone()); }
        }
    }
    for c in algo.iter().flat_map(|r| r["items"].as_array().into_iter().flatten()) { known.entry(st(&c["id"])).or_insert_with(|| c.clone()); }
    let from_history = |h: &Value| -> Value {
        let mut c = known.get(&st(&h["id"])).cloned().unwrap_or_else(|| serde_json::json!({}));
        for k in ["id", "title", "channel"] { if c[k].as_str().unwrap_or("").is_empty() { c[k] = h[k].clone(); } }
        if c["thumb"].as_str().unwrap_or("").is_empty() { c["thumb"] = h["thumb"].clone(); }
        // its length was measured by the player; what "3 days ago" was counted from is not known here
        if c["duration_s"].as_i64().unwrap_or(0) == 0 && c["duration"].as_str().unwrap_or("").is_empty() { c["duration_s"] = (h["d"].as_f64().unwrap_or(0.0) as i64).into(); }
        c["age"] = "".into();
        c["live"] = false.into(); c["is_live"] = false.into();
        c["reason"] = "Continue where you left off".into();
        c
    };

    let mut by_ts = history.clone();
    by_ts.sort_by_key(|h| -h["ts"].as_i64().unwrap_or(0));
    let cont: Vec<Value> = by_ts.iter().filter(|h| { let f = frac(h); (f > 0.02 || h["t"].as_f64().unwrap_or(0.0) >= 60.0) && f < 0.92 && !done(h) }).map(&from_history).collect();
    // Recommended: read from YouTube beside what was watched last (ytfeed::recommend); the old box's list until there is one
    let recs = cache(crate::ytfeed::RECS);
    let fresh = now - at(&recs) < 14 * 86400;
    let (picks, picks_at) = if fresh { (crate::ytfeed::mix(&recs), at(&recs)) }
        else { let h = cache("home"); (h["rows"].as_array().into_iter().flatten().flat_map(|r| r["items"].as_array().cloned().unwrap_or_default()).collect(), at(&h)) };
    let subs_rows = cache("subscriptions")["rows"].as_array().cloned().unwrap_or_default();
    let subs: Vec<Value> = subs_rows.iter().filter(|r| r["id"] == "yt-subs-all").flat_map(|r| r["items"].as_array().cloned().unwrap_or_default()).collect();
    let subs: Vec<Value> = subs.into_iter().filter(|c| !cx.dropped.contains(&st(&c["channel_id"]))).collect();
    let trending = cache("trending");

    let mut lib = Library::default();
    // Home: Continue, New from subs, Recommended, Because you watched, favourites, then the old box's rows. Those that claim to
    // be of today (For you, Trending, the time of day) are only shown while they are.
    let new = |r: i64| now - r < 7 * 86400;
    let mut home = vec![row("yt-continue", "Continue watching", cx.videos(&cont, 0)),
                        row("yt-subscriptions", "New from channels you follow", cx.videos(subs.iter().filter(|c| !done_ids.contains(&st(&c["id"]))), 0)),
                        row("yt-picks", "Recommended", cx.videos(&picks, picks_at))];
    if fresh {
        for r in recs["rows"].as_array().into_iter().flatten().take(4) { home.push(row(&format!("yt-more-{}", st(&r["id"])), &format!("Because you watched {}", clean(&st(&r["title"]))), cx.videos(r["items"].as_array().into_iter().flatten(), at(&recs)))); }
    }
    if new(algo_at) { for r in algo_rows("algo") { home.push(row(&st(&r["id"]), &st(&r["title"]), items(r))); } }
    for r in algo_rows("favourites").filter(|r| r["id"] == "yt-favourites" || r["id"] == "yt-live") { home.push(row(&st(&r["id"]), &st(&r["title"]), cx.videos(r["items"].as_array().into_iter().flatten().filter(|c| c["live"] != true || new(algo_at)), algo_at))); }
    if new(at(&trending)) { home.push(row("yt-trending", "Trending", cx.videos(trending["cards"].as_array().into_iter().flatten(), at(&trending)))); }
    for g in ["because", "back", "tod", "topic"] {
        if !new(algo_at) && (g == "tod" || (g == "because" && fresh)) { continue; }
        for r in algo_rows(g).take(if g == "because" { 4 } else { 9 }) { home.push(row(&st(&r["id"]), &algo_title(r), items(r))); }
    }
    for r in algo.iter().filter(|r| r["id"] == "yt-like-favs") { home.push(row("yt-like-favs", &st(&r["title"]), items(r))); }
    for r in home.iter_mut().filter(|r| r.id.starts_with("yt-fav")) { r.items.retain(|v| !cx.dropped.contains(&v.channel_id)); }
    // no video in two rows; watched ones leave every row but Continue. What is on Recommended leaves the "Because" rows, not
    // the other way round: they have more to give
    let mut seen: HashSet<String> = home[0].items.iter().map(|v| v.id.clone()).collect();
    for r in &mut home {
        if r.id == "yt-continue" { continue; }
        r.items.retain(|v| !done_ids.contains(&v.id) && seen.insert(v.id.clone()));
    }
    home.retain(|r| r.items.len() >= MIN_ROW || (r.id == "yt-live" || r.id == "yt-continue") && !r.items.is_empty());
    lib.tabs[0] = home;

    // Subscriptions: the uploads feed (by date, what was watched in its place with its mark), one row per favourite creator, new from channels you watch, back to
    let mut subs_tab = vec![row("yt-subscriptions", "New from channels you follow", cx.some(&subs, 0, crate::ytfeed::SUBS_CAP))];
    lib.follows = followed(&db);
    subs_tab.push(row("yt-channels", "Channels", lib.follows.clone()));
    for r in algo_rows("favourites").filter(|r| st(&r["id"]).starts_with("yt-fav-")) { subs_tab.push(row(&st(&r["id"]), &format!("Latest from {}", st(&r["title"])), items(r))); }
    for r in algo.iter().filter(|r| r["id"] == "yt-new-from").chain(algo_rows("back")) { subs_tab.push(row(&st(&r["id"]), &algo_title(r), items(r))); }
    for r in subs_tab.iter_mut().filter(|r| r.id.starts_with("yt-fav")) { r.items.retain(|v| !cx.dropped.contains(&v.channel_id)); }
    subs_tab.retain(|r| r.items.len() >= MIN_ROW || !r.items.is_empty() && matches!(r.id.as_str(), "yt-channels" | "yt-subscriptions"));
    lib.tabs[1] = subs_tab;

    // Live (YouTube part; the Twitch rows are added live by the Section)
    let mut live = vec![];
    for r in algo.iter().filter(|r| r["id"] == "yt-live") { live.push(row("yt-live", "Live now from your favourites", items(r))); }
    live.push(row("yt-yt-live", "Live on YouTube", { let l = cache("live"); cx.videos(l["cards"].as_array().into_iter().flatten(), at(&l)) }));
    live.retain(|r| !r.items.is_empty());
    lib.tabs[LIVE] = live;

    // Search: the keyboard, quick searches (topics and favourite creators: their results open as a row here); then the topic rows
    let mut quick = vec![Video { kind: Kind::Search, title: "Search YouTube".into(), reason: "Type anything: videos, channels, playlists".into(), ..Default::default() }];
    let topics: Vec<(String, Vec<Video>)> = algo_rows("topic").map(|r| (algo_title(r), items(r))).collect();
    let mut names: Vec<String> = topics.iter().map(|t| t.0.clone()).collect();
    for (_, f) in keyed(&db, "youtube_favourites", &["name", "query", "quiet"]) {
        if f["quiet"].as_i64() != Some(1) { names.push(Some(st(&f["query"])).filter(|q| !q.is_empty()).unwrap_or_else(|| st(&f["name"]))); }
    }
    let mut seen_q = HashSet::new();
    for q in names.into_iter().filter(|q| !q.is_empty() && seen_q.insert(q.to_lowercase())) {
        quick.push(Video { kind: Kind::Search, title: q.clone(), reason: format!("Search for “{q}”"), id: q, ..Default::default() });
    }
    let mut search = vec![row("yt-search", "Quick searches", quick)];
    for (t, v) in topics { if v.len() >= MIN_ROW { search.push(row("yt-topic", &format!("Topic: {t}"), v)); } }
    lib.tabs[3] = search;

    // Library: continue, the TV history, our own plays, playlists
    let mut library = vec![row("yt-continue", "Continue watching", cx.videos(&cont, 0)),
                           row("yt-box", "Watched here", cx.videos(&by_ts.iter().map(|h| { let mut c = from_history(h); c["reason"] = "You watched this".into(); c }).collect::<Vec<_>>(), 0)),
                           row("yt-history", "Watch again", { let h = cache("history"); cx.videos(h["cards"].as_array().into_iter().flatten(), at(&h)) })];
    let pls: Vec<Video> = { let p = cache("playlists"); p["cards"].as_array().into_iter().flatten()
        // the account's own Watch later and Liked open only for the account (ytacct has the first)
        .filter_map(|c| cx.video(c, at(&p))).filter(|v| !matches!(v.id.as_str(), "WL" | "LL")).collect() };
    library.push(row("yt-playlists", "Your playlists", pls));
    library.retain(|r| !r.items.is_empty());
    lib.tabs[4] = library;

    lib.seen = cx.progress;
    lib.twitch_favs = keyed(&db, "twitch_favourites", &["name", "login", "group"]).into_iter()
        .map(|(_, f)| twitch::Fav { name: st(&f["name"]), login: st(&f["login"]).to_lowercase(), group: st(&f["group"]) })
        .filter(|f| twitch::valid_login(&f.login)).collect();
    lib.aff = model["channels"].as_object().into_iter().flatten().filter_map(|(k, c)| Some((k.clone(), c["aff"].as_f64()?))).collect();
    let acc = raw(&db, "youtube-account.json", "name");
    lib.account = st(&acc);
    lib.account_avatar = https(&st(&raw(&db, "youtube-account.json", "avatar")));
    Ok(lib)
}

/// Rows whose order is time (newest upload first, last watched first): never shuffled.
pub fn chronological(id: &str) -> bool { matches!(id, "yt-continue" | "yt-subscriptions" | "yt-live" | "yt-new-from" | "yt-box" | "yt-history" | "yt-picks") || id.starts_with("yt-more-") || id.starts_with("yt-fav-") }

/// A different Home on each visit: the first `pin` rows keep their place (Recommended, Continue, New from subscriptions:
/// the plain top of the page), the rows below come in a new order, and every non-chronological row deals its cards anew.
/// seed 0 = the stored order (tests, screenshots).
pub fn vary(rows: &[YRow], pin: usize, seed: u64) -> Vec<YRow> {
    let mut out = rows.to_vec();
    if seed == 0 { return out; }
    let mut rng = seed;
    let mut shuffle = |n: usize, swap: &mut dyn FnMut(usize, usize)| { for i in (1..n).rev() { swap(i, (crate::rest::next(&mut rng) % (i as u64 + 1)) as usize) } };
    let pin = pin.min(out.len());
    let tail = &mut out[pin..];
    let n = tail.len();
    shuffle(n, &mut |a, b| tail.swap(a, b));
    for r in out.iter_mut().filter(|r| !chronological(&r.id)) {
        let n = r.items.len();
        let items = &mut r.items;
        shuffle(n, &mut |a, b| items.swap(a, b));
    }
    out
}

/// Resume points (seconds, a few back) for videos left part-way, from youtube_history.
pub fn resume_points(db: &Path) -> HashMap<String, i64> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map(|c| keyed(&c, "youtube_history", &["t", "d", "done"]).into_iter()
        .filter_map(|(k, h)| { let (t, d) = (h["t"].as_i64()?, h["d"].as_i64()?); (t >= 15 && d > 0 && (t as f64) / (d as f64) < 0.92 && h["done"].as_i64() != Some(1)).then(|| (k, t - 3)) }).collect())
        .unwrap_or_default()
}

/// Twitch streams -> cards.
pub fn stream_video(s: &twitch::Stream) -> Video {
    let hours = chrono::DateTime::parse_from_rfc3339(&s.started_at).ok().map(|d| (twitch::now() as i64 - d.timestamp()) / 60);
    Video {
        kind: Kind::Twitch, id: s.login.clone(), title: Some(clean(&s.title)).filter(|t| !t.is_empty()).unwrap_or_else(|| s.display.clone()),
        channel: s.display.clone(), avatar: s.avatar.clone(), thumb: s.thumb.clone(), live: true,
        views: format!("{} watching", count(s.viewers)),
        age: [s.game.clone(), hours.filter(|m| *m > 0).map(|m| if m >= 60 { format!("live for {} h {} min", m / 60, m % 60) } else { format!("live for {m} min") }).unwrap_or_default()]
            .into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  "),
        reason: s.reason.clone(), ..Default::default()
    }
}

/// The Live tab: the user's streamers (with the account tile), recommended, YouTube live, top on Twitch.
pub fn live_rows(lib: &Library, live: &twitch::Live, account: &str, signed_in: bool) -> Vec<YRow> {
    let tile = Video {
        kind: Kind::SignIn, id: "twitch".into(),
        title: if signed_in { "Twitch account".into() } else { "Sign in to Twitch".into() },
        channel: if signed_in { if account.is_empty() { "Signed in".into() } else { account.to_string() } } else { "Add the channels you follow".into() },
        reason: if signed_in { "Your followed channels are part of this row".into() } else { "Sign in with your phone, no typing".into() },
        ..Default::default()
    };
    let mut mine: Vec<Video> = live.mine.iter().map(stream_video).collect();
    if signed_in { mine.push(tile) } else { mine.insert(0, tile) }
    let mut rows = vec![YRow { id: "tw-mine".into(), title: "Live now · your streamers on Twitch".into(), items: mine }];
    rows.extend(lib.tabs[LIVE].iter().cloned());
    for (id, title, s) in [("tw-rec", "Live in the games your streamers play", &live.recommended), ("tw-top", "Top live on Twitch", &live.top)] {
        if !s.is_empty() { rows.push(YRow { id: id.into(), title: title.into(), items: s.iter().map(stream_video).take(MAX_ROW).collect() }); }
    }
    rows
}

// ------------------------------------------------------------------ followed channels, recent searches (this device's own)

const FOLLOW: &str = "youtube-follow.json";

/// What was changed here: channels added (as cards, newest first), ids taken off.
fn follow_edits(db: &Connection) -> (Vec<Video>, HashSet<String>) {
    let v = raw(db, FOLLOW, "edits");
    let add = v["add"].as_array().into_iter().flatten().filter_map(|c| channel_card(&st(&c["id"]), &st(&c["title"]), &st(&c["thumb"]))).collect();
    (add, v["del"].as_array().into_iter().flatten().map(st).collect())
}

pub fn channel_card(id: &str, title: &str, thumb: &str) -> Option<Video> {
    (channel_ok(id) && !title.is_empty()).then(|| Video { kind: Kind::Channel, id: id.into(), channel_id: id.into(), title: clean(title), thumb: https(thumb), ..Default::default() })
}

/// The followed channels: added here, the favourite creators, then the account's subscriptions the old box had read; less what was taken off here.
pub fn followed(db: &Connection) -> Vec<Video> {
    let (mut all, del) = follow_edits(db);
    let subs = raw(db, "youtube-cache.json", "subscriptions");
    let subs: Vec<Video> = subs["rows"].as_array().into_iter().flatten().filter(|r| r["id"] == "yt-subs-channels").flat_map(|r| r["items"].as_array().cloned().unwrap_or_default())
        .filter_map(|c| channel_card(&st(&c["id"]), &st(&c["title"]), &st(&c["thumb"]))).collect();
    let faces: HashMap<String, String> = keyed(db, "youtube_channels", &["id", "avatar"]).into_iter().map(|(_, v)| (st(&v["id"]), st(&v["avatar"]))).collect();
    if let Ok(mut q) = db.prepare("SELECT meta FROM youtube_favourites WHERE profile_id=1 ORDER BY ord") {
        for m in q.query_map([], |r| r.get::<_, Option<String>>(0)).into_iter().flatten().flatten().flatten() {
            let m: Value = serde_json::from_str(&m).unwrap_or(Value::Null);
            for (i, c) in m["channel_ids"].as_array().into_iter().flatten().map(st).enumerate() {
                let named = subs.iter().find(|s| s.id == c).cloned();
                all.extend(named.or_else(|| channel_card(&c, &Some(st(&m["titles"][i])).filter(|t| !t.is_empty()).unwrap_or_else(|| "Channel".into()), faces.get(&c).map_or("", |s| s))));
            }
        }
    }
    all.extend(subs);
    let mut seen = HashSet::new();
    all.retain(|c| !del.contains(&c.id) && seen.insert(c.id.clone()));
    let known = raw(db, "youtube-cache.json", NAMES);
    for c in &mut all {
        let (n, t) = (clean(&st(&known[&c.id]["title"])), https(&st(&known[&c.id]["thumb"])));
        if !n.is_empty() { c.title = n; }
        if c.thumb.is_empty() { c.thumb = t; }
    }
    all
}

/// The key in youtube-cache.json of what channels call themselves: id -> {title, thumb}.
pub const NAMES: &str = "names";

/// A followed channel's page was read: its own name and picture are kept. Returns whether they are new.
pub fn learn(db: &Path, id: &str, name: &str, thumb: &str) -> Result<bool> {
    let c = store::open(db)?;
    if !followed(&c).iter().any(|x| x.id == id && (x.title != name || x.thumb.is_empty())) { return Ok(false); }
    let mut n = Some(raw(&c, "youtube-cache.json", NAMES)).filter(|n| n.is_object()).unwrap_or_else(|| serde_json::json!({}));
    n[id] = serde_json::json!({"title": name, "thumb": thumb});
    put(&c, "youtube-cache.json", NAMES, &n)?;
    Ok(true)
}

/// Follow a channel here, or stop. Returns whether it is followed now. The YouTube account is not touched.
pub fn toggle_follow(db: &Path, id: &str, name: &str, thumb: &str) -> Result<bool> {
    anyhow::ensure!(channel_ok(id), "bad channel");
    let c = store::open(db)?;
    let on = !followed(&c).iter().any(|x| x.id == id);
    let (mut add, mut del) = follow_edits(&c);
    add.retain(|x| x.id != id);
    if on { del.remove(id); add.insert(0, channel_card(id, if name.is_empty() { "Channel" } else { name }, thumb).ok_or_else(|| anyhow::anyhow!("no name"))?); } else { del.insert(id.into()); }
    let v = serde_json::json!({ "add": add.iter().map(|x| serde_json::json!({"id": x.id, "title": x.title, "thumb": x.thumb})).collect::<Vec<_>>(), "del": del.into_iter().collect::<Vec<_>>() });
    put(&c, FOLLOW, "edits", &v)?;
    Ok(on)
}

fn put(c: &Connection, file: &str, key: &str, v: &Value) -> Result<()> {
    c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", rusqlite::params![file, key, v.to_string()])?;
    Ok(())
}

const SEARCHES: &str = "youtube-searches.json";

/// What was searched for here, newest first.
pub fn searches(db: &Path) -> Vec<String> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map(|c| raw(&c, SEARCHES, "recent").as_array().into_iter().flatten().map(st).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

pub fn searched(db: &Path, q: &str) -> Result<()> {
    let q = q.trim().to_lowercase();
    if q.is_empty() { return Ok(()); }
    let mut all = searches(db);
    all.retain(|x| *x != q);
    all.insert(0, q);
    all.truncate(12);
    put(&store::open(db)?, SEARCHES, "recent", &all.into())
}

/// The user says it is done with: it leaves Continue watching and counts as watched.
pub fn mark_seen(db: &Path, v: &Video) -> Result<()> {
    let c = store::open(db)?;
    let d = keyed(&c, "youtube_history", &["d"]).into_iter().find(|x| x.0 == v.id).and_then(|x| x.1["d"].as_i64()).filter(|d| *d > 0).unwrap_or(1);
    store::upsert(&c, "youtube_history", &v.id, &serde_json::json!({"id": v.id, "t": d, "d": d, "title": v.title, "channel": v.channel, "thumb": v.thumb, "ts": twitch::now() as i64, "done": 1}))
}

// ------------------------------------------------------------------ watch later (this device's own list)

const LATER: &str = "youtube-later.json";

pub fn later(db: &Path) -> Vec<Video> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map(|c| crate::ytacct::rows_parse(&raw(&c, LATER, "rows"))).unwrap_or_default().pop().map(|r| r.items).unwrap_or_default()
}

/// Put it on the list (newest first), or take it off when it is there. Returns whether it is on the list now.
pub fn toggle_later(db: &Path, v: &Video) -> Result<bool> {
    let mut all = later(db);
    let n = all.len();
    all.retain(|x| x.id != v.id);
    let on = all.len() == n;
    if on { all.insert(0, v.clone()); all.truncate(200); }
    let row = YRow { id: "yt-later".into(), title: "Watch later".into(), items: all };
    put(&store::open(db)?, LATER, "rows", &crate::ytacct::rows_json(&[row]))?;
    Ok(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_youtube_address_has_a_place_in_the_app() {
        let v = |id: &str, t| Link::Video(id.into(), t);
        for (u, want) in [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1m30s&list=PLx", v("dQw4w9WgXcQ", 90)), ("https://youtu.be/dQw4w9WgXcQ?t=42", v("dQw4w9WgXcQ", 42)),
            ("https://m.youtube.com/shorts/dQw4w9WgXcQ", v("dQw4w9WgXcQ", 0)), ("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?start=7", v("dQw4w9WgXcQ", 7)),
            ("https://www.youtube.com/playlist?list=PLabc_1", Link::Playlist("PLabc_1".into())), ("https://www.youtube.com/watch?list=PLabc_1", Link::Playlist("PLabc_1".into())),
            ("https://www.youtube.com/@LofiGirl/videos", Link::Channel("@LofiGirl".into())), ("https://www.youtube.com/channel/UCSJ4gkVC6NrvII8umztf0Ow", Link::Channel("UCSJ4gkVC6NrvII8umztf0Ow".into())),
            ("https://www.youtube.com/results?search_query=mr+beast", Link::Search("mr beast".into())), ("https://www.youtube.com/", Link::Home), ("", Link::Home),
        ] { assert_eq!(link(u), want, "{u}"); }
        assert!(!is_youtube("https://notyoutube.com/x") && !is_youtube("https://youtube.com.evil.net/") && !is_youtube("https://a@youtube.com/"));
    }

    #[test]
    fn titles_from_outside_cannot_break_a_line() {
        assert_eq!(clean("a\u{202E}b\u{200B}c\n\nd\u{7}"), "abc d");
        assert_eq!(clean(&format!("Z{}o é", "\u{0301}".repeat(40))), "Z\u{301}\u{301}o é");
    }

    #[test]
    fn follows_searches_and_old_cards_are_honest() {
        let p = std::env::temp_dir().join(format!("yt-follow-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let (a, b) = ("UCaaaaaaaaaaaaaaaaaaaaaa", "UCbbbbbbbbbbbbbbbbbbbbbb");
        let now = twitch::now() as i64;
        {
            let c = store::open(&p).unwrap();
            put(&c, "youtube-cache.json", "subscriptions", &serde_json::json!({"rows": [{"id": "yt-subs-channels", "items": [{"id": a, "title": "Ay", "thumb": "//yt3.ggpht.com/a"}]},
                {"id": "yt-subs-all", "items": [{"id": "aaaaaaaaaaa", "title": "one", "channel_id": a, "published_at": now - 90000}]}]})).unwrap();
            put(&c, "youtube-cache.json", "history", &serde_json::json!({"ts": now - 10 * 86400, "cards": [{"id": "bbbbbbbbbbb", "title": "was live", "live": true}, {"id": "ccccccccccc", "title": "old", "age": "4 days ago"}]})).unwrap();
        }
        let l = load(&p).unwrap();
        assert_eq!((l.follows[0].title.as_str(), l.follows[0].kind, l.follows[0].thumb.as_str()), ("Ay", Kind::Channel, "https://yt3.ggpht.com/a"));
        assert_eq!(l.tabs[1].iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["yt-subscriptions", "yt-channels"]);
        let h = &l.tabs[4].iter().find(|r| r.id == "yt-history").unwrap().items;
        assert_eq!((h.len(), h[0].age.as_str()), (1, "2 weeks ago"), "a stream of ten days ago is not live; 4 days then is 2 weeks now");
        assert!(!toggle_follow(&p, a, "Ay", "").unwrap() && toggle_follow(&p, b, "Bee", "").unwrap());
        let l = load(&p).unwrap();
        assert_eq!(l.follows.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Bee"]);
        assert!(!l.tabs[1].iter().any(|r| r.id == "yt-subscriptions"), "its uploads go with it");
        assert!(toggle_follow(&p, a, "Ay", "").unwrap() && toggle_follow(&p, "nope", "", "").is_err());
        for q in ["Lofi ", "mr beast", "lofi"] { searched(&p, q).unwrap(); }
        assert_eq!(searches(&p), ["lofi", "mr beast"]);
        store::upsert(&store::open(&p).unwrap(), "youtube_history", "ddddddddddd", &serde_json::json!({"id": "ddddddddddd", "title": "half", "t": 50, "d": 100, "ts": now})).unwrap();
        let l = load(&p).unwrap();
        assert_eq!((l.tabs[0][0].id.as_str(), l.tabs[0][0].items[0].duration.as_str(), l.seen["ddddddddddd"]), ("yt-continue", "1:40", 0.5));
        mark_seen(&p, &l.tabs[0][0].items[0]).unwrap();
        let l = load(&p).unwrap();
        assert!(l.tabs[0].iter().all(|r| r.id != "yt-continue") && l.seen["ddddddddddd"] == 1.0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn watch_later_keeps_its_order_and_forgets() {
        let p = std::env::temp_dir().join(format!("yt-later-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        store::open(&p).unwrap().execute_batch("CREATE TABLE IF NOT EXISTS raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT, PRIMARY KEY(profile_id, file, key))").unwrap();
        let v = |id: &str| Video { id: id.into(), title: id.into(), ..Default::default() };
        assert!(later(&p).is_empty());
        assert!(toggle_later(&p, &v("aaaaaaaaaaa")).unwrap() && toggle_later(&p, &v("bbbbbbbbbbb")).unwrap());
        assert_eq!(later(&p).iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["bbbbbbbbbbb", "aaaaaaaaaaa"]);
        assert!(!toggle_later(&p, &v("bbbbbbbbbbb")).unwrap());
        assert_eq!(later(&p).len(), 1);
        let _ = std::fs::remove_file(&p);
    }
}
