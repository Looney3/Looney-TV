//! Twitch for the Live tab of the YouTube section.
//! - Who is live: Twitch's public GQL with the web client id (read-only, no user credentials), the old box's approach
//!   (ai/x96/hub/resources/lib/twitch.py): one `users(logins:)` query for the user's streamers, `streams` for top, and the
//!   top streams of the games the favourites are playing for "recommended".
//! - Ranking (`rank`): the user's own groups first (core, then circle and followed), then how much of them the user watches
//!   (YouTube watch affinity for the same creator, from youtube-model.json), then viewers.
//! - Sign-in: OAuth Device Code Grant with our own registered public client id (`LTV_TWITCH_CLIENT_ID` at build time).
//!   The token lives in a 0600 file in app-private storage: never in the DB, git, logs or the UI. Only followed channels are read.
//! - Ad-free playback (`hls`): a loopback HLS proxy that swaps Twitch's server-stitched ad segments for a short slate,
//!   handed to the box's ExoPlayer by intent.
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, fmt, path::{Path, PathBuf}, time::{Duration, SystemTime, UNIX_EPOCH}};

const GQL: &str = "https://gql.twitch.tv/gql";
/// Twitch's public web-player client id: used only for anonymous, read-only GQL (live state and playback tokens).
const WEB_CID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
/// Our own app's client id (dev.twitch.tv, client type Public). Not a secret; set when building:
/// `LTV_TWITCH_CLIENT_ID=... tools/deploy.sh`. Without it the sign-in panel says so and live data still works.
pub const CLIENT_ID: Option<&str> = option_env!("LTV_TWITCH_CLIENT_ID");
const SCOPES: &str = "user:read:follows";
/// The HLS player: the droidlogic build of the ExoPlayer 2.12.2 demo, a system app in /product/app/ExoPlayer on the box's
/// image (cleartext allowed, so it can read our loopback playlist). Its PlayerActivity only answers this custom VIEW action.
pub const PLAYER: &str = "com.droidlogic.exoplayer2.demo";
pub const PLAYER_ACTION: &str = "com.google.android.exoplayer.demo.action.VIEW";

pub fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

fn agent() -> ureq::Agent { ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build() }

/// Error text that never carries a URL, header or body (URLs can hold playback tokens).
fn short(e: ureq::Error) -> String {
    match e { ureq::Error::Status(c, _) => format!("http {c}"), ureq::Error::Transport(t) => format!("network ({})", t.kind()) }
}

