//! The user's own YouTube account, linked once on the TV the TV way: Google's device-code sign-in (the user opens
//! google.com/device on the phone and types the code shown), the same OAuth client YouTube's TV app and SmartTube use.
//! The refresh token is kept in the launcher's private storage (`yt-account.json`, mode 0600, see twitch::save_token_as)
//! and never printed: Token's Debug is redacted, errors carry HTTP codes only.
//! With it the TV client's own pages are read: watch history (what was watched on the phone too), the home feed and
//! the subscriptions feed (`FEhistory`, `FEwhat_to_watch`, `FEsubscriptions`), parsed by ytweb::cards.
use crate::{twitch::{self, Device, Poll, Token}, yt::{Video, YRow, Kind}, ytweb};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

/// YouTube's TV app client (public: it ships in youtube.com/tv's own script; youtube-dl's and SmartTube's TV sign-in use it).
const CLIENT_ID: &str = "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";
const SCOPE: &str = "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";
const TOKEN_FILE: &str = "yt-account.json";
const CACHE_FILE: &str = "yt-account-rows.json";

/// The rows the account fills, top of Home, in this order.
pub const ROWS: [(&str, &str, &str); 4] = [
    ("yt-acct-history", "Recently watched", "FEhistory"),
    ("yt-acct-home", "For you", "FEwhat_to_watch"),
    ("yt-acct-subs", "Subscriptions", "FEsubscriptions"),
    ("yt-acct-later", "Watch later on YouTube", "VLWL"),
];

#[derive(Debug, PartialEq)]
pub enum Error { NotLinked, /** the link was revoked or expired: link again */ Gone, Net(u16) }

fn agent() -> ureq::Agent { ureq::AgentBuilder::new().timeout(Duration::from_secs(12)).build() }

fn form(url: &str, f: &[(&str, &str)]) -> (u16, String) {
    match agent().post(url).send_form(f) {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(c, r)) => (c, r.into_string().unwrap_or_default()),
        Err(_) => (0, String::new()),
    }
}

/// Google's device answer (`verification_url`, not Twitch's `verification_uri`).
pub fn parse_device(v: &Value) -> Option<Device> {
    Some(Device {
        device_code: v["device_code"].as_str()?.into(), user_code: v["user_code"].as_str()?.into(),
        uri: v["verification_url"].as_str().or(v["verification_uri"].as_str()).filter(|u| u.starts_with("https://")).unwrap_or("https://www.google.com/device").into(),
        interval: v["interval"].as_u64().unwrap_or(5).max(1), expires_in: v["expires_in"].as_u64().unwrap_or(1800),
    })
}

pub fn request_device() -> Result<Device, String> {
    let (c, b) = form("https://oauth2.googleapis.com/device/code", &[("client_id", CLIENT_ID), ("scope", SCOPE)]);
    if c != 200 { return Err(format!("http {c}")); }
    parse_device(&serde_json::from_str(&b).map_err(|_| "json")?).ok_or("bad device reply".into())
}

/// One poll of the token endpoint (Google answers 428/400 with `error: authorization_pending | slow_down | access_denied | expired_token`).
pub fn poll(device_code: &str) -> Poll {
    let (c, b) = form("https://oauth2.googleapis.com/token", &[("client_id", CLIENT_ID), ("client_secret", CLIENT_SECRET), ("code", device_code),
        ("grant_type", "http://oauth.net/grant_type/device/1.0")]);
    if c == 0 { return Poll::Error("network".into()); }
    twitch::parse_poll(c, &b, twitch::now())
}

pub fn linked(dir: &Path) -> bool { twitch::load_token_as(dir, TOKEN_FILE).is_some_and(|t| !t.refresh.is_empty()) }
pub fn save(dir: &Path, t: &Token) -> std::io::Result<()> { twitch::save_token_as(dir, TOKEN_FILE, t) }
pub fn unlink(dir: &Path) { for f in [TOKEN_FILE, CACHE_FILE] { let _ = std::fs::remove_file(dir.join(f)); } }

