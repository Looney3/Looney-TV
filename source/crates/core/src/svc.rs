//! Service sync: what the user's signed-in streaming services show them (Continue Watching and their home rows), read
//! by tv.looney.web's hidden session (web/README.md "Service sync"). Ported from the laptop's svcsync.py (clean / merge).
//! The web app ships raw page cards; everything here decides: which services to load, whether a session is real, the
//! cleaned Continue Watching items, and the title -> watch URL offers the rows play through.
//! Nothing here sees a cookie or token value: the page reports only which marker NAMES exist.
use crate::data::{self, Item, Link};
use crate::recs::Why;
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf}};

/// One service the sync loads: its signed-in home page, the host that page must end on (a signed-out visit lands on a
/// login or marketing page elsewhere), and the session markers (cookie names on `domains`, localStorage keys on the page).
pub struct Spec { pub id: &'static str, pub home: &'static str, pub host: &'static str, pub domains: &'static [&'static str],
                  pub cookies: &'static [&'static str], pub ls: &'static [&'static str] }

/// Markers checked on the box 2026-11-25 (names only): Netflix NetflixId, Prime at-main-av (primevideo.com) / at-main
/// (amazon.com), Paramount+ CBS_COM, Hulu _hulu_uid, Peacock idsession, Disney+ its web token key in localStorage.
/// Max and Apple TV set the same cookies signed in or out: there the page itself decides (rows on the app host).
pub const SPECS: &[Spec] = &[
    Spec { id: "netflix", home: "https://www.netflix.com/browse", host: "www.netflix.com", domains: &["netflix.com"], cookies: &["NetflixId"], ls: &[] },
    Spec { id: "prime", home: "https://www.primevideo.com/storefront/home/", host: "www.primevideo.com", domains: &["primevideo.com", "amazon.com"], cookies: &["at-main-av", "at-main"], ls: &[] },
    Spec { id: "disney", home: "https://www.disneyplus.com/home", host: "www.disneyplus.com", domains: &["disneyplus.com"], cookies: &[],
           ls: &["DTCI-DISNEYPLUS.WEB-PROD.token", "__bam_sdk_access--disney-svod-3d9324fc_prod"] },
    Spec { id: "max", home: "https://play.hbomax.com/", host: "play.hbomax.com", domains: &["hbomax.com"], cookies: &[], ls: &[] },
    Spec { id: "hulu", home: "https://www.hulu.com/hub/home", host: "www.hulu.com", domains: &["hulu.com"], cookies: &["_hulu_uid"], ls: &[] },
    Spec { id: "paramount", home: "https://www.paramountplus.com/home/", host: "www.paramountplus.com", domains: &["paramountplus.com"], cookies: &["CBS_COM"], ls: &[] },
    Spec { id: "peacock", home: "https://www.peacocktv.com/watch/home", host: "www.peacocktv.com", domains: &["peacocktv.com"], cookies: &["idsession"], ls: &[] },
    Spec { id: "appletv", home: "https://tv.apple.com/", host: "tv.apple.com", domains: &["apple.com"], cookies: &[], ls: &[] },
];
pub fn spec(id: &str) -> Option<&'static Spec> { SPECS.iter().find(|s| s.id == id) }

/// Whose profile to use on each service. The names come from `profiles.json` in the app's data folder (the Windows
/// installer asks for them): {"default": "Alex", "hulu": "Movie Room"}. "default" is for every service not named.
/// The sync reads that profile's rows and the web app presses it on a "Who's watching?" screen; a service with no profile
/// of that name keeps its picker on screen (never another profile silently).
const PROFILES: &[(&str, &str)] = &[("hulu", "Movie Room")];
const PROFILE: &str = "Alex";
static OWN_PROFILES: std::sync::LazyLock<Option<std::collections::HashMap<String, String>>> = std::sync::LazyLock::new(|| {
    let dir = std::env::var_os("LOONEYTV_DATA").map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("LooneyTV")))?;
    let text = std::fs::read_to_string(dir.join("profiles.json")).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
});
pub fn profile(id: &str) -> &'static str {
    if let Some(m) = OWN_PROFILES.as_ref() {
        if let Some(name) = m.get(id).or_else(|| m.get("default")) { return name; }
    }
    PROFILES.iter().find(|p| p.0 == id).map_or(PROFILE, |p| p.1)
}
/// Services whose pages never name the active profile: the sync starts at their "Who's watching?" page and presses the user's own, every time.
const PICK: &[(&str, &str)] = &[("hulu", "https://www.hulu.com/profiles"), ("peacock", "https://www.peacocktv.com/watch/profiles"), ("prime", "https://www.primevideo.com/profiles")];

/// Services whose own app on the box stops short (Prime and Paramount+ open the title's info page): with a web session
/// they play in our web app, where web/src/main/assets/ext/svc.js drives the page to playback.
pub const WEB_FIRST: &[&str] = &["prime", "paramount"];

/// What a service title's page carries in its URL fragment (never sent to the site): the profile to press and what to
/// play, for svc.js (the page engine) and WebActivity (loader, reports, Back). `cw`: it came from the service's own
/// Continue Watching, so the page's Resume button is the right press, not a season/episode pick.
pub fn play_req(id: &str, it: &Item, se: Option<(i64, i64)>, last: bool, cached: bool) -> Value {
    let (season, episode) = se.unwrap_or((0, 0));
    json!({"cached": cached, "search": data::search_url(id, &it.title), "svc": id, "profile": profile(id), "title": it.title, "site": data::service(id).map_or("", |s| s.name), "season": season, "episode": episode,
           "kind": it.kind, "year": it.year, "at": it.pos, "poster": it.poster, "backdrop": it.backdrop, "accent": it.accent,
           "cw": it.reason.starts_with("svc:"), "last": last})
}

/// Resolved watch addresses, per service title and episode, in the store's `raw` table (file "svcurl4": the earlier lists held another title's or episode's address): learned when a service
/// title plays (the web app's "svcurl" event), so the next Play goes straight to the player page. Only https URLs on the
/// service's own hosts are kept (data::service_for, the playback trust boundary); an empty URL forgets the entry (stale).
/// (The year too: "The Addams Family" is a film of 1991 and another of 2019.)
pub fn url_key(id: &str, title: &str, year: &str, se: Option<(i64, i64)>) -> String {
    let (s, e) = se.unwrap_or((0, 0));
    format!("{id}|{}|{s}|{e}", store::norm(&format!("{title} {year}")))
}
pub fn url_get(db: &Path, key: &str) -> Option<String> {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    c.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='svcurl4' AND key=?", [key], |r| r.get::<_, String>(0)).ok()
}
pub fn url_put(db: &Path, key: &str, url: &str) {
    let id = key.split('|').next().unwrap_or_default();
    let Ok(c) = rusqlite::Connection::open(db) else { return };
    if url.is_empty() { let _ = c.execute("DELETE FROM raw WHERE profile_id=1 AND file='svcurl4' AND key=?", [key]); return; }
    if !data::service_for(url).is_some_and(|s| s.id == id) { return; }
    let _ = c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'svcurl4', ?, ?)", [key, url]);
}

/// "S1 E3" / "Season 1 Episode 3" in `s`: (1, 3).
pub fn parse_se(s: &str) -> Option<(i64, i64)> {
    let i = find_se(s)?;
    let l = s.to_ascii_lowercase();
    let end = se_at(l.as_bytes(), i)?;
    let n: Vec<i64> = l[i..end].split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
    (n.len() == 2).then(|| (n[0], n[1]))
}

/// A service is synced again after this long; a signed-out one only after `OUT_GAP` (or when its sign-in page was used).
pub const GAP: i64 = 30 * 60;
pub const OUT_GAP: i64 = 12 * 3600;

/// One cleaned card: Continue Watching (with `sub` / `progress`) or a home-row title.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Card { pub title: String, pub sub: String, pub url: String, pub image: String, pub progress: Option<f64> }

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Cw { pub service: String, pub card: Card, pub rank: usize, pub ts: i64 }

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Svc { pub t: i64, pub state: String, pub signed: Option<bool>, pub n: usize,
    /// The active profile as the service's own page named it at the last read that showed one (nav.js whoNow).
    pub who: String }

/// svc.json beside the store (the launcher's own file; no secrets: titles, art, links, progress).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub services: HashMap<String, Svc>,
    pub items: Vec<Cw>,
    /// service -> its home rows (title, cards), newest read
    pub rows: HashMap<String, Vec<(String, Vec<Card>)>>,
    /// Everything the services' history pages showed (Netflix viewing activity, Prime watch history), one entry per title, newest time kept.
    pub hist: Vec<Hist>,
    /// service -> when its history was last read (a service with none yet gets the full import, the rest the first pages)
    pub hist_t: HashMap<String, i64>,
}