pub fn valid_login(l: &str) -> bool { !l.is_empty() && l.len() <= 25 && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') }

#[derive(Clone, Debug, PartialEq)]
pub struct Fav { pub name: String, pub login: String, pub group: String }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stream {
    pub login: String,
    pub display: String,
    pub title: String,
    pub game: String,
    pub thumb: String,
    pub avatar: String,
    pub started_at: String,
    pub viewers: i64,
    pub fav: bool,
    pub followed: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct Live { pub mine: Vec<Stream>, pub recommended: Vec<Stream>, pub top: Vec<Stream> }

// ------------------------------------------------------------------ live data (public GQL)

const STREAM: &str = "id title viewersCount createdAt game{ displayName } previewImageURL(width:1280,height:720)";

fn gql(q: &Value) -> Result<Value, String> {
    let r = agent().post(GQL).set("Client-ID", WEB_CID).set("Content-Type", "application/json").set("User-Agent", "Mozilla/5.0")
        .send_string(&q.to_string()).map_err(short)?;
    let v: Value = serde_json::from_str(&r.into_string().map_err(|_| "read")?).map_err(|_| "json")?;
    // a bad query must not look like "nobody is live"
    if v["errors"].is_array() && v["data"].is_null() { return Err("gql error".into()); }
    Ok(v["data"].clone())
}

pub fn users_query(logins: &[String]) -> String {
    format!("{{ users(logins:{}) {{ login displayName profileImageURL(width:300) bannerImageURL stream{{ {STREAM} }} }} }}", json!(logins))
}

fn streams_query(game: Option<&str>) -> String {
    let inner = format!("edges{{ node{{ broadcaster{{ login displayName profileImageURL(width:300) bannerImageURL }} {STREAM} }} }}");
    match game {
        Some(g) => format!("{{ game(name:{}){{ streams(first:30) {{ {inner} }} }} }}", json!(g)),
        None => format!("{{ streams(first:30) {{ {inner} }} }}"),
    }
}

/// Twitch's grey "no preview yet" camera.
fn placeholder(u: &str) -> bool { u.is_empty() || u.contains("404_preview") || u.contains("ttv-static") || !u.contains("/previews-ttv/") }

fn card(u: &Value, s: &Value) -> Stream {
    let st = |v: &Value| v.as_str().unwrap_or("").to_string();
    let login = st(&u["login"]);
    let mut thumb = st(&s["previewImageURL"]);
    if placeholder(&thumb) {
        thumb = [st(&u["bannerImageURL"]), st(&u["profileImageURL"])].into_iter().find(|x| !x.is_empty())
            .unwrap_or_else(|| format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{login}-1280x720.jpg"));
    }
    Stream {
        display: Some(st(&u["displayName"])).filter(|d| !d.is_empty()).unwrap_or_else(|| login.clone()),
        title: st(&s["title"]).trim().to_string(), game: st(&s["game"]["displayName"]), avatar: st(&u["profileImageURL"]),
        started_at: st(&s["createdAt"]), viewers: s["viewersCount"].as_i64().unwrap_or(0), thumb, login, ..Default::default()
    }
}

/// `users(logins:)` result -> live streams only.
pub fn parse_users(data: &Value) -> Vec<Stream> {
    data["users"].as_array().into_iter().flatten().filter(|u| u["stream"].is_object()).map(|u| card(u, &u["stream"])).collect()
}

fn parse_streams(data: &Value) -> Vec<Stream> {
    let es = if data["game"].is_object() { &data["game"]["streams"] } else { &data["streams"] };
    es["edges"].as_array().into_iter().flatten().map(|e| &e["node"]).filter(|n| n["broadcaster"].is_object())
        .map(|n| card(&n["broadcaster"], n)).collect()
}

/// Lowercase alphanumerics (the old model's channel key).
pub fn ckey(s: &str) -> String { s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect() }

/// The user's streamers who are live, most-watched first: group tier (core, then circle/followed), then YouTube watch
/// affinity for the same creator, then viewers. Marks fav/followed and sets the card's reason.
pub fn rank(mut live: Vec<Stream>, favs: &[Fav], followed: &HashSet<String>, aff: &HashMap<String, f64>) -> Vec<Stream> {
    let group: HashMap<&str, &str> = favs.iter().map(|f| (f.login.as_str(), f.group.as_str())).collect();
    let tier = |s: &Stream| match group.get(s.login.as_str()) { Some(&"core") => 0, Some(_) => 1, None if followed.contains(&s.login) => 1, None => 2 };
    let watch = |s: &Stream| {
        let name = favs.iter().find(|f| f.login == s.login).map(|f| ckey(&f.name)).unwrap_or_default();
        [ckey(&s.login), ckey(&s.display), name].iter().filter(|k| !k.is_empty())
            .map(|k| aff.iter().filter(|(c, _)| c.starts_with(k.as_str())).map(|(_, a)| *a).fold(0.0, f64::max)).fold(0.0, f64::max)
    };
    let mut seen = HashSet::new();
    live.retain(|s| seen.insert(s.login.clone()));
    for s in &mut live {
        s.fav = group.contains_key(s.login.as_str());
        s.followed = followed.contains(&s.login);
        s.reason = (if s.fav { "Your favourite" } else if s.followed { "You follow" } else { "Live on Twitch" }).to_string();
    }
    let mut keyed: Vec<(i32, f64, Stream)> = live.into_iter().map(|s| (tier(&s), watch(&s), s)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(b.2.viewers.cmp(&a.2.viewers)));
    keyed.into_iter().map(|k| k.2).collect()
}

/// Network: which of these channels are live now.
pub fn live_of(logins: &[String]) -> Result<Vec<Stream>, String> {
    let mut live = vec![];
    for chunk in logins.chunks(100) { live.extend(parse_users(&gql(&json!({ "query": users_query(chunk) }))?)); }
    Ok(live)
}

/// The user's streamers from the store.
pub fn favs(db: &Path) -> Vec<Fav> {
    let Ok(db) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return vec![] };
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    crate::yt::keyed(&db, "twitch_favourites", &["name", "login", "group"]).into_iter()
        .map(|(_, f)| Fav { name: s(&f["name"]), login: s(&f["login"]).to_lowercase(), group: s(&f["group"]) })
        .filter(|f| valid_login(&f.login)).collect()
}

/// Network: who of favourites + followed is live (ranked), what their games' top streams are, and Twitch's top.
pub fn fetch(favs: &[Fav], followed: &HashSet<String>, aff: &HashMap<String, f64>) -> Result<Live, String> {
    let mut logins: Vec<String> = favs.iter().map(|f| f.login.clone()).collect();
    let mut f: Vec<_> = followed.iter().filter(|l| !logins.contains(l)).cloned().collect();
    f.sort();
    logins.extend(f);
    let live = live_of(&logins)?;
    let mine = rank(live, favs, followed, aff);
    // recommended: what the user's streamers are playing right now, minus them
    let mine_set: HashSet<&str> = logins.iter().map(|s| s.as_str()).collect();
    let mut games: Vec<&str> = vec![];
    let mut by_viewers: Vec<&Stream> = mine.iter().collect();
    by_viewers.sort_by(|a, b| b.viewers.cmp(&a.viewers));
    for s in by_viewers { if !s.game.is_empty() && !games.contains(&s.game.as_str()) { games.push(&s.game) } }
    let (mut recommended, mut seen) = (vec![], HashSet::new());
    for g in games.iter().take(4) {
        let Ok(d) = gql(&json!({ "query": streams_query(Some(g)) })) else { continue };
        for mut s in parse_streams(&d) {
            if mine_set.contains(s.login.as_str()) || !seen.insert(s.login.clone()) { continue; }
            s.reason = format!("Your streamers play {g}");
            recommended.push(s);
        }
    }
    recommended.sort_by(|a, b| b.viewers.cmp(&a.viewers));
    recommended.truncate(36);
    let top = gql(&json!({ "query": streams_query(None) })).map(|d| parse_streams(&d)).unwrap_or_default()
        .into_iter().map(|mut s| { s.reason = "Top on Twitch".into(); s }).collect();
    Ok(Live { mine, recommended, top })
}

// ------------------------------------------------------------------ sign-in: OAuth device code grant

#[derive(Clone, PartialEq)]
pub struct Token { pub access: String, pub refresh: String, pub expires_at: u64 }

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("Token(<redacted>)") }
}