/// A fresh access token (refreshed silently when it is about to run out). Gone when Google refuses the refresh token.
pub fn access(dir: &Path, force: bool) -> Result<String, Error> {
    let t = twitch::load_token_as(dir, TOKEN_FILE).filter(|t| !t.refresh.is_empty()).ok_or(Error::NotLinked)?;
    if !force && t.expires_at > twitch::now() + 120 { return Ok(t.access); }
    let (c, b) = form("https://oauth2.googleapis.com/token", &[("client_id", CLIENT_ID), ("client_secret", CLIENT_SECRET),
        ("refresh_token", &t.refresh), ("grant_type", "refresh_token")]);
    if c == 400 || c == 401 { return Err(Error::Gone); }
    let n = serde_json::from_str::<Value>(&b).ok().and_then(|v| twitch::parse_token(&v, twitch::now())).filter(|_| c == 200).ok_or(Error::Net(c))?;
    // Google answers a refresh without a new refresh token: keep the one we have
    let n = Token { refresh: if n.refresh.is_empty() { t.refresh } else { n.refresh }, ..n };
    save(dir, &n).map_err(|_| Error::Net(0))?;
    Ok(n.access)
}

/// A signed-in InnerTube call, TV client; one silent refresh on 401.
fn signed(dir: &Path, path: &str, body: Value) -> Result<Value, Error> {
    let tok = access(dir, false)?;
    match ytweb::call(path, body.clone(), true, Some(&tok)) {
        Err(401) => ytweb::call(path, body, true, Some(&access(dir, true)?)).map_err(|c| if c == 401 { Error::Gone } else { Error::Net(c) }),
        r => r.map_err(Error::Net),
    }
}

/// The video cards of one account page, history kept in its own order (newest first). Playlists are left out.
pub fn rows_from(pages: &[(usize, Value)]) -> Vec<YRow> {
    pages.iter().filter_map(|(i, p)| {
        let (id, title, _) = ROWS[*i];
        let items: Vec<Video> = ytweb::cards(p).into_iter().filter(|v| v.kind == Kind::Video).take(crate::yt::MAX_ROW)
            .map(|v| Video { reason: if *i == 0 && v.progress > 0.0 && v.progress < 0.92 { "Pick up where you left off".into() } else { v.reason }, ..v }).collect();
        (!items.is_empty()).then(|| YRow { id: id.into(), title: title.into(), items })
    }).collect()
}

/// Blocking (network): the three account rows, fresh. A page that fails is left out; Gone/NotLinked stop it.
pub fn fetch(dir: &Path) -> Result<Vec<YRow>, Error> {
    let mut pages = vec![];
    let mut last = Error::Net(0);
    for (i, (_, _, browse)) in ROWS.iter().enumerate() {
        match signed(dir, "browse", json!({ "browseId": browse })) {
            Ok(p) => pages.push((i, p)),
            Err(e @ (Error::Gone | Error::NotLinked)) => return Err(e),
            Err(e) => last = e,
        }
    }
    if pages.is_empty() { return Err(last); }
    let rows = rows_from(&pages);
    let _ = save_cache(dir, &rows);
    Ok(rows)
}

/// Tell the account this video was watched, so it shows in history on the phone too: the player page's own
/// `videostatsPlaybackUrl` pinged once with a client playback nonce (what yt-dlp's --mark-watched does). Best effort.
pub fn mark_watched(dir: &Path, video_id: &str) -> Result<(), Error> {
    if !crate::yt::valid_id(video_id) || video_id.len() != 11 { return Err(Error::Net(0)); }
    let p = signed(dir, "player", json!({ "videoId": video_id }))?;
    let base = p["playbackTracking"]["videostatsPlaybackUrl"]["baseUrl"].as_str().filter(|u| u.starts_with("https://")).ok_or(Error::Net(0))?;
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut r = crate::rest::seed() | 1;
    let cpn: String = (0..16).map(|_| A[(crate::rest::next(&mut r) % 64) as usize] as char).collect();
    let tok = access(dir, false)?;
    if crate::ytgate::fake().is_some() || !crate::ytgate::take(crate::ytgate::asker()) { return Err(Error::Net(429)); }
    agent().get(&format!("{base}&ver=2&cpn={cpn}")).set("Authorization", &format!("Bearer {tok}")).call().map(|_| ()).map_err(|_| Error::Net(0))
}