/// One watched title from a history page.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Hist { pub service: String, pub title: String, pub ts: i64, pub url: String }

/// History pages by service (only these services have one; the others show Continue / Watch again rows on their home page).
pub const HISTORY: &[(&str, &str)] = &[("netflix", "https://www.netflix.com/viewingactivity"), ("prime", "https://www.primevideo.com/settings/watch-history")];
const HIST_GAP: i64 = 2 * 3600;   // the user: everything fresh every 2 hours (2026-12-19)
const HIST_CAP: usize = 6000;

pub fn file(db: &Path) -> PathBuf { db.with_file_name("svc.json") }

fn st(v: &Value, k: &str) -> String { v[k].as_str().unwrap_or_default().to_string() }

fn card_json(c: &Card) -> Value { json!({"title": c.title, "sub": c.sub, "url": c.url, "image": c.image, "progress": c.progress}) }
fn card_of(v: &Value) -> Card { Card { title: st(v, "title"), sub: st(v, "sub"), url: st(v, "url"), image: st(v, "image"), progress: v["progress"].as_f64() } }

impl State {
    pub fn load(db: &Path) -> State { std::fs::read_to_string(file(db)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|v| State::from_json(&v)).unwrap_or_default() }
    pub fn save(&self, db: &Path) {
        let tmp = file(db).with_extension("json.tmp");
        if std::fs::write(&tmp, self.to_json().to_string()).and_then(|_| std::fs::rename(&tmp, file(db))).is_err() { eprintln!("svc.json: not written"); }
    }
    /// Signed in, and the page named the user's own profile: several people share these accounts, and what one of them watches must
    /// never become the user's rows, Continue Watching or taste. No name seen = not proven = not used.
    pub fn mine(&self, id: &str) -> bool { self.services.get(id).is_some_and(|s| s.signed == Some(true) && s.who.eq_ignore_ascii_case(profile(id))) }
    pub fn from_json(v: &Value) -> State {
        let services = v["services"].as_object().into_iter().flatten().map(|(k, s)| (k.clone(), Svc { t: s["t"].as_i64().unwrap_or(0), state: st(s, "state"),
            signed: s["signed"].as_bool(), n: s["n"].as_u64().unwrap_or(0) as usize, who: st(s, "who") })).collect();
        let items = v["items"].as_array().into_iter().flatten().map(|i| Cw { service: st(i, "service"), card: card_of(i), rank: i["rank"].as_u64().unwrap_or(0) as usize,
            ts: i["ts"].as_i64().unwrap_or(0) }).collect();
        let rows = v["rows"].as_object().into_iter().flatten().map(|(k, r)| (k.clone(), r.as_array().into_iter().flatten()
            .map(|r| (st(r, "title"), r["cards"].as_array().into_iter().flatten().map(card_of).collect())).collect())).collect();
        let hist = v["hist"].as_array().into_iter().flatten().map(|h| Hist { service: st(h, "service"), title: st(h, "title"), ts: h["ts"].as_i64().unwrap_or(0), url: st(h, "url") }).collect();
        let hist_t = v["hist_t"].as_object().into_iter().flatten().map(|(k, t)| (k.clone(), t.as_i64().unwrap_or(0))).collect();
        State { services, items, rows, hist, hist_t }
    }
    pub fn to_json(&self) -> Value {
        json!({
            "services": self.services.iter().map(|(k, s)| (k.clone(), json!({"t": s.t, "state": s.state, "signed": s.signed, "n": s.n, "who": s.who}))).collect::<serde_json::Map<_, _>>(),
            "items": self.items.iter().map(|i| { let mut c = card_json(&i.card); c["service"] = i.service.clone().into(); c["rank"] = i.rank.into(); c["ts"] = i.ts.into(); c }).collect::<Vec<_>>(),
            "hist": self.hist.iter().map(|h| json!({"service": h.service, "title": h.title, "ts": h.ts, "url": h.url})).collect::<Vec<_>>(),
            "hist_t": self.hist_t,
            "rows": self.rows.iter().map(|(k, r)| (k.clone(), Value::Array(r.iter().map(|(t, cs)| json!({"title": t, "cards": cs.iter().map(card_json).collect::<Vec<_>>()})).collect()))).collect::<serde_json::Map<_, _>>(),
        })
    }
    /// Services whose last sync showed a real session.
    pub fn signed(&self) -> Vec<&str> { let mut v: Vec<&str> = self.services.iter().filter(|s| s.1.signed == Some(true)).map(|s| s.0.as_str()).collect(); v.sort(); v }
}

/// The sync request for the web app: services due (never synced, or older than GAP; signed-out ones after OUT_GAP),
/// stalest first. `force`: ids to load now whatever their age (a sign-in page was just used).
pub fn jobs(state: &State, now: i64, force: &HashSet<String>) -> Value {
    let mut due: Vec<(i64, &Spec)> = SPECS.iter().filter_map(|s| {
        let last = state.services.get(s.id);
        let t = last.map_or(0, |l| l.t);
        let gap = if last.is_some_and(|l| l.signed == Some(false)) { OUT_GAP } else { GAP };
        (force.contains(s.id) || now - t >= gap).then_some((if force.contains(s.id) { -1 } else { t }, s))
    }).collect();
    due.sort_by_key(|d| d.0);
    let mut jobs: Vec<Value> = due.iter().map(|(_, s)| json!({"id": s.id, "url": PICK.iter().find(|p| p.0 == s.id).map_or(s.home, |p| p.1), "profile": profile(s.id), "domains": s.domains, "cookies": s.cookies, "ls": s.ls,
        "wait": 3500, "every": 1500, "ticks": 26})).collect();
    // a signed-in service's history page, after its home page (which picks the profile): the first read pages through all of it, later ones the newest pages
    for (id, url) in HISTORY {
        let Some(sp) = spec(id) else { continue };
        // first = nothing read yet (a failed try is in hist_t too: it waits HIST_GAP like a good read, so a history page that
        // wants a password again, Prime's does, is not re-tried in every sync)
        let first = !state.hist.iter().any(|h| h.service == *id);
        if !state.mine(id) || state.hist_t.get(*id).is_some_and(|t| now - t < HIST_GAP) && !force.contains(*id) { continue; }
        jobs.push(json!({"id": id, "hist": true, "url": url, "profile": profile(id), "domains": sp.domains, "cookies": [], "ls": [],
            "wait": 4000, "every": if first { 1200 } else { 1500 }, "ticks": if first { 400 } else { 12 }}));
    }
    json!({"jobs": jobs})
}

/// Is the session real? A sign-in page = no. Otherwise the markers decide where the service has them (present = yes,
/// none = no, unless the read timed out); where it has none, rows read on the app's own host = yes. Anything else (a profile gate, a time-out
/// without markers) = unknown.
pub fn signed(sp: &Spec, state: &str, at: &str, have: &[String]) -> Option<bool> {
    if state == "signedout" { return Some(false); }
    let marks = !sp.cookies.is_empty() || !sp.ls.is_empty();
    let has = have.iter().any(|h| sp.cookies.contains(&h.as_str()) || h.strip_prefix("ls:").is_some_and(|k| sp.ls.contains(&k)));
    if has { return Some(true); }
    // a time-out read nothing at all (the markers are read at the end): no answer
    if marks { return (state != "timeout" && !state.is_empty()).then_some(false); }
    (state == "ok" && at.split('/').next() == Some(sp.host)).then_some(true)
}

/// "S1 E3", "Season 1 Episode 3", "S1:E3" at byte `i` of `s` (ASCII-lowered): the end of the match.
fn se_at(l: &[u8], i: usize) -> Option<usize> {
    let word = |i: usize, w: &[&str]| w.iter().find(|x| l[i..].starts_with(x.as_bytes())).map(|x| i + x.len());
    let digits = |i: usize| { let mut j = i; while j < l.len() && l[j].is_ascii_digit() { j += 1; } (j > i).then_some(j) };
    let skip = |mut i: usize| { while i < l.len() && matches!(l[i], b' ' | b':' | b',' | b'.' | b'-') { i += 1; } i };
    if i > 0 && l[i - 1].is_ascii_alphanumeric() { return None; }
    let j = digits(skip(word(i, &["season", "s"])?))?;
    let k = skip(j);
    digits(skip(word(k, &["episode", "ep", "e"])?))
}

fn find_se(s: &str) -> Option<usize> { let l = s.to_ascii_lowercase(); (0..l.len()).filter(|&i| s.is_char_boundary(i)).find(|&i| se_at(l.as_bytes(), i).is_some()) }