#[derive(Debug, PartialEq)]
pub struct Device { pub device_code: String, pub user_code: String, pub uri: String, pub interval: u64, pub expires_in: u64 }

pub fn parse_device(v: &Value) -> Option<Device> {
    Some(Device {
        device_code: v["device_code"].as_str()?.into(), user_code: v["user_code"].as_str()?.into(),
        uri: v["verification_uri"].as_str().filter(|u| u.starts_with("https://")).unwrap_or("https://www.twitch.tv/activate").into(),
        interval: v["interval"].as_u64().unwrap_or(5).max(1), expires_in: v["expires_in"].as_u64().unwrap_or(1800),
    })
}

#[derive(Debug, PartialEq)]
pub enum Poll { Pending, SlowDown, Denied, Expired, Token(Token), Error(String) }

pub fn parse_token(v: &Value, now: u64) -> Option<Token> {
    Some(Token { access: v["access_token"].as_str()?.into(), refresh: v["refresh_token"].as_str().unwrap_or("").into(),
                 expires_at: now + v["expires_in"].as_u64().unwrap_or(3600) })
}

/// The token endpoint's answer while the user has not finished on the phone (Twitch answers 400 with a message).
pub fn parse_poll(status: u16, body: &str, now: u64) -> Poll {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if status == 200 { return parse_token(&v, now).map_or(Poll::Error("bad token reply".into()), Poll::Token); }
    let msg = v["message"].as_str().or(v["error"].as_str()).unwrap_or("").to_ascii_lowercase();
    if msg.contains("pending") { Poll::Pending }
    else if msg.contains("slow_down") || msg.contains("slow down") { Poll::SlowDown }
    else if msg.contains("denied") { Poll::Denied }
    else if msg.contains("invalid device code") || msg.contains("expired") { Poll::Expired }
    else { Poll::Error(format!("http {status}")) }
}

/// What the sign-in panel shows. Never holds a token or the device code.
#[derive(Clone, Debug, PartialEq)]
pub enum Flow {
    Idle,
    NoClientId,
    Starting,
    Waiting { user_code: String, uri: String, interval: u64, deadline: u64 },
    /// Authorised; login is "" until the account has been read.
    SignedIn(String),
    Failed(String),
}

impl Flow {
    pub fn waiting(d: &Device, now: u64) -> Flow {
        Flow::Waiting { user_code: d.user_code.clone(), uri: d.uri.clone(), interval: d.interval, deadline: now + d.expires_in }
    }

    /// One poll result in; the next state out, plus the token to store when the user approved.
    pub fn next(self, p: Poll, now: u64) -> (Flow, Option<Token>) {
        let Flow::Waiting { user_code, uri, interval, deadline } = self else { return (self, None) };
        let expired = || Flow::Failed("The code expired. Press OK for a new one.".into());
        match p {
            Poll::Token(t) => (Flow::SignedIn(String::new()), Some(t)),
            Poll::Denied => (Flow::Failed("Sign-in was declined on the phone.".into()), None),
            Poll::Expired => (expired(), None),
            _ if now >= deadline => (expired(), None),
            Poll::SlowDown => (Flow::Waiting { user_code, uri, interval: interval + 5, deadline }, None),
            // pending, or a network hiccup: keep waiting
            Poll::Pending | Poll::Error(_) => (Flow::Waiting { user_code, uri, interval, deadline }, None),
        }
    }

    pub fn interval(&self) -> u64 { if let Flow::Waiting { interval, .. } = self { *interval } else { 5 } }
}

pub fn request_device(cid: &str) -> Result<Device, String> {
    let r = agent().post("https://id.twitch.tv/oauth2/device").send_form(&[("client_id", cid), ("scopes", SCOPES)]).map_err(short)?;
    parse_device(&serde_json::from_str(&r.into_string().map_err(|_| "read")?).map_err(|_| "json")?).ok_or("bad device reply".into())
}