// ---- cache (app-private, next to the token): the rows show at once on the next open

pub fn video_json(v: &Video) -> Value {
    json!({"id": v.id, "kind": match v.kind { Kind::Playlist => "playlist", Kind::Channel => "channel", _ => "video" }, "title": v.title, "channel": v.channel, "channel_id": v.channel_id, "thumb": v.thumb, "views": v.views, "age": v.age, "duration": v.duration,
           "live": v.live, "progress": v.progress, "reason": v.reason})
}

pub fn rows_json(rows: &[YRow]) -> Value {
    json!({"ts": twitch::now(), "rows": rows.iter().map(|r| json!({"id": r.id, "title": r.title, "items": r.items.iter().map(video_json).collect::<Vec<_>>()})).collect::<Vec<_>>()})
}

pub fn rows_parse(v: &Value) -> Vec<YRow> {
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    v["rows"].as_array().into_iter().flatten().map(|r| YRow { id: s(&r["id"]), title: s(&r["title"]), items: r["items"].as_array().into_iter().flatten()
        .filter(|x| crate::yt::valid_id(x["id"].as_str().unwrap_or("")))
        .map(|x| Video { kind: match x["kind"].as_str() { Some("playlist") => Kind::Playlist, Some("channel") => Kind::Channel, _ => Kind::Video }, id: s(&x["id"]), title: s(&x["title"]), channel: s(&x["channel"]), channel_id: s(&x["channel_id"]), thumb: s(&x["thumb"]), views: s(&x["views"]),
            age: s(&x["age"]), duration: s(&x["duration"]), live: x["live"].as_bool().unwrap_or(false), progress: x["progress"].as_f64().unwrap_or(0.0) as f32,
            reason: s(&x["reason"]), ..Default::default() }).collect() })
        .filter(|r| !r.items.is_empty()).collect()
}