/// "1h 5m remaining" / "52 minutes remaining" / "14m left" anywhere in `s`, as "1h 5m left".
fn left(s: &str) -> Option<String> {
    let l = s.to_ascii_lowercase();
    let at = l.find(" remaining").or_else(|| l.find(" left"))?;
    let words: Vec<&str> = l[..at].split_whitespace().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let num = |w: &str, u: &[&str]| u.iter().find_map(|x| w.strip_suffix(x)).and_then(|n| n.parse::<u32>().ok());
    let (mut h, mut m) = (None, None);
    for (n, w) in words.iter().enumerate() {
        if let Some(x) = num(w, &["h", "hr", "hrs", "hours", "hour"]) { h = Some(x) }
        else if let Some(x) = num(w, &["m", "min", "mins", "minutes", "minute"]) { m = Some(x) }
        else if let (Ok(x), Some(u)) = (w.parse::<u32>(), words.get(n + 1)) {
            if u.starts_with('h') { h = Some(x) } else if u.starts_with("m") { m = Some(x) }
        }
    }
    let m = m?;
    Some(format!("{}{m}m left", h.map(|h| format!("{h}h ")).unwrap_or_default()))
}

/// Page cards -> cards: junk and duplicates out, "Show: S1 E3 Name" split into title + sub, minutes left, progress kept
/// only between 1% and 97% (a full bar is a finished episode with the next one up; an empty one has not started).
/// Every URL must be on `service`'s own https hosts (data::service_for, the playback trust boundary).
pub fn clean(service: &str, raw: &[Value]) -> Vec<Card> {
    let mut out: Vec<Card> = vec![];
    for c in raw {
        let mut url = st(c, "url");
        if !data::service_for(&url).is_some_and(|s| s.id == service) { continue; }
        if let Some(id) = url.split("jbv=").nth(1).map(|x| x.split('&').next().unwrap_or("")).filter(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit())) {
            url = format!("https://www.netflix.com/watch/{id}");   // straight into the player (Netflix resumes the episode)
        }
        let text = st(c, "text");
        let mut t: String = [st(c, "title"), st(c, "label")].into_iter().find(|x| !x.trim().is_empty()).unwrap_or_else(|| text.split("  ").next().unwrap_or("").to_string())
            .chars().filter(|ch| !matches!(ch, '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}')).collect::<String>().trim().to_string();
        for p in ["watch ", "play ", "resume "] { if t.to_ascii_lowercase().starts_with(p) { t = t[p.len()..].trim().to_string(); } }
        // Hulu's art-only cards: the image's alt text "Cover art for Will Trent."
        if let Some(x) = t.strip_prefix("Cover art for ") { t = x.trim_end_matches('.').trim().to_string(); }
        t = t.trim_end_matches(',').trim().to_string();   // Peacock's tile art alt: "DIG,"
        let info = format!("{t} | {text}");
        if let Some(i) = t.match_indices(". ").map(|x| x.0).find(|&i| {   // "Elf. 10 of 20. Top Ten", "C.B. Strike. 2 of 20"
            let mut w = t[i + 2..].split(' ');
            w.next().is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit())) && w.next() == Some("of") && w.next().is_some_and(|x| x.starts_with(|c: char| c.is_ascii_digit()))
        }) { t.truncate(i); }
        if let Some(i) = t.find(". ").filter(|&i| i > 3) { t.truncate(i); }   // not "Dr. Seuss' The Grinch"   // HBO-style labels: "Supergirl. 1 of 3. 52 minutes remaining. Rated..."
        if let Some(i) = t.rfind(", Item ").or_else(|| t.rfind(", item ")) { t.truncate(i); }
        // Prime's card badges ride on the label ("Reacher TRENDING", "... AWARD WINNER")
        for tail in [" TOP 10", " NEW EPISODE", " NEW EPISODES", " NEW SEASON", " NEW MOVIE", " TRENDING", " AWARD WINNER", " LEAVING SOON", " NEW SERIES", " SEASON PREMIERE", " RECENTLY ADDED",
            " MOST LIKED", " MOST REWATCHED", " MOST WATCHED", " DEAL", " NEW"] { if let Some(x) = t.strip_suffix(tail) { t = x.trim().to_string(); } }
        // "Gilmore Girls TOP COMEDY"
        if let Some((x, g)) = t.rsplit_once(" TOP ") { if ["COMEDY", "DRAMA", "ACTION", "HORROR", "ROMANCE", "SUSPENSE", "ADVENTURE", "ANIME", "FAMILY", "KIDS", "SCI-FI", "DOCUMENTARY"].contains(&g) { t = x.trim().to_string(); } }
        // Max: "The Pacific, Episode 3" (its sub says S1 E3): the show is the title
        if let Some(i) = t.rfind(", Episode ").filter(|&i| { let n = &t[i + 10..]; !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) }) { t.truncate(i); }
        let mut sub = String::new();
        if let Some(i) = find_se(&t) {
            let head = t[..i].trim_end_matches([' ', ',', ':', '-', '–']).trim().to_string();
            if !head.is_empty() { sub = t[i..].trim().to_string(); t = head; }
        }
        if sub.is_empty() {
            let rest = if !t.is_empty() && text.to_ascii_lowercase().starts_with(&t.to_ascii_lowercase()) { format!(" {}", &text[t.len()..]) } else { text.clone() };
            if let Some(i) = find_se(&rest) { sub = rest[i..].split('|').next().unwrap_or("").chars().take(60).collect::<String>().trim().to_string(); }
        }
        if let Some(l) = left(&info) { if !sub.contains("left") { sub = if sub.is_empty() { l } else { format!("{sub} · {l}") }; } }
        let tl = t.to_lowercase();
        if t.is_empty() || t.chars().count() > 120 || ["play", "resume", "more info", "see all", "view all"].contains(&tl.as_str())
            || tl.trim_end_matches('%').bytes().all(|b| b.is_ascii_digit()) { continue; }
        let image = Some(st(c, "image")).filter(|i| i.starts_with("https://")).unwrap_or_default();
        if let Some(o) = out.iter_mut().find(|o| o.title.to_lowercase() == tl) {
            // one card, two links (Hulu: episode + series): keep the one that plays
            if url.contains("/watch") && !o.url.contains("/watch") { o.url = url; }
            if o.image.is_empty() { o.image = image; }
            continue;
        }
        let progress = c["progress"].as_f64().map(|p| p.clamp(0.0, 1.0)).filter(|p| *p > 0.01 && *p < 0.97);
        out.push(Card { title: t, sub: sub.chars().take(80).collect(), url, image, progress });
    }
    out
}

/// Did the reader see on the page itself that the user's own profile is in?
pub fn proven(ev: &Value) -> Option<bool> { (ev["proven"] == true && ev["state"] == "ok").then_some(true) }