fn token_call(form: &[(&str, &str)]) -> (u16, String) {
    match agent().post("https://id.twitch.tv/oauth2/token").send_form(form) {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(c, r)) => (c, r.into_string().unwrap_or_default()),
        Err(_) => (0, String::new()),
    }
}

pub fn poll(cid: &str, device_code: &str) -> Poll {
    let (status, body) = token_call(&[("client_id", cid), ("scopes", SCOPES), ("device_code", device_code),
                                      ("grant_type", "urn:ietf:params:oauth:grant-type:device_code")]);
    if status == 0 { return Poll::Error("network".into()); }
    parse_poll(status, &body, now())
}

const TOKEN_FILE: &str = "twitch-token.json";

/// Write the token to `dir/twitch-token.json`, mode 0600, atomically. `dir` is app-private storage.
pub fn save_token(dir: &Path, t: &Token) -> std::io::Result<()> { save_token_as(dir, TOKEN_FILE, t) }

/// A new file only its owner can read (unix 0600; on Windows the per-user data folder's ACL already does that).
pub(crate) fn private_new() -> std::fs::OpenOptions {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; o.mode(0o600); }
    o
}

/// The same, under another name (ytacct.rs keeps the YouTube link this way).
pub fn save_token_as(dir: &Path, file: &str, t: &Token) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{file}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = private_new().open(&tmp)?;
    f.write_all(json!({ "access": t.access, "refresh": t.refresh, "expires_at": t.expires_at }).to_string().as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(file))
}

pub fn load_token(dir: &Path) -> Option<Token> { load_token_as(dir, TOKEN_FILE) }

pub fn load_token_as(dir: &Path, file: &str) -> Option<Token> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(file)).ok()?).ok()?;
    Some(Token { access: v["access"].as_str()?.into(), refresh: v["refresh"].as_str().unwrap_or("").into(), expires_at: v["expires_at"].as_u64().unwrap_or(0) })
}

pub fn forget_token(dir: &Path) { let _ = std::fs::remove_file(dir.join(TOKEN_FILE)); }

fn refresh(dir: &Path, cid: &str, t: &Token) -> Option<Token> {
    if t.refresh.is_empty() { return None; }
    let (status, body) = token_call(&[("client_id", cid), ("grant_type", "refresh_token"), ("refresh_token", &t.refresh)]);
    let n = parse_token(&serde_json::from_str(&body).ok()?, now()).filter(|_| status == 200)?;
    save_token(dir, &n).ok()?;
    Some(n)
}

fn helix(path: &str, t: &Token, cid: &str) -> Result<Value, u16> {
    let r = agent().get(&format!("https://api.twitch.tv/helix/{path}")).set("Client-Id", cid).set("Authorization", &format!("Bearer {}", t.access))
        .call().map_err(|e| match e { ureq::Error::Status(c, _) => c, _ => 0 })?;
    serde_json::from_str(&r.into_string().map_err(|_| 0u16)?).map_err(|_| 0)
}

/// The signed-in account's login and the logins it follows (refreshes an expired token once). Err = not signed in / failed.
pub fn followed(dir: &Path, cid: &str) -> Result<(String, Vec<String>), String> {
    let mut t = load_token(dir).ok_or("signed out")?;
    if t.expires_at <= now() + 60 { t = refresh(dir, cid, &t).ok_or("session expired")?; }
    let me = match helix("users", &t, cid) {
        Err(401) => { t = refresh(dir, cid, &t).ok_or("session expired")?; helix("users", &t, cid).map_err(|c| format!("http {c}"))? }
        r => r.map_err(|c| format!("http {c}"))?,
    };
    let (id, login) = (me["data"][0]["id"].as_str().unwrap_or(""), me["data"][0]["login"].as_str().unwrap_or("").to_string());
    if id.is_empty() { return Err("no account".into()); }
    let (mut out, mut after) = (vec![], String::new());
    // ponytail: first 5 pages (500 channels); more pages if someone follows more than that
    for _ in 0..5 {
        let q = format!("channels/followed?user_id={id}&first=100{}", if after.is_empty() { String::new() } else { format!("&after={after}") });
        let v = helix(&q, &t, cid).map_err(|c| format!("http {c}"))?;
        out.extend(v["data"].as_array().into_iter().flatten().filter_map(|c| c["broadcaster_login"].as_str()).filter(|l| valid_login(l)).map(String::from));
        after = v["pagination"]["cursor"].as_str().unwrap_or("").to_string();
        if after.is_empty() || !after.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b)) { break; }
    }
    Ok((login, out))
}

/// Where the token lives: app-private storage (Android internal data dir; ~/.cache/looney-tv on the desktop). Never the repo.
pub fn token_dir(cache: &Path) -> PathBuf { cache.parent().map(Path::to_path_buf).unwrap_or_else(|| cache.to_path_buf()) }