fn save_cache(dir: &Path, rows: &[YRow]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = dir.join(format!("{CACHE_FILE}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    crate::twitch::private_new().open(&tmp)?.write_all(rows_json(rows).to_string().as_bytes())?;
    std::fs::rename(tmp, dir.join(CACHE_FILE))
}

/// (rows, seconds old) from the last fetch; empty when there is none.
pub fn cached(dir: &Path) -> (Vec<YRow>, u64) {
    let v: Value = std::fs::read_to_string(dir.join(CACHE_FILE)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (rows_parse(&v), twitch::now().saturating_sub(v["ts"].as_u64().unwrap_or(0)))
}

/// Where to start a video: a few seconds before where the account (or this box) left it; 0 = from the start.
pub fn resume_at(v: &Video) -> i64 {
    let secs = v.duration.split(':').try_fold(0i64, |a, p| p.trim().parse::<i64>().ok().map(|n| a * 60 + n)).unwrap_or(0);
    if v.live || secs <= 0 || !(0.02..0.92).contains(&v.progress) { return 0; }
    ((secs as f32 * v.progress) as i64 - 3).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_reply_and_poll_states() {
        let d = parse_device(&json!({"device_code": "dc", "user_code": "ABC-DEF-GHI", "expires_in": 1800, "interval": 5, "verification_url": "https://www.google.com/device"})).unwrap();
        assert_eq!((d.user_code.as_str(), d.uri.as_str(), d.interval), ("ABC-DEF-GHI", "https://www.google.com/device", 5));
        assert_eq!(parse_device(&json!({"device_code": "dc", "user_code": "X", "verification_url": "http://evil"})).unwrap().uri, "https://www.google.com/device");
        assert_eq!(twitch::parse_poll(428, r#"{"error":"authorization_pending"}"#, 0), Poll::Pending);
        assert_eq!(twitch::parse_poll(403, r#"{"error":"slow_down"}"#, 0), Poll::SlowDown);
        assert_eq!(twitch::parse_poll(403, r#"{"error":"access_denied"}"#, 0), Poll::Denied);
        assert_eq!(twitch::parse_poll(400, r#"{"error":"expired_token"}"#, 0), Poll::Expired);
        assert!(matches!(twitch::parse_poll(200, r#"{"access_token":"a","refresh_token":"r","expires_in":3599}"#, 10), Poll::Token(t) if t.expires_at == 3609));
    }

    #[test]
    fn account_pages_become_rows_and_survive_the_cache() {
        let p = ytweb::tests::tv_page();
        let rows = rows_from(&[(0, p.clone()), (2, p), (1, json!({"contents": {}}))]);
        assert_eq!(rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Recently watched", "Subscriptions"], "an empty page leaves no row");
        let h = &rows[0].items;
        assert_eq!(h.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["BBBBBBBBBB2", "CCCCCCCCCC3", "DDDDDDDDDD4"]);
        assert_eq!(h[2].reason, "Pick up where you left off");
        assert_eq!(rows[1].items[2].reason, "", "only history says so");
        let back = rows_parse(&rows_json(&rows));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].items, rows[0].items);
        assert!(rows_parse(&json!({"rows": [{"id": "x", "title": "x", "items": [{"id": "../bad"}]}]})).is_empty());
    }

    #[test]
    fn resume_from_the_account_bar() {
        let v = |d: &str, p: f32| Video { duration: d.into(), progress: p, ..Default::default() };
        assert_eq!(resume_at(&v("1:00:00", 0.45)), 1617);
        assert_eq!((resume_at(&v("10:00", 0.01)), resume_at(&v("10:00", 0.95)), resume_at(&v("", 0.5))), (0, 0, 0));
    }

    #[test]
    #[cfg(unix)]
    fn token_file_is_private_and_unlink_forgets_it() {
        let dir = std::env::temp_dir().join(format!("ytacct-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!linked(&dir));
        assert_eq!(access(&dir, false), Err(Error::NotLinked));
        save(&dir, &Token { access: "a".into(), refresh: "r".into(), expires_at: twitch::now() + 3600 }).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join(TOKEN_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(linked(&dir));
        assert_eq!(access(&dir, false).unwrap(), "a", "a fresh token is used without the network");
        save_cache(&dir, &[YRow { id: "yt-acct-home".into(), title: "For you".into(), items: vec![Video { id: "BBBBBBBBBB2".into(), title: "t".into(), ..Default::default() }] }]).unwrap();
        assert_eq!(cached(&dir).0.len(), 1);
        unlink(&dir);
        assert!(!linked(&dir) && cached(&dir).0.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Live, no account: `LTV_LIVE_YT=1 cargo test -p ltv-core ytacct -- --ignored --nocapture` asks Google for a
    /// device code (proves the client still works); the code is not printed.
    #[test]
    #[ignore]
    fn live_device_code() {
        if std::env::var("LTV_LIVE_YT").is_err() { return; }
        let d = request_device().unwrap();
        println!("code len {}, url {}, every {} s", d.user_code.len(), d.uri, d.interval);
        assert_eq!(poll(&d.device_code), Poll::Pending);
        // the TV client the account pages use answers and its cards parse (signed out: a search page)
        let c = ytweb::cards(&ytweb::call("search", json!({"query": "lofi hip hop"}), true, None).unwrap());
        for v in c.iter().take(4) { println!("tv: {} | {} | {} | {}", v.title, v.channel, v.views, v.duration); }
        assert!(c.len() >= 5);
    }
}