/// One service's sync result (the web app's "svc" event) folded into the state. A failed read keeps the last good list;
/// an empty Continue row where one was read before is far likelier a row that did not render than a finished list, so
/// it keeps the old one too. Items keep their time unless new or moved; the first ever read orders by the service's
/// own rank, behind anything from today.
pub fn merge(prev: &State, ev: &Value, now: i64) -> State {
    let mut next = prev.clone();
    let id = st(ev, "service");
    let Some(sp) = spec(&id) else { return next };
    // another profile than at the last read (or the first name ever): what was read before was somebody else's, or nobody's for sure
    let was = prev.services.get(&id).map(|s| s.who.clone()).unwrap_or_default();
    let who = Some(st(ev, "who")).filter(|w| !w.is_empty()).unwrap_or_else(|| was.clone());
    if !who.eq_ignore_ascii_case(&was) {
        next.items.retain(|i| i.service != id); next.hist.retain(|h| h.service != id); next.rows.remove(&id); next.hist_t.remove(&id);
    }
    let prev = &next.clone();
    if ev.get("hist").is_some() { return merge_hist(next, &id, ev, now); }
    let (state, at) = (st(ev, "state"), st(ev, "at"));
    let have: Vec<String> = ev["have"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect();
    // Max serves its signed-in pages from www.hbomax.com as well, the host of its marketing page: there only a row that is the
    // viewer's own (Continue, My List, Watch It Again, Because...) proves the session
    let own = state == "ok" && at.split('/').next().is_some_and(|h| sp.domains.iter().any(|d| h == *d || h.ends_with(&format!(".{d}"))))
        && ev["rows"].as_array().into_iter().flatten().any(|r| r["cw"].as_bool() == Some(true) || matches!(row_kind(&st(r, "title")), RowKind::Again | RowKind::List | RowKind::Because(..)));
    // the PC reads no cookie names: its reader sends only what the page itself proved (desktop/src/svcsync.rs)
    let signed = proven(ev).or_else(|| signed(sp, &state, &at, &have)).or((own && sp.cookies.is_empty() && sp.ls.is_empty()).then_some(true));
    let mut rows: Vec<(String, Vec<Card>, bool)> = ev["rows"].as_array().into_iter().flatten()
        .map(|r| (st(r, "title"), clean(&id, r["cards"].as_array().map_or(&[][..], |v| v))
            , r["cw"].as_bool().unwrap_or(false))).filter(|r| !r.1.is_empty()).collect();
    // Hulu's web home has no Keep Watching row: its "My Stuff" row is it (most recent first, each card a /watch/ link that
    // resumes the show where the profile left it); the web pages carry no progress bars
    if id == "hulu" && !rows.iter().any(|r| r.2) { if let Some(r) = rows.iter_mut().find(|r| r.0 == "My Stuff" && r.1.iter().any(|c| c.url.contains("/watch/"))) { r.2 = true; } }
    let cw: Vec<Card> = rows.iter().find(|r| r.2).map(|r| r.1.clone()).unwrap_or_default();
    let had = prev.items.iter().any(|i| i.service == id);
    // a proven reading without the row: the second in a row empties it (one may only not have drawn it)
    let empty = proven(ev) == Some(true) && state == "ok" && cw.is_empty();
    let again = empty && prev.services.get(&id).is_some_and(|s| s.state == "empty");
    let keep_old = state != "ok" || signed == Some(false) && !had || (cw.is_empty() && had && signed != Some(false) && !again);
    next.services.insert(id.clone(), Svc { t: now, state: if empty { "empty".into() } else { state.clone() }, signed: signed.or(prev.services.get(&id).and_then(|s| s.signed)), n: cw.len(), who });
    if signed == Some(false) { next.items.retain(|i| i.service != id); next.rows.remove(&id); return next; }
    let fresh: Vec<(String, Vec<Card>)> = rows.iter().filter(|r| !r.2).map(|r| (r.0.clone(), r.1.clone())).collect();
    let stored = prev.rows.get(&id).cloned().unwrap_or_default();
    let rec = |r: &(String, Vec<Card>)| rec_rank(&r.0).is_some();
    if keep_old {
        // the Continue row is kept, the recommendations are still this reading's (a proven one's): the other rows stay
        if state == "ok" && signed == Some(true) && fresh.iter().any(rec) {
            next.rows.insert(id, fresh.into_iter().filter(rec).chain(stored.into_iter().filter(|r| !rec(r))).collect());
        }
        return next;
    }
    let old: HashMap<String, &Cw> = prev.items.iter().filter(|i| i.service == id).map(|i| (i.card.title.to_lowercase(), i)).collect();
    // the PC reads a page as it is drawn: the first cards of a row, often their titles alone. Such a reading adds to what is
    // stored and never takes away: not the titles further along the row, nor an episode, a place or a direct link it did not see.
    // ponytail: a title finished elsewhere stays, sinking, until a reading of the whole row (the box's) or two empty ones
    let part = ev["part"] == true;
    let seen: HashSet<String> = cw.iter().map(|c| c.title.to_lowercase()).collect();
    let n = cw.len();
    next.items.retain(|i| i.service != id || part && !seen.contains(&i.card.title.to_lowercase()));
    for (k, i) in next.items.iter_mut().filter(|i| i.service == id).enumerate() { i.rank = n + k; }
    if let Some(s) = next.services.get_mut(&id) { s.n = next.items.iter().filter(|i| i.service == id).count() + n; }
    for (rank, mut c) in cw.into_iter().enumerate() {
        let o = old.get(&c.title.to_lowercase());
        if let Some(o) = o.filter(|_| part) {
            if c.sub.is_empty() { c = o.card.clone(); }
            else if c.sub == o.card.sub { c.progress = c.progress.or(o.card.progress); }
            if c.image.is_empty() { c.image = o.card.image.clone(); }
        }
        let moved = o.is_none_or(|o| o.card.sub != c.sub || c.progress.is_some_and(|p| (o.card.progress.unwrap_or(0.0) - p).abs() > 0.01));
        let ts = if !had { now - 86400 - rank as i64 * 3600 } else if moved { now - rank as i64 } else { o.map_or(now, |o| o.ts) };
        next.items.push(Cw { service: id.clone(), card: c, rank, ts });
    }
    // a kind of row this reading has none of keeps the stored ones: recommendations, the viewer's list, watch it again
    let kind = |r: &(String, Vec<Card>)| if rec(r) { 1 } else { match row_kind(&r.0) { RowKind::List => 2, RowKind::Again => 3, _ => 0 } };
    let have: HashSet<u8> = fresh.iter().map(kind).collect();
    let mut fresh = fresh;
    // a shorter list is likelier a narrower view of it (the PC sees 5 of Hulu's) than one emptied: the stored one stays
    // as it was, and what it has not got joins its end
    for r in fresh.iter_mut().filter(|r| kind(r) == 2) {
        let Some(old) = stored.iter().find(|o| kind(o) == 2 && o.1.len() > r.1.len()) else { continue };
        let more: Vec<Card> = r.1.drain(..).filter(|c| !old.1.iter().any(|o| o.title.eq_ignore_ascii_case(&c.title))).collect();
        *r = old.clone();
        r.1.extend(more);
    }
    // the same row, further along than was drawn: what is new first, the stored cards after it
    for r in fresh.iter_mut().filter(|r| part && kind(r) == 1) {
        let Some(old) = stored.iter().find(|o| o.0 == r.0) else { continue };
        let more: Vec<Card> = old.1.iter().filter(|o| !r.1.iter().any(|c| c.title.eq_ignore_ascii_case(&o.title))).take(old.1.len().saturating_sub(r.1.len())).cloned().collect();
        r.1.extend(more);
    }
    let kept: Vec<_> = stored.into_iter().filter(|r| if kind(r) == 0 { part } else { !have.contains(&kind(r)) }).collect();
    next.rows.insert(id, fresh.into_iter().chain(kept).collect());
    next
}

/// "12/5/26", "2026-12-05", "Dec 5, 2026", "5 December 2026" anywhere in `s` as unix seconds (UTC noon); US month-first for slashes.
pub fn parse_date(s: &str) -> Option<i64> {
    const M: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let l = s.to_ascii_lowercase();
    let w: Vec<&str> = l.split(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '-').filter(|x| !x.is_empty()).collect();
    let num = |x: &str| x.parse::<i64>().ok();
    let month = |x: &str| M.iter().position(|m| x.starts_with(m)).filter(|_| x.len() >= 3 && x.bytes().all(|b| b.is_ascii_alphabetic())).map(|i| i as i64 + 1);
    let mut ymd = None;
    for (i, x) in w.iter().enumerate() {
        if let Some(p) = x.split('/').collect::<Vec<_>>().get(0..3).filter(|p| p.iter().all(|d| num(d).is_some())) {
            let y = num(p[2]).unwrap(); ymd = Some((if y < 100 { 2000 + y } else { y }, num(p[0]).unwrap(), num(p[1]).unwrap())); break;
        }
        if let Some(p) = x.split('-').collect::<Vec<_>>().get(0..3).filter(|p| p.len() == 3 && p[0].len() == 4 && p.iter().all(|d| num(d).is_some())) {
            ymd = Some((num(p[0]).unwrap(), num(p[1]).unwrap(), num(p[2]).unwrap())); break;
        }
        if let (Some(m), Some(d), Some(y)) = (month(x), w.get(i + 1).and_then(|d| num(d)), w.get(i + 2).and_then(|y| num(y))) { ymd = Some((y, m, d)); break; }
        if let (Some(d), Some(m), Some(y)) = (num(x), w.get(i + 1).and_then(|m| month(m)), w.get(i + 2).and_then(|y| num(y))) { ymd = Some((y, m, d)); break; }
    }
    let (y, m, d) = ymd.filter(|(y, m, d)| (2000..2100).contains(y) && (1..=12).contains(m) && (1..=31).contains(d))?;
    // days from civil (Howard Hinnant)
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2 / 400; let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1; let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + 43200)
}

/// A history page's raw entries ({title, text, url, date}) -> one Hist per title (the series, not each episode; newest time kept).
/// Netflix writes `Show: Season 2: "Episode"` / `Show: Limited Series: "Episode"` / a bare movie title; the others go through `clean`.
/// A row with no readable date has ts 0 (merge_hist dates it the day it first appears).
pub fn hist_parse(service: &str, raw: &[Value], now: i64) -> Vec<Hist> {
    let mut out: Vec<Hist> = vec![];
    for r in raw {
        let url = st(r, "url");
        if !data::service_for(&url).is_some_and(|s| s.id == service) { continue; }
        let ts = parse_date(&st(r, "date")).or_else(|| parse_date(&st(r, "text"))).unwrap_or(0).min(now);
        let title = if service == "netflix" {
            let t = st(r, "title");
            let t = t.split(": ").enumerate().find(|(i, p)| *i > 0 && (p.starts_with("Season ") || p.starts_with("Limited Series") || p.starts_with("Part ") || p.starts_with("Volume ") || p.starts_with("Chapter ") || p.starts_with("Collection") || p.starts_with("Book ")))
                .map_or(t.clone(), |(i, _)| t.split(": ").take(i).collect::<Vec<_>>().join(": "));
            t.trim().trim_matches('"').to_string()
        } else { clean(service, std::slice::from_ref(r)).into_iter().next().map(|c| c.title).unwrap_or_default() };
        if title.is_empty() || title.chars().count() > 120 { continue; }
        hist_put(&mut out, Hist { service: service.into(), title, ts, url });
    }
    out
}