// ------------------------------------------------------------------ ad-free playback

/// Twitch stitches ads into the live HLS playlist server-side, so DNS blocking cannot remove them. This proxy serves the
/// player a rewritten media playlist on 127.0.0.1: every ad segment (EXTINF title other than "live", or inside a
/// `twitch-stitched-ad` DATERANGE, the markers streamlink's --twitch-disable-ads uses) is replaced by a bundled 2 s
/// "Skipping an ad break" slate, with discontinuities around it. The playlist keeps moving during the break, so the
/// player never stalls or errors, and any HLS player works. Segments come straight from Twitch's CDN.
pub mod hls {
    use super::*;
    use std::{collections::VecDeque, io::{BufRead, BufReader, Write}, net::{TcpListener, TcpStream}, sync::{Mutex, OnceLock}, time::Instant};

    pub const SLATE: &[u8] = include_bytes!("../../launcher/assets/twitch-slate.ts");
    const SLATE_S: f64 = 2.0;
    const WINDOW: usize = 15;

    #[derive(Clone, Debug)]
    struct Seg { seq: u64, dur: f64, uri: String, disc: bool, ad: bool }

    /// Per-stream rewrite state: our own media sequence, so sequence numbers stay monotonic whatever is swapped.
    #[derive(Default)]
    pub struct Filter { seen: VecDeque<String>, out: VecDeque<Seg>, next: u64, disc_seq: u64, last_ad: bool, pub ads: u64 }

    fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
        let i = line.find(&format!("{key}="))? + key.len() + 1;
        let rest = &line[i..];
        Some(if let Some(r) = rest.strip_prefix('"') { &r[..r.find('"')?] } else { rest.split(',').next()? })
    }

    fn ts(s: &str) -> Option<f64> {
        chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis() as f64 / 1000.0)
    }

    impl Filter {
        /// Upstream media playlist in, the playlist the player gets out. `slate` is the slate segment's URI.
        pub fn apply(&mut self, upstream: &str, slate: &str) -> String {
            let (mut ads, mut target) = (vec![], 2.0f64);
            let (mut dur, mut title, mut pdt, mut disc) = (0.0, String::new(), None::<f64>, false);
            for line in upstream.lines().map(str::trim) {
                if line.starts_with("#EXT-X-DATERANGE") {
                    let is_ad = attr(line, "CLASS") == Some("twitch-stitched-ad") || attr(line, "ID").is_some_and(|i| i.starts_with("stitched-ad"));
                    if let (true, Some(start)) = (is_ad, attr(line, "START-DATE").and_then(ts)) {
                        let d = attr(line, "DURATION").and_then(|d| d.parse::<f64>().ok()).unwrap_or(30.0);
                        ads.push((start, start + d));
                    }
                } else if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
                    target = v.parse().unwrap_or(2.0);
                } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
                    pdt = ts(v);
                } else if line == "#EXT-X-DISCONTINUITY" {
                    disc = true;
                } else if let Some(v) = line.strip_prefix("#EXTINF:") {
                    let (d, t) = v.split_once(',').unwrap_or((v, ""));
                    dur = d.parse().unwrap_or(2.0);
                    title = t.trim().to_string();
                } else if !line.is_empty() && !line.starts_with('#') {
                    let uri = line.to_string();
                    let ad = (!title.is_empty() && title != "live") || pdt.is_some_and(|p| ads.iter().any(|(a, b)| p >= *a && p < *b));
                    if !self.seen.contains(&uri) {
                        self.seen.push_back(uri.clone());
                        if self.seen.len() > 200 { self.seen.pop_front(); }
                        let seg = if ad {
                            self.ads += 1;
                            Seg { seq: self.next, dur: SLATE_S, uri: slate.to_string(), disc: true, ad: true }
                        } else {
                            Seg { seq: self.next, dur, uri, disc: disc || self.last_ad, ad: false }
                        };
                        self.last_ad = ad;
                        self.next += 1;
                        self.out.push_back(seg);
                        while self.out.len() > WINDOW { if self.out.pop_front().is_some_and(|s| s.disc) { self.disc_seq += 1; } }
                    }
                    title.clear(); pdt = None; disc = false;
                }
            }
            let target = self.out.iter().map(|s| s.dur).fold(target, f64::max).ceil() as u64;
            let mut o = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:{}\n#EXT-X-DISCONTINUITY-SEQUENCE:{}\n",
                                self.out.front().map_or(self.next, |s| s.seq), self.disc_seq);
            for s in &self.out {
                if s.disc { o += "#EXT-X-DISCONTINUITY\n"; }
                o += &format!("#EXTINF:{:.3},{}\n{}\n", s.dur, if s.ad { "ad-skipped" } else { "live" }, s.uri);
            }
            o
        }
    }

    /// Master playlist -> the best variant up to 1080p (absolute https URLs only).
    pub fn best_variant(master: &str) -> Option<String> {
        let mut best: Option<(u64, u64, String)> = None;
        let mut info: Option<(u64, u64)> = None;
        for line in master.lines().map(str::trim) {
            if line.starts_with("#EXT-X-STREAM-INF:") {
                let h = attr(line, "RESOLUTION").and_then(|r| r.split('x').nth(1)?.parse().ok()).unwrap_or(0);
                info = Some((h, attr(line, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0)));
            } else if let (Some((h, bw)), true) = (info, line.starts_with("https://")) {
                info = None;
                if h > 0 && h <= 1080 && best.as_ref().map_or(true, |b| (h, bw) > (b.0, b.1)) { best = Some((h, bw, line.to_string())); }
            }
        }
        best.map(|b| b.2)
    }

    fn enc(s: &str) -> String {
        s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    }

    /// Anonymous playback token -> usher master -> best media playlist URL.
    fn resolve(login: &str) -> Result<String, String> {
        let q = "query($login:String!){streamPlaybackAccessToken(channelName:$login,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:\"embed\"}){value signature}}";
        let d = gql(&json!({ "query": q, "variables": { "login": login } }))?;
        let t = &d["streamPlaybackAccessToken"];
        let (value, sig) = (t["value"].as_str().ok_or("offline")?, t["signature"].as_str().ok_or("offline")?);
        let url = format!("https://usher.ttvnw.net/api/channel/hls/{login}.m3u8?client_id={WEB_CID}&token={}&sig={}&allow_source=true&allow_audio_only=false&fast_bread=true&player_backend=mediaplayer&playlist_include_framerate=true&p={}",
                          enc(value), enc(sig), now() % 9_999_999);
        let master = agent().get(&url).call().map_err(short)?.into_string().map_err(|_| "read")?;
        best_variant(&master).ok_or("no variant".into())
    }

    struct Session { media: String, filter: Filter, at: Instant }
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    static PORT: OnceLock<u16> = OnceLock::new();

    fn playlist(login: &str, port: u16) -> Result<String, String> {
        let sessions = SESSIONS.get_or_init(Default::default);
        for attempt in 0..2 {
            let media = {
                let mut s = sessions.lock().unwrap();
                s.retain(|_, v| v.at.elapsed() < Duration::from_secs(1800));
                match s.get(login) { Some(x) if attempt == 0 => x.media.clone(), _ => { s.remove(login); String::new() } }
            };
            let media = if media.is_empty() { resolve(login)? } else { media };
            match agent().get(&media).call() {
                Ok(r) => {
                    let body = r.into_string().map_err(|_| "read")?;
                    let mut s = sessions.lock().unwrap();
                    let e = s.entry(login.to_string()).or_insert_with(|| Session { media: media.clone(), filter: Filter::default(), at: Instant::now() });
                    e.media = media; e.at = Instant::now();
                    return Ok(e.filter.apply(&body, &format!("http://127.0.0.1:{port}/slate.ts")));
                }
                Err(e) if attempt == 1 => return Err(short(e)),
                Err(_) => continue, // expired media URL: resolve again once
            }
        }
        Err("unreachable".into())
    }

    fn handle(mut c: TcpStream, port: u16) {
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        if BufReader::new(&c).read_line(&mut line).is_err() { return; }
        let path = line.split_whitespace().nth(1).unwrap_or("");
        let (code, ctype, body): (&str, &str, Vec<u8>) = if path == "/slate.ts" {
            ("200 OK", "video/mp2t", SLATE.to_vec())
        } else if let Some(login) = path.strip_prefix("/live/").and_then(|p| p.strip_suffix(".m3u8")).filter(|l| valid_login(l)) {
            match playlist(login, port) {
                Ok(p) => ("200 OK", "application/vnd.apple.mpegurl", p.into_bytes()),
                Err(_) => ("502 Bad Gateway", "text/plain", b"stream unavailable".to_vec()),
            }
        } else { ("404 Not Found", "text/plain", b"not found".to_vec()) };
        let _ = write!(c, "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n", body.len());
        let _ = c.write_all(&body);
    }

    /// Start the loopback proxy once; returns its port. Binds 127.0.0.1 only.
    pub fn serve() -> std::io::Result<u16> {
        if let Some(p) = PORT.get() { return Ok(*p); }
        let l = TcpListener::bind("127.0.0.1:0")?;
        let port = l.local_addr()?.port();
        if PORT.set(port).is_err() { return Ok(*PORT.get().unwrap()); }
        std::thread::spawn(move || for c in l.incoming().flatten() { std::thread::spawn(move || handle(c, port)); });
        Ok(port)
    }

    pub fn url(port: u16, login: &str) -> String { format!("http://127.0.0.1:{port}/live/{login}.m3u8") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn favs() -> Vec<Fav> {
        [("Jynxzi", "jynxzi", "core"), ("Kai Cenat", "kaicenat", "core"), ("Fanum", "fanum", "circle"), ("Ronaldo", "stableronaldo", "core")]
            .iter().map(|(n, l, g)| Fav { name: n.to_string(), login: l.to_string(), group: g.to_string() }).collect()
    }

    fn s(login: &str, viewers: i64) -> Value {
        json!({ "login": login, "displayName": login, "profileImageURL": format!("https://static-cdn.jtvnw.net/jtv_user_pictures/{login}.png"),
                "stream": { "title": "t", "viewersCount": viewers, "createdAt": "2026-11-05T19:00:00Z", "game": { "displayName": "Fortnite" },
                            "previewImageURL": format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{login}-1280x720.jpg") } })
    }

    #[test]
    fn users_reply_keeps_only_live_and_fixes_placeholder_previews() {
        let mut off = s("adapt", 0); off["stream"] = Value::Null;
        let mut grey = s("lacy", 10); grey["stream"]["previewImageURL"] = "https://static-cdn.jtvnw.net/ttv-static/404_preview-1280x720.jpg".into();
        let got = parse_users(&json!({ "users": [s("jynxzi", 5), off, grey, Value::Null] }));
        assert_eq!(got.iter().map(|x| x.login.as_str()).collect::<Vec<_>>(), ["jynxzi", "lacy"]);
        assert_eq!(got[0].game, "Fortnite");
        assert!(got[1].thumb.ends_with("lacy.png"), "grey camera replaced by the avatar");
        assert!(users_query(&["a".into(), "b".into()]).contains(r#"users(logins:["a","b"])"#));
    }

    #[test]
    fn ranking_core_then_most_watched_then_viewers() {
        let live = parse_users(&json!({ "users": [s("fanum", 9000), s("jynxzi", 20000), s("kaicenat", 35000), s("stableronaldo", 15000), s("followedguy", 99000), s("rando", 500)] }));
        let followed: HashSet<String> = ["followedguy".to_string()].into();
        // the user watches a lot of Stable Ronaldo on YouTube ("stableronaldolive" channel key), some Kai Cenat
        let aff: HashMap<String, f64> = [("stableronaldolive".to_string(), 17.0), ("kaicenat".to_string(), 2.0)].into();
        let r = rank(live, &favs(), &followed, &aff);
        let order: Vec<_> = r.iter().map(|x| x.login.as_str()).collect();
        assert_eq!(order, ["stableronaldo", "kaicenat", "jynxzi", "followedguy", "fanum", "rando"]);
        assert!(r[0].fav && r[0].reason == "Your favourite");
        assert!(r[3].followed && !r[3].fav && r[3].reason == "You follow");
        // without any watch signal: core by viewers, as the old box did
        let r = rank(parse_users(&json!({ "users": [s("jynxzi", 20000), s("kaicenat", 35000), s("fanum", 9000)] })), &favs(), &HashSet::new(), &HashMap::new());
        assert_eq!(r.iter().map(|x| x.login.as_str()).collect::<Vec<_>>(), ["kaicenat", "jynxzi", "fanum"]);
    }

    #[test]
    fn device_flow_state_machine() {
        let d = parse_device(&json!({ "device_code": "dc", "user_code": "ABCD1234", "verification_uri": "https://www.twitch.tv/activate?public=true&device-code=ABCD1234", "interval": 5, "expires_in": 1800 })).unwrap();
        assert_eq!(d.user_code, "ABCD1234");
        let f = Flow::waiting(&d, 1000);
        assert!(matches!(&f, Flow::Waiting { deadline: 2800, .. }));
        assert!(!format!("{f:?}").contains("dc"), "the device code never reaches the UI state");

        let pending = parse_poll(400, r#"{"status":400,"message":"authorization_pending"}"#, 0);
        assert_eq!(pending, Poll::Pending);
        let (f, t) = f.next(pending, 1010);
        assert!(t.is_none() && matches!(f, Flow::Waiting { interval: 5, .. }));
        let (f, _) = f.next(parse_poll(400, r#"{"status":400,"message":"slow_down"}"#, 0), 1020);
        assert_eq!(f.interval(), 10);
        let (f, _) = f.next(Poll::Error("network".into()), 1030);
        assert!(matches!(f, Flow::Waiting { .. }), "a network hiccup keeps waiting");

        let ok = parse_poll(200, r#"{"access_token":"AT","refresh_token":"RT","expires_in":14000,"scope":["user:read:follows"],"token_type":"bearer"}"#, 1040);
        let (done, tok) = f.clone().next(ok, 1040);
        assert_eq!(done, Flow::SignedIn(String::new()));
        let tok = tok.unwrap();
        assert_eq!((tok.access.as_str(), tok.refresh.as_str(), tok.expires_at), ("AT", "RT", 15040));
        assert_eq!(format!("{tok:?}"), "Token(<redacted>)");

        assert!(matches!(f.clone().next(parse_poll(400, r#"{"status":400,"message":"authorization_denied"}"#, 0), 1040).0, Flow::Failed(_)));
        assert!(matches!(f.clone().next(parse_poll(400, r#"{"status":400,"message":"invalid device code"}"#, 0), 1040).0, Flow::Failed(_)));
        assert!(matches!(f.next(Poll::Pending, 2800).0, Flow::Failed(_)), "deadline passed");
        assert_eq!(Flow::Idle.next(Poll::Pending, 0).0, Flow::Idle);
    }

    #[test]
    #[cfg(unix)]
    fn token_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ltv-tw-{}", std::process::id()));
        let t = Token { access: "a".into(), refresh: "r".into(), expires_at: 9 };
        save_token(&dir, &t).unwrap();
        save_token(&dir, &t).unwrap();
        assert_eq!(std::fs::metadata(dir.join(TOKEN_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load_token(&dir), Some(t));
        forget_token(&dir);
        assert_eq!(load_token(&dir), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hls_swaps_ads_for_the_slate_and_keeps_sequence_monotonic() {
        let head = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:100\n#EXT-X-TWITCH-PREFETCH:https://x/p.ts\n";
        let seg = |n: u32, title: &str| format!("#EXT-X-PROGRAM-DATE-TIME:2026-11-12T20:00:{:02}.000Z\n#EXTINF:2.000,{title}\nhttps://cdn/{n}.ts\n", n * 2);
        let p1 = format!("{head}{}{}{}", seg(1, "live"), seg(2, "live"), seg(3, "live"));
        // an ad break: one flagged by its EXTINF title, one only by the stitched-ad DATERANGE
        let p2 = format!("{head}#EXT-X-DATERANGE:ID=\"stitched-ad-1\",CLASS=\"twitch-stitched-ad\",START-DATE=\"2026-11-12T20:00:10.000Z\",DURATION=2.0\n{}{}#EXT-X-DISCONTINUITY\n{}{}{}",
                         seg(3, "live"), seg(4, "Amazon|123"), seg(5, ""), seg(6, "live"), seg(7, "live"));
        let mut f = hls::Filter::default();
        let o1 = f.apply(&p1, "http://127.0.0.1:1/slate.ts");
        assert!(o1.contains("#EXT-X-MEDIA-SEQUENCE:0\n") && o1.contains("https://cdn/3.ts") && !o1.contains("PREFETCH"));
        let o2 = f.apply(&p2, "http://127.0.0.1:1/slate.ts");
        assert_eq!(f.ads, 2);
        assert!(!o2.contains("cdn/4.ts") && !o2.contains("cdn/5.ts"), "{o2}");
        assert_eq!(o2.matches("slate.ts").count(), 2);
        assert_eq!(o2.matches("cdn/3.ts").count(), 1, "segments are never repeated");
        // every slate and the first content segment after the break start a new discontinuity
        let lines: Vec<_> = o2.lines().collect();
        let i6 = lines.iter().position(|l| *l == "https://cdn/6.ts").unwrap();
        assert_eq!(lines[i6 - 2], "#EXT-X-DISCONTINUITY");
        for (i, l) in lines.iter().enumerate() { if l.ends_with("slate.ts") { assert_eq!(lines[i - 2], "#EXT-X-DISCONTINUITY"); } }
        assert_eq!(lines.iter().filter(|l| !l.starts_with('#')).count(), 7, "1..7 with 4 and 5 swapped");
        // sliding window: media sequence advances, discontinuity sequence counts what slid out
        for n in 8..30 { f.apply(&format!("{head}{}", seg(n, "live")), "s"); }
        let o3 = f.apply(&format!("{head}{}", seg(30, "live")), "s");
        assert!(o3.contains("#EXT-X-MEDIA-SEQUENCE:15\n"), "{o3}");
        assert!(o3.contains("#EXT-X-DISCONTINUITY-SEQUENCE:3\n"), "{o3}");
    }

    #[test]
    fn best_variant_caps_at_1080p() {
        let m = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=2560x1440,VIDEO=\"chunked\"\nhttps://v/1440.m3u8\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1920x1080,VIDEO=\"1080p60\"\nhttps://v/1080.m3u8\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1280x720,VIDEO=\"720p60\"\nhttps://v/720.m3u8\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=200000,CODECS=\"mp4a.40.2\",VIDEO=\"audio_only\"\nhttps://v/audio.m3u8\n";
        assert_eq!(hls::best_variant(m).as_deref(), Some("https://v/1080.m3u8"));
        assert!(hls::best_variant("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=1x720\nhttp://insecure/x.m3u8\n").is_none());
    }

    #[test]
    fn logins_are_validated() {
        assert!(valid_login("stable_ronaldo1"));
        for bad in ["", "../etc", "a b", "UPPER", "x?y", &"a".repeat(26)] { assert!(!valid_login(bad), "{bad}"); }
    }
}