fn hist_put(v: &mut Vec<Hist>, h: Hist) {
    let k = h.title.to_lowercase();
    match v.iter_mut().find(|o| o.service == h.service && o.title.to_lowercase() == k) { Some(o) => if h.ts > o.ts { *o = h }, None => v.push(h) }
}

/// A history read folded into the state: new titles join, known ones keep the newest time. A failed or signed-out read changes nothing.
fn merge_hist(mut next: State, id: &str, ev: &Value, now: i64) -> State {
    next.hist_t.insert(id.into(), now);   // any finished try, failed ones too: the next waits HIST_GAP
    if st(ev, "state") != "ok" { return next; }
    let got = hist_parse(id, ev["hist"].as_array().map_or(&[][..], |v| v), now);
    if got.is_empty() { return next; }
    for mut h in got {
        if h.ts == 0 && !next.hist.iter().any(|o| o.service == h.service && o.title.eq_ignore_ascii_case(&h.title)) { h.ts = now; }
        if h.ts > 0 { hist_put(&mut next.hist, h); }
    }
    next.hist.sort_by_key(|h| std::cmp::Reverse(h.ts));
    next.hist.truncate(HIST_CAP);
    next
}

/// Continue Watching from the services, newest first, as Home items: the catalog's own copy of the title where it has
/// one (art, kind, anime), with the service's exact watch link first; else a card of its own.
pub fn cw_items(state: &State, known: &dyn Fn(&str) -> Option<Item>) -> Vec<Item> {
    let mut v: Vec<&Cw> = state.items.iter().filter(|i| state.mine(&i.service)).collect();
    v.sort_by_key(|i| (std::cmp::Reverse(i.ts), i.rank));
    v.into_iter().filter_map(|c| {
        let s = data::service(&c.service)?;
        // a series card is not the film of the same name
        let series = find_se(&c.card.sub).is_some() || ["/series/", "/shows/"].iter().any(|p| c.card.url.contains(p));
        let mut it = known(&c.card.title).filter(|k| !(series && k.kind == "movie")).unwrap_or_else(|| Item {
            title: c.card.title.clone(), poster: c.card.image.clone(), backdrop: c.card.image.clone(),
            kind: if find_se(&c.card.sub).is_some() || ["/series", "/show", "/tv/"].iter().any(|p| c.card.url.contains(p)) { "show".into() } else { "movie".into() },
            ..Default::default() });
        if it.poster.is_empty() { it.poster = c.card.image.clone(); }
        it.links.retain(|l| data::service_for(&l.url).is_none_or(|x| x.id != s.id));
        it.links.insert(0, Link { url: c.card.url.clone(), paid: false, en: None, search: false });
        it.link = Some(c.card.url.clone()); it.search = false;
        it.sub = [s.name.to_string(), c.card.sub.clone()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
        it.progress = c.card.progress.unwrap_or(0.0) as f32;
        it.se = parse_se(&c.card.sub);
        it.ts = c.ts;
        it.reason = format!("svc:{}", s.id);
        Some(it)
    }).collect()
}

/// Every title a signed-in service showed on its home rows (and its Continue row), with the link that plays it there.
pub fn offers(state: &State) -> Vec<(String, Link)> {
    let ok = |id: &str| state.services.get(id).is_some_and(|s| s.signed == Some(true));
    let mut out = vec![];
    for (id, rows) in state.rows.iter().filter(|r| ok(r.0)) {
        for (_, cards) in rows { for c in cards.iter().filter(|c| !c.url.contains("/search")) { out.push((c.title.clone(), Link { url: c.url.clone(), paid: false, en: None, search: false })); } }
        let _ = id;
    }
    for i in state.items.iter().filter(|i| ok(&i.service)) { out.push((i.card.title.clone(), Link { url: i.card.url.clone(), paid: false, en: None, search: false })); }
    out
}

/// What a service's home row title says about its cards.
#[derive(Debug, PartialEq)]
pub enum RowKind { Again, List, Because(Why, String), More(String), Picks, Popular, Other }

pub fn row_kind(title: &str) -> RowKind {
    let t = title.trim().to_ascii_lowercase();
    let after = |p: &[&str]| p.iter().find_map(|p| t.find(p).map(|i| title.trim()[i + p.len()..].trim().trim_matches(|c: char| c == ':' || c == '"' || c == '\u{201c}' || c == '\u{201d}').trim().to_string())).filter(|x| !x.is_empty());
    if let Some(x) = after(&["because you watched ", "because you've watched ", "because you started "]) { return RowKind::Because(Why::Watching, x); }
    if let Some(x) = after(&["because you added ", "because you saved "]) { return RowKind::Because(Why::Listed, x); }
    if let Some(x) = after(&["because you liked ", "because you rated "]) { return RowKind::Because(Why::Liked, x); }
    if let Some(x) = after(&["more like ", "similar to ", "fans of "]) { return RowKind::More(x); }
    let plain = t.replace('\u{2019}', "'");
    let has = |w: &[&str]| w.iter().any(|w| plain.contains(w));
    if has(&["most rewatched"]) { RowKind::Popular }   // everybody's, not what this viewer saw
    else if has(&["watch it again", "rewatch", "watch again", "watched before"]) { RowKind::Again }
    else if has(&["my list", "watchlist", "my stuff", "my saved", "saved for later"]) { RowKind::List }
    else if has(&["top picks", "for you", "recommended", "we think you", "picked for", "next watch", "inspired by", "you might like", "you'll love", "made for", "your picks"]) { RowKind::Picks }
    else if has(&["trending", "top 10", "top 15", "popular", "most watched", "new & hot", "what's hot", "everyone's watching"]) { RowKind::Popular }
    else { RowKind::Other }
}

/// A home row that recommends titles: 0 = for this viewer, 1 = popular. None = anything else (navigation, live, sports,
/// channels, games, brands, collections, genre shelves, the viewer's own lists).
pub fn rec_rank(title: &str) -> Option<u8> {
    let t = title.to_ascii_lowercase();
    if t.split(|c: char| !c.is_ascii_alphabetic()).any(|w| matches!(w, "live" | "sport" | "sports" | "channel" | "channels" | "game" | "games" | "brand" | "brands" | "collection" | "collections")) { return None; }
    match row_kind(title) { RowKind::Picks | RowKind::Because(..) | RowKind::More(_) => Some(0), RowKind::Popular => Some(1), _ => None }
}

/// What the signed-in services tell us about the user's taste: (title, signal, time, service) plus (seed, card) title pairs.
/// Continue Watching = watching (a nearly full bar = finished); "Watch it again" = finished; the service's My List = listed;
/// "Because you watched X" = X watched and its cards related to X; personal and trending rows = weak priors, capped per service
/// so a service's dozens of rows cannot drown the user's own likes and history.
pub fn learn(state: &State) -> (Vec<(String, Why, i64, String)>, Vec<(String, String)>) {
    let (mut sig, mut rel) = (vec![], vec![]);
    for c in state.items.iter().filter(|c| state.mine(&c.service)) {
        sig.push((c.card.title.clone(), if c.card.progress.is_some_and(|p| p >= 0.92) { Why::Finished } else { Why::Watching }, c.ts, c.service.clone()));
    }
    // the watch history: every title the user played on a signed-in service, with the day it was last watched
    for h in state.hist.iter().filter(|h| state.mine(&h.service)) {
        sig.push((h.title.clone(), Why::Finished, h.ts, h.service.clone()));
    }
    let mut ids: Vec<&String> = state.rows.keys().filter(|id| state.mine(id)).collect();
    ids.sort();
    for id in ids {
        let t = state.services[id].t;
        let (mut picks, mut pop) = (0, 0);
        for (title, cards) in &state.rows[id] {
            for c in cards.iter().take(30) {
                let c = c.title.clone();
                match row_kind(title) {
                    RowKind::Again => sig.push((c, Why::Finished, t, id.clone())),
                    RowKind::List => sig.push((c, Why::Listed, t, id.clone())),
                    RowKind::Because(_, x) | RowKind::More(x) => rel.push((x, c)),
                    RowKind::Picks if picks < 25 => { picks += 1; sig.push((c, Why::Picked, t, id.clone())) }
                    RowKind::Popular if pop < 25 => { pop += 1; sig.push((c, Why::Popular, t, id.clone())) }
                    _ => {}
                }
            }
            if let RowKind::Because(w, x) = row_kind(title) { sig.push((x, w, t, id.clone())); }
        }
    }
    (sig, rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> Vec<Value> {
        vec![json!({"title": "\u{2066}Watch Supergirl. 1 of 3. 52 minutes remaining. Rated TV-14", "url": "https://play.hbomax.com/video/watch/x"}),
             json!({"title": "Smallville, Item 1 of many", "url": "https://www.hulu.com/series/s"}), json!({"title": "Smallville", "url": "https://www.hulu.com/watch/w"}),
             json!({"title": "Reacher TOP 10", "url": "https://www.primevideo.com/detail/r", "progress": 0.5}),
             json!({"title": "Workaholics", "text": "Workaholics S3 E18: Hungry Like the Wolf Dog 14m left", "url": "https://www.paramountplus.com/shows/w/"}),
             json!({"title": "Disenchantment", "url": "https://www.netflix.com/browse?jbv=80095697", "progress": 0.99}),
             json!({"title": "View all", "url": "https://www.netflix.com/y"}), json!({"title": "Evil", "url": "https://evil.example/watch/1"})]
    }

    #[test]
    fn clean_ports_svcsync() {
        // each card checked against its own service's hosts, as the web app sends them per service
        let by = |id: &str| clean(id, &raw());
        assert_eq!(by("max")[0].title, "Supergirl");
        assert_eq!(by("max")[0].sub, "52m left");
        let h = by("hulu");
        assert_eq!((h.len(), h[0].title.as_str(), h[0].url.as_str()), (1, "Smallville", "https://www.hulu.com/watch/w"), "two links, one card: the one that plays");
        assert_eq!((by("prime")[0].title.as_str(), by("prime")[0].progress), ("Reacher", Some(0.5)));
        assert!(by("paramount")[0].sub.starts_with("S3 E18"), "{:?}", by("paramount"));
        let n = by("netflix");
        assert_eq!(n.len(), 1, "View all is not a title");
        assert_eq!((n[0].url.as_str(), n[0].progress), ("https://www.netflix.com/watch/80095697", None), "jbv -> watch; a full bar is no bar");
        assert!(clean("netflix", &[json!({"title": "X", "url": "https://evil.example/netflix.com"})]).is_empty(), "off-host links never pass");
        assert_eq!(clean("peacock", &[json!({"title": "The Office: S3 E5 Diwali", "url": "https://www.peacocktv.com/watch/x"})])[0].title, "The Office");
        assert_eq!(clean("max", &[json!({"title": "The Pacific, Episode 3", "url": "https://www.hbomax.com/video/watch/x"})])[0].title, "The Pacific");
        assert_eq!(clean("peacock", &[json!({"title": "Dr. Seuss' The Grinch", "url": "https://www.peacocktv.com/watch/search?q=x"})])[0].title, "Dr. Seuss' The Grinch");
        assert_eq!(clean("peacock", &[json!({"title": "DIG,", "url": "https://www.peacocktv.com/watch/search?q=DIG"})])[0].title, "DIG");
        assert_eq!(clean("hulu", &[json!({"title": "Cover art for Will Trent.", "url": "https://www.hulu.com/series/x"})])[0].title, "Will Trent");
        let badge = |t: &str| clean("prime", &[json!({"title": t, "url": "https://www.primevideo.com/detail/X"})])[0].title.clone();
        assert_eq!((badge("Gilmore Girls TOP COMEDY"), badge("THE MYSTERIES OF LAURA TOP SUSPENSE"), badge("Good Will Hunting MOST LIKED"), badge("Top Gun")), ("Gilmore Girls".into(), "THE MYSTERIES OF LAURA".into(), "Good Will Hunting".into(), "Top Gun".into()));
        let max = |t: &str| clean("max", &[json!({"title": t, "url": "https://play.hbomax.com/show/X"})])[0].title.clone();
        assert_eq!((max("C.B. Strike. 2 of 20. New Episodes. Season Finale"), max("Elf. 10 of 20. Top Ten"), max("Dr. Seuss' The Grinch")), ("C.B. Strike".into(), "Elf".into(), "Dr. Seuss' The Grinch".into()));
        assert_eq!((badge("Reacher TRENDING"), badge("The Lord of the Rings: The Fellowship of the Ring AWARD WINNER")), ("Reacher".into(), "The Lord of the Rings: The Fellowship of the Ring".into()));
    }

    fn ev(id: &str, state: &str, cw: &[(&str, f64)], have: &[&str]) -> Value {
        json!({"service": id, "state": state, "who": profile(id), "at": format!("{}/x", spec(id).unwrap().host), "have": have,
               "rows": [{"title": "Continue Watching", "cw": true, "cards": cw.iter().map(|(t, p)| json!({"title": t, "url": format!("{}watch/{}", spec(id).unwrap().home, t.len()), "progress": p})).collect::<Vec<_>>()},
                        {"title": "Trending", "cw": false, "cards": [{"title": "Dune", "url": format!("{}title/1", spec(id).unwrap().home)}]}]})
    }

    #[test]
    fn merge_keeps_times_and_last_good_lists() {
        let a = merge(&State::default(), &ev("netflix", "ok", &[("Lost", 0.4), ("Chuck", 0.2)], &["NetflixId"]), 100_000);
        assert_eq!(a.items.iter().map(|i| i.ts).collect::<Vec<_>>(), [100_000 - 86400, 100_000 - 86400 - 3600], "first read: service order, behind today");
        assert_eq!(a.signed(), ["netflix"]);
        let b = merge(&a, &ev("netflix", "ok", &[("Chuck", 0.5), ("Lost", 0.4)], &["NetflixId"]), 200_000);
        assert_eq!(b.items[0].ts, 200_000, "moved: now");
        assert_eq!(b.items[1].ts, a.items[0].ts, "unchanged: keeps its time");
        assert_eq!(merge(&b, &ev("netflix", "timeout", &[], &[]), 300_000).items, b.items, "failed read keeps the list");
        assert_eq!(merge(&b, &ev("netflix", "ok", &[], &["NetflixId"]), 300_000).items, b.items, "empty read keeps it too");
        let out = merge(&b, &ev("netflix", "ok", &[("Chuck", 0.5)], &[]), 300_000);
        assert!(out.items.is_empty() && out.signed().is_empty(), "the marker went: signed out, its items go");
        // offers: titles from the rows and the continue row, only for signed-in services
        let o = offers(&b);
        assert!(o.iter().any(|(t, l)| t == "Dune" && l.url.starts_with("https://www.netflix.com/")));
        assert!(offers(&out).is_empty());
        // the file round-trips
        assert_eq!(State::from_json(&b.to_json()), b);
    }

    #[test]
    fn history_parse_merge_learn() {
        assert_eq!(parse_date("12/5/26"), Some(1796472000));
        assert_eq!(parse_date("x Dec 5, 2026 y"), parse_date("2026-12-05"));
        assert_eq!(parse_date("5 December 2026"), parse_date("12/5/2026"));
        assert_eq!(parse_date("Yesterday"), None);
        let n = |t: &str, d: &str| json!({"title": t, "date": d, "text": format!("{d} {t}"), "url": "https://www.netflix.com/title/80057281"});
        let raw = vec![n("Reacher: Season 2: \"Pilot\"", "12/5/26"), n("Reacher: Season 1: \"Welcome\"", "11/1/26"), n("Dune", "10/2/26"),
                       n("Dark Matter: Limited Series: \"x\"", ""), json!({"title": "Evil", "url": "https://evil.example/title/1", "date": "12/5/26"})];
        let h = hist_parse("netflix", &raw, 1796600000);
        let t: Vec<&str> = h.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(t, ["Reacher", "Dune", "Dark Matter"], "episodes fold into the series; off-host rows never pass");
        assert_eq!(h[0].ts, parse_date("12/5/26").unwrap(), "newest watch kept");
        assert_eq!(h[2].ts, 0, "no date: dated when it first joins");
        let prime = hist_parse("prime", &[json!({"title": "Reacher S2 E1", "date": "December 5, 2026", "url": "https://www.primevideo.com/detail/x"})], 1796600000);
        assert_eq!(prime[0].title, "Reacher");
        let ev = json!({"service": "netflix", "state": "ok", "hist": raw});
        let s0 = merge(&merge(&State::default(), &ev_home(), 1796599999), &ev, 1796600000);   // the home page names the profile first
        assert_eq!(s0.hist.len(), 3);
        assert!(s0.hist_t.contains_key("netflix"));
        let f = merge(&s0, &json!({"service": "netflix", "state": "empty", "hist": []}), 1796700000);
        assert_eq!((&f.hist, f.hist_t["netflix"]), (&s0.hist, 1796700000), "a failed read keeps the history, and its try is timed");
        assert_eq!(merge(&s0, &ev, 1796700000).hist, s0.hist, "re-reading adds nothing");
        assert_eq!(State::from_json(&s0.to_json()), s0);
        let s1 = merge(&s0, &ev_home(), 1796600001);
        let (sig, _) = learn(&s1);
        assert!(sig.iter().any(|x| x.0 == "Reacher" && x.1 == Why::Finished && x.3 == "netflix"));
        // jobs: first read = full import after the home page; once read, nothing for a day
        let j = jobs(&s1, 1796600002, &HashSet::new());
        let hj: Vec<&Value> = j["jobs"].as_array().unwrap().iter().filter(|x| x["hist"] == true).collect();
        assert_eq!(hj.len(), 0, "netflix history was just read");
        let mut s2 = s1.clone(); s2.hist_t.clear(); s2.hist.clear();
        let j2 = jobs(&s2, 1796600002, &HashSet::new());
        let hj2: Vec<&Value> = j2["jobs"].as_array().unwrap().iter().filter(|x| x["hist"] == true).collect();
        assert_eq!((hj2.len(), hj2[0]["ticks"].as_i64()), (1, Some(400)));
        // a first read that failed (Prime's history page asks for the password again) waits a day too, then tries in full again
        let s3 = merge(&s2, &json!({"service": "netflix", "state": "signedout", "hist": []}), 1796600003);
        let hist_jobs = |s: &State, t| jobs(s, t, &HashSet::new())["jobs"].as_array().unwrap().iter().filter(|x| x["hist"] == true).map(|x| x["ticks"].as_i64()).collect::<Vec<_>>();
        assert_eq!((hist_jobs(&s3, 1796600100), hist_jobs(&s3, 1796600003 + HIST_GAP)), (vec![], vec![Some(400)]));
        assert_eq!(s3.services["netflix"].signed, Some(true), "a history page's sign-in wall is not the service signing out");
    }

    fn ev_home() -> Value { ev("netflix", "ok", &[("Lost", 0.4)], &["NetflixId"]) }

    #[test]
    fn sessions_from_markers_or_the_page() {
        let n = spec("netflix").unwrap();
        assert_eq!(signed(n, "ok", "www.netflix.com/browse", &["NetflixId".into()]), Some(true));
        assert_eq!(signed(n, "ok", "www.netflix.com/", &[]), Some(false), "a landing page with rows but no session");
        assert_eq!(signed(n, "signedout", "www.netflix.com/login", &["NetflixId".into()]), Some(false));
        assert_eq!(signed(n, "gate", "www.netflix.com/browse", &["NetflixId".into()]), Some(true), "a profile gate still has the session");
        let d = spec("disney").unwrap();
        assert_eq!(signed(d, "timeout", "www.disneyplus.com/home", &["ls:DTCI-DISNEYPLUS.WEB-PROD.token".into()]), Some(true));
        let m = spec("max").unwrap();
        assert_eq!(signed(m, "ok", "play.hbomax.com/", &[]), Some(true));
        assert_eq!(signed(m, "ok", "www.hbomax.com/", &[]), None, "the marketing page is not the app");
        assert_eq!(signed(m, "timeout", "play.hbomax.com/", &[]), None);
    }

    #[test]
    fn max_on_its_public_host_is_signed_in_when_it_shows_own_rows() {
        let e = |row: &str| json!({"service": "max", "state": "ok", "at": "www.hbomax.com/", "have": [], "rows": [{"title": row, "cards": [{"title": "Veep", "url": "https://play.hbomax.com/show/veep"}]}]});
        assert_eq!(merge(&State::default(), &e("Watch It Again"), 100_000).signed(), ["max"]);
        assert!(merge(&State::default(), &e("Popular Movies"), 100_000).signed().is_empty(), "the marketing page has rows too");
    }

    #[test]
    fn play_requests_and_episode_words() {
        assert_eq!((parse_se("S3 E18 · 12m left"), parse_se("Season 1 Episode 2"), parse_se("52m left")), (Some((3, 18)), Some((1, 2)), None));
        let it = Item { title: "Reacher".into(), kind: "show".into(), reason: "svc:prime".into(), ..Default::default() };
        let r = play_req("prime", &it, Some((2, 4)), true, false);
        assert_eq!((r["svc"].as_str(), r["profile"].as_str(), r["site"].as_str(), r["season"].as_i64(), r["cw"].as_bool(), r["last"].as_bool()),
                   (Some("prime"), Some("Alex"), Some("Prime Video"), Some(2), Some(true), Some(true)));
        assert_eq!(play_req("hulu", &it, None, false, false)["profile"], "Movie Room");
        assert_eq!(url_key("hulu", "Family Guy!", "", Some((1, 2))), "hulu|family guy|1|2");
        assert_ne!(url_key("hulu", "The Addams Family", "1991", None), url_key("hulu", "The Addams Family", "2019", None));
        let db = std::env::temp_dir().join(format!("svcurl-{}.db", std::process::id()));
        store::open(&db).unwrap();
        let k = url_key("hulu", "Family Guy", "1999", Some((1, 2)));
        url_put(&db, &k, "https://evil.example/watch/1");
        assert_eq!(url_get(&db, &k), None, "off-host addresses are never kept");
        url_put(&db, &k, "https://www.hulu.com/watch/abc");
        assert_eq!(url_get(&db, &k).as_deref(), Some("https://www.hulu.com/watch/abc"));
        url_put(&db, &k, "");
        assert_eq!(url_get(&db, &k), None, "an empty address forgets a stale one");
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn learn_reads_row_titles() {
        assert_eq!(row_kind("Because you watched Lost"), RowKind::Because(Why::Watching, "Lost".into()));
        assert_eq!(row_kind("More Like \u{201c}Dune\u{201d}"), RowKind::More("Dune".into()));
        // lowercasing that changes byte length (İ) must not panic the slice
        assert_eq!(row_kind("İİİ Because you watched İstanbul"), RowKind::Because(Why::Watching, "İstanbul".into()));
        assert_eq!((row_kind("Top Picks for Alex"), row_kind("Watch It Again"), row_kind("My List"), row_kind("Top 10 Shows Today"), row_kind("Comedies")),
                   (RowKind::Picks, RowKind::Again, RowKind::List, RowKind::Popular, RowKind::Other));
        let card = |t: &str| Card { title: t.into(), ..Default::default() };
        let mut s = merge(&State::default(), &ev("netflix", "ok", &[("Lost", 0.95), ("Chuck", 0.2)], &["NetflixId"]), 100_000);
        s.rows.insert("netflix".into(), vec![("Because you watched Lost".into(), vec![card("Fringe")]), ("Top Picks for Alex".into(), vec![card("Dune")]),
            ("Trending Now".into(), vec![card("Heat")]), ("Watch It Again".into(), vec![card("Alien")])]);
        let (sig, rel) = learn(&s);
        let has = |t: &str, w: Why| sig.iter().any(|x| x.0 == t && x.1 == w);
        assert!(has("Lost", Why::Finished) && has("Chuck", Why::Watching) && has("Lost", Why::Watching) && has("Dune", Why::Picked) && has("Heat", Why::Popular) && has("Alien", Why::Finished));
        assert_eq!(rel, [("Lost".to_string(), "Fringe".to_string())]);
        assert!(learn(&State { services: Default::default(), ..s }).0.is_empty(), "unsigned services teach nothing");
    }

    /// Shared accounts: only what a page showed under the user's own profile counts, and a change of profile drops what was read before.
    #[test]
    fn only_the_users_own_profile_counts() {
        let with = |who: &str, t: &str| { let mut e = ev("max", "ok", &[(t, 0.3)], &[]); e["who"] = who.into(); e };
        let titles = |s: &State| cw_items(s, &|_| None).into_iter().map(|i| i.title).collect::<Vec<_>>();
        let other = merge(&State::default(), &with("Someone", "Shark Week"), 100_000);
        assert!(!other.mine("max") && titles(&other).is_empty() && learn(&other).0.is_empty());
        let none = merge(&State::default(), &with("", "Shark Week"), 100_000);
        assert!(!none.mine("max") && titles(&none).is_empty(), "no name on the page: not proven");
        let own = merge(&other, &with("alex", "The Pitt"), 200_000);
        assert!(own.mine("max") && titles(&own) == ["The Pitt"] && !own.items.iter().any(|i| i.card.title == "Shark Week"));
        assert_eq!(titles(&merge(&own, &with("", "Veep"), 300_000)), ["Veep"], "a page that did not say keeps the last proof");
        assert!(State::from_json(&own.to_json()).mine("max") && !State::from_json(&other.to_json()).mine("max"));
    }

    /// The titles are the ones seen on the real pages (2026-12-27).
    #[test]
    fn recommendation_rows_are_told_apart() {
        for t in ["TV for You", "Movies for You", "Because You Watched Family Guy", "Discover Your Next Watch", "Today's Top Picks for You", "Your Next Watch",
            "Because you watched The Hawk", "We Think You\u{2019}ll Love These", "Trending Shows for You", "Recommended For You", "Inspired By What You Watch", "Top Picks for Alex"] { assert_eq!(rec_rank(t), Some(0), "{t}"); }
        for t in ["Trending", "Top 15 Today", "Top 10 Movies in the U.S. Today", "Most Rewatched Shows", "Top 10 Shows Now", "Top 10 Movies Now"] { assert_eq!(rec_rank(t), Some(1), "{t}"); }
        for t in ["Continue Watching", "My List", "Watch It Again", "Games", "New on Netflix", "Only on Netflix", "Newly Added TV", "Happy Holidays", "BROWSE", "HELP", "NFL on CBS ", "UFC",
            "Now Featuring", "Jump Back In", "Featured on Showtime", "Popular Live TV", "Trending Sports", "Channels", "Discover Our Collections"] { assert_eq!(rec_rank(t), None, "{t}"); }
    }

    #[test]
    fn recommendations_are_stored_and_nothing_else_is_lost() {
        let u = "https://www.netflix.com/browse?jbv=";
        let row = |t: &str, cw: bool, c: &str| json!({"title": t, "cw": cw, "cards": [{"title": c, "url": format!("{u}{}", c.len())}]});
        let read = |rows: Vec<Value>| json!({"service": "netflix", "state": "ok", "at": "www.netflix.com/browse", "who": "Alex", "proven": true, "rows": rows});
        let titles = |s: &State| s.rows["netflix"].iter().map(|r| format!("{}={}", r.0, r.1[0].title)).collect::<Vec<_>>();
        let a = merge(&State::default(), &read(vec![row("Continue Watching", true, "Lost"), row("My List", false, "Heroes"), row("Top Picks for Alex", false, "Dune")]), 100_000);
        // no Continue row this time: it is kept, the new recommendations are stored, the list stays
        let b = merge(&a, &read(vec![row("Top Picks for Alex", false, "Alien")]), 200_000);
        assert_eq!((&b.items, titles(&b)), (&a.items, vec!["Top Picks for Alex=Alien".into(), "My List=Heroes".into()]));
        // a reading with no recommendation row keeps the good ones, and the list it did not show
        let c = merge(&b, &read(vec![row("Continue Watching", true, "Lost")]), 300_000);
        assert_eq!(titles(&c), ["Top Picks for Alex=Alien", "My List=Heroes"]);
        assert_eq!(c.items, a.items);
        // a narrower view of the list does not shorten it
        let mut long = c.clone(); long.rows.get_mut("netflix").unwrap()[1].1.push(Card { title: "Chuck".into(), ..Default::default() });
        let d = merge(&long, &read(vec![row("Continue Watching", true, "Lost"), row("My List", false, "Bones")]), 350_000);
        let list: Vec<&str> = d.rows["netflix"].iter().find(|r| r.0 == "My List").unwrap().1.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(list, ["Heroes", "Chuck", "Bones"]);
        // another service's rows are not touched
        let mut two = c.clone(); two.rows.insert("prime".into(), vec![("Trending".into(), vec![])]);
        assert_eq!(merge(&two, &read(vec![row("Trending", false, "Heat")]), 400_000).rows["prime"], two.rows["prime"]);
    }

    #[test]
    fn a_partly_drawn_page_adds_and_never_takes_away() {
        let card = |t: &str, text: &str, p: Option<f64>| json!({"title": t, "url": format!("https://www.hulu.com/watch/{}", t.to_lowercase()), "text": text, "progress": p});
        let ev = |part: bool, cw: Vec<Value>, rec: &[&str]| json!({"service": "hulu", "state": "ok", "at": "www.hulu.com/hub/home", "who": "Movie Room", "proven": true, "part": part,
            "rows": [{"title": "Continue Watching", "cw": true, "cards": cw}, {"title": "TV for You", "cw": false, "cards": rec.iter().map(|t| card(t, "", None)).collect::<Vec<_>>()}]});
        let full = merge(&State::default(), &ev(false, vec![card("A", "S1 E2", Some(0.5)), card("B", "S3 E4", Some(0.2)), card("C", "S1 E1", None)], &["r1", "r2", "r3", "r4"]), 1000);
        // B alone was drawn, by its title; then with its next episode
        let s = merge(&full, &ev(true, vec![card("B", "", None)], &["new", "r2"]), 2000);
        let got = |s: &State| { let mut v: Vec<_> = s.items.iter().map(|i| (i.rank, i.card.title.clone(), i.card.sub.clone(), i.card.progress)).collect(); v.sort_by_key(|x| x.0); v };
        assert_eq!(got(&s), [(0, "B".into(), "S3 E4".into(), Some(0.2)), (1, "A".into(), "S1 E2".into(), Some(0.5)), (2, "C".into(), "S1 E1".into(), None)]);
        assert_eq!(s.services["hulu"].n, 3);
        assert_eq!(s.rows["hulu"][0].1.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["new", "r2", "r1", "r3"]);
        let s = merge(&s, &ev(true, vec![card("B", "S3 E5", None)], &["new"]), 3000);
        assert_eq!(got(&s)[0], (0, "B".into(), "S3 E5".into(), None));
        assert_eq!(s.items.iter().max_by_key(|i| i.ts).unwrap().card.title, "B", "watched on: first in Continue Watching");
        // a whole reading still replaces
        assert_eq!(merge(&s, &ev(false, vec![card("B", "S3 E5", None)], &["new"]), 4000).items.len(), 1);
    }

    #[test]
    fn jobs_are_stalest_first_and_skip_signed_out() {
        let mut s = State::default();
        let now = 1_000_000;
        for sp in SPECS { s.services.insert(sp.id.into(), Svc { t: now - 60, signed: Some(true), ..Default::default() }); }
        s.services.get_mut("hulu").unwrap().t = now - GAP - 5;
        s.services.get_mut("max").unwrap().t = now - GAP - 50;
        s.services.insert("peacock".into(), Svc { t: now - GAP - 99, signed: Some(false), ..Default::default() });
        let ids = |v: Value| v["jobs"].as_array().unwrap().iter().filter(|j| j["hist"] != true).map(|j| j["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(ids(jobs(&s, now, &HashSet::new())), ["max", "hulu"], "peacock is signed out: not before OUT_GAP");
        assert_eq!(ids(jobs(&s, now, &["peacock".to_string()].into())), ["peacock", "max", "hulu"], "a sign-in page was used: first");
        let j = jobs(&s, now, &HashSet::new());
        assert_eq!((j["jobs"][0]["profile"].as_str(), j["jobs"][1]["profile"].as_str()), (Some("Alex"), Some("Movie Room")), "Hulu is Movie Room's, the rest Alex's");
    }

    #[test]
    fn continue_items_carry_service_and_link() {
        let s = merge(&State::default(), &ev("max", "ok", &[("The Pitt", 0.3)], &[]), 100_000);
        let known = |t: &str| (t == "The Pitt").then(|| Item { title: "The Pitt".into(), kind: "show".into(), poster: "https://img/p.jpg".into(),
            links: vec![Link { url: "https://play.hbomax.com/show/old".into(), paid: false, en: None, search: false }], ..Default::default() });
        let v = cw_items(&s, &known);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].links[0].url, "https://play.hbomax.com/watch/8", "the exact item first");
        assert_eq!(v[0].links.len(), 1, "the service's older link for the title goes");
        assert!(v[0].sub.starts_with("Max") && (v[0].progress - 0.3).abs() < 1e-6, "{}", v[0].sub);
        assert_eq!(v[0].poster, "https://img/p.jpg", "the catalog's art");
    }

    #[test]
    fn hulu_my_stuff_is_its_continue_row() {
        let row = |t: &str, u: &str| json!({"title": t, "cards": [{"title": "Shoresy", "url": u}]});
        let s = merge(&State::default(), &json!({"service": "hulu", "state": "ok", "at": "www.hulu.com/hub/home", "have": ["_hulu_uid"],
            "rows": [row("My Stuff", "https://www.hulu.com/watch/abc"), row("Trending", "https://www.hulu.com/series/x")]}), 100_000);
        assert_eq!((s.items.len(), s.items[0].card.url.as_str()), (1, "https://www.hulu.com/watch/abc"));
        assert!(!s.rows["hulu"].iter().any(|r| r.0 == "My Stuff"), "not a home row as well");
        let p = merge(&State::default(), &json!({"service": "peacock", "state": "ok", "at": "www.peacocktv.com/watch/home", "have": ["idsession"],
            "rows": [row("My Stuff", "https://www.peacocktv.com/watch/playback/vod/x")]}), 100_000);
        assert!(p.items.is_empty(), "only Hulu's");
    }
}
