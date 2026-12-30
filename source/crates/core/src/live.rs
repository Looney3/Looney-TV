//! Live TV guide data (no UI): tv.json channels with the user's fixed numbers, their timelines, the official app a
//! channel belongs to, and the guide refresh from the free services' public lists.
use crate::{data::{self, Service}, now};
use serde_json::Value;
use std::{collections::HashMap, path::Path, time::Duration};

pub const HALF: i64 = 1800;

#[derive(Clone, Debug, Default)]
pub struct Chan { pub id: String, pub number: u32, pub name: String, pub logo: String, pub art: String, pub group: String, pub svc: String, pub url: String, pub epg: Vec<(i64, String)> }

/// One stretch of a channel's day. An empty title = no guide information for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Prog { pub start: i64, pub end: i64, pub title: String }

/// Channels in guide order: numbered ones by number, then the unnumbered by name (old live_guide sort).
pub fn load(db: &Path) -> Vec<Chan> {
    let Ok(db) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return vec![] };
    let raw = |file: &str, key: &str| -> Value { db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=? AND key=?", [file, key], |r| r.get::<_, String>(0))
        .ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null) };
    let nums = raw("prefs.json", "liveChannelNumbers");
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let mut out: Vec<Chan> = raw("tv.json", "channels").as_array().into_iter().flatten().filter(|c| c.is_object()).map(|c| Chan {
        number: nums[s(c, "id")].as_u64().unwrap_or(0) as u32,
        id: s(c, "id"), name: s(c, "name"), logo: s(c, "logo"), art: s(c, "art"), group: s(c, "group"), svc: s(c, "svc"), url: s(c, "url"),
        epg: c["epg"].as_array().into_iter().flatten().filter_map(|e| Some((e.get(0)?.as_i64()?, e.get(1)?.as_str()?.to_string()))).collect(),
    }).collect();
    order(&mut out);
    out
}

pub fn order(v: &mut [Chan]) { v.sort_by(|a, b| (a.number == 0, a.number, a.name.to_lowercase()).cmp(&(b.number == 0, b.number, b.name.to_lowercase()))); }

/// The channel's whole timeline, without holes: its programmes, with a filler before the first and after the last
/// (and one filler for all time when there is no guide data), so every moment has exactly one cell.
pub fn line(c: &Chan) -> Vec<Prog> {
    let mut v = vec![Prog { start: i64::MIN, end: c.epg.first().map_or(i64::MAX, |e| e.0), title: String::new() }];
    for (i, e) in c.epg.iter().enumerate() {
        // ponytail: tv.json gives no end for the last programme; it gets the half hour most FAST channels run on
        let end = c.epg.get(i + 1).map_or(e.0 + HALF, |n| n.0);
        // entries out of order or on top of each other give way to what is already on the line
        let start = e.0.max(v.last().unwrap().end);
        if end > start { v.push(Prog { start, end, title: e.1.clone() }); }
    }
    let end = v.last().unwrap().end;
    if end < i64::MAX { v.push(Prog { start: end, end: i64::MAX, title: String::new() }); }
    v
}

/// The cell of `line` that holds moment `t`.
pub fn at(line: &[Prog], t: i64) -> usize { line.iter().rposition(|p| p.start <= t).unwrap_or(0) }

pub fn floor30(t: i64) -> i64 { t - t.rem_euclid(HALF) }

/// The official app for a channel and the link to give it ("" = the app's own start screen). None = not on this box.
pub fn route(c: &Chan) -> Option<(&'static Service, String)> {
    match c.svc.as_str() {
        "Pluto TV" => {
            // the relay URL carries Pluto's own channel id: plu-<24 hex>
            let id = c.url.split("plu-").nth(1)?.split(['.', '/', '?']).next()?;
            let ok = id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit());
            Some((data::service("pluto")?, if ok { format!("https://pluto.tv/us/live-tv/{id}") } else { String::new() }))
        }
        "Roku Channel" => { let s = data::service("roku")?; Some((s, Some(c.url.clone()).filter(|u| data::service_for(u).is_some_and(|x| x.id == "roku")).unwrap_or_default())) }
        "Samsung TV Plus" => Some((data::service("samsungtvplus")?, String::new())),
        "Plex" => Some((data::service("plex")?, String::new())),
        "Tubi" => Some((data::service("tubi")?, String::new())),
        _ => None,
    }
}

/// The channel's own stream for our player (HLS): the URL the channel list carries, https only. The Roku Channel's list
/// carries a web page instead; its stream is the same relay the other services use, keyed by the id in that page's link.
pub fn stream(c: &Chan) -> Option<String> {
    let plain = |u: &str| u.starts_with("https://") && u.len() < 600 && !u.bytes().any(|b| b <= b' ' || b == b'"' || b == b'\\');
    if c.svc == "Roku Channel" {
        let id = guide_key(&c.url).filter(|k| k.len() >= 8 && k.bytes().all(|b| b.is_ascii_alphanumeric()))?;
        return Some(format!("https://jmp2.uk/rok-{id}.m3u8"));
    }
    plain(&c.url).then(|| c.url.clone())
}

/// What is on `c` at `t` and what follows: (now, next). A missing title = no guide information for that stretch.
pub fn on_now(c: &Chan, t: i64) -> (Prog, Option<Prog>) {
    let l = line(c);
    let i = at(&l, t);
    (l[i].clone(), l.get(i + 1).filter(|p| !p.title.is_empty()).cloned())
}

/// The channels as the player's lineup (web PlayerActivity, Up/Down switches): `at` = the one to start on. Each
/// carries its stream, its number, logo and the next few programmes, so the player can name what is on without us.
pub fn lineup(chans: &[&Chan], at: usize, t: i64) -> Value {
    let mut start = 0;
    let mut ch = vec![];
    for (i, c) in chans.iter().enumerate() {
        let Some(u) = stream(c) else { continue };
        if i == at { start = ch.len(); }
        let l = line(c);
        let from = self::at(&l, t);
        let e: Vec<Value> = l[from..].iter().take(4).filter(|p| !p.title.is_empty() && p.start < t + 8 * 3600)
            .map(|p| serde_json::json!([p.start.max(t - 12 * 3600), p.title, p.end.min(t + 24 * 3600)])).collect();
        ch.push(serde_json::json!({"i": c.id, "n": c.number, "c": c.name, "u": u, "l": c.logo, "s": c.svc, "e": e}));
    }
    serde_json::json!({"v": 1, "live": true, "at": start, "ch": ch})
}

/// Where the guide comes from: the free services' public channel lists on i.mjh.nz (the lists the channels came from,
/// computer side ai/appletv/fastlive.py), fetched on the box, so the guide is never older than a few hours. Each list is
/// kept beside the store trimmed to the channels in the guide and the next day (`guide-<list>.json`, a few hundred KB).
pub const GUIDES: &[&str] = &["PlutoTV", "SamsungTVPlus", "Plex", "Roku"];
/// A list is asked for again after this long (they carry ~10 to 24 hours ahead).
pub const GUIDE_TTL: u64 = 3 * 3600;
pub type Guide = std::collections::HashMap<String, Vec<(i64, String)>>;

/// The service's own channel id inside a channel's URL: Pluto `plu-<id>`, Samsung `stvp-<id>`, Plex
/// `/library/parts/<id>`, Roku `/watch/<id>`. It is the channel's key in the lists.
pub fn guide_key(url: &str) -> Option<&str> {
    ["plu-", "stvp-", "/library/parts/", "/watch/"].iter().find_map(|p| url.split_once(p))
        .and_then(|(_, rest)| rest.split(['.', '?', '/']).next()).filter(|k| !k.is_empty())
}

/// One i.mjh.nz list (`channels` and/or `regions.<r>.channels`, each channel's `programs` = [[start, title], ...]) ->
/// the wanted channels' programmes from the one on at `lo` up to `hi`, in time order.
pub fn parse_guide(v: &Value, want: &std::collections::HashSet<String>, lo: i64, hi: i64) -> Guide {
    let mut out = Guide::new();
    let lists = std::iter::once(&v["channels"]).chain(v["regions"].as_object().into_iter().flat_map(|r| r.values().map(|x| &x["channels"])));
    for (k, c) in lists.filter_map(|l| l.as_object()).flatten() {
        if !want.contains(k) || out.contains_key(k) { continue; }
        let mut p: Vec<(i64, String)> = c["programs"].as_array().into_iter().flatten()
            .filter_map(|e| Some((e.get(0)?.as_i64()?, e.get(1)?.as_str()?.to_string()))).filter(|e| e.0 < hi).collect();
        p.sort_by_key(|e| e.0);
        // from the programme on at `lo` (the last one that started by then)
        let from = p.iter().rposition(|e| e.0 <= lo).unwrap_or(0);
        p.drain(..from);
        if !p.is_empty() { out.insert(k.clone(), p); }
    }
    out
}

pub fn guide_file(dir: &Path, list: &str) -> std::path::PathBuf { dir.join(format!("guide-{list}.json")) }

/// The guide for `want` (channel keys): each list from its fresh file, else the network (`net`), else the stale file.
pub fn fetch_guide(dir: &Path, want: &std::collections::HashSet<String>, net: bool) -> Guide {
    let t = now();
    let jobs: Vec<_> = GUIDES.iter().map(|list| {
        let (file, want) = (guide_file(dir, list), want.clone());
        std::thread::spawn(move || -> Guide {
            let cached = || std::fs::read_to_string(&file).ok().and_then(|j| serde_json::from_str::<Guide>(&j).ok()).unwrap_or_default();
            let age = std::fs::metadata(&file).ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).map(|a| a.as_secs());
            if !net || age.is_some_and(|a| a < GUIDE_TTL) { return cached(); }
            let url = format!("https://i.mjh.nz/{list}/.channels.json");
            let got = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build().get(&url).call().ok()
                .and_then(|r| { let mut b = String::new(); std::io::Read::read_to_string(&mut std::io::Read::take(r.into_reader(), 48 << 20), &mut b).ok()?; Some(b) })
                .and_then(|b| serde_json::from_str::<Value>(&b).ok());
            let Some(v) = got else { return cached() };
            let g = parse_guide(&v, &want, t - 3600, t + 30 * 3600);
            let tmp = file.with_extension("tmp");
            if std::fs::write(&tmp, serde_json::to_string(&g).unwrap_or_default()).is_ok() { let _ = std::fs::rename(&tmp, &file); }
            g
        })
    }).collect();
    jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
}

/// Put the fetched programmes on their channels (channels the lists do not know keep what tv.json had).
pub fn merge(chans: &mut [Chan], g: &Guide) -> usize {
    let mut n = 0;
    for c in chans.iter_mut() {
        if let Some(p) = guide_key(&c.url).and_then(|k| g.get(k)) { c.epg = p.clone(); n += 1; }
    }
    n
}

pub fn want(chans: &[Chan]) -> std::collections::HashSet<String> { chans.iter().filter_map(|c| guide_key(&c.url)).map(String::from).collect() }


// ------------------------------------------------------------------ channels that do not answer

/// A channel that failed is put last this long, then tried again.
pub const DEAD_FOR: i64 = 12 * 3600;
/// The whole list is checked again after this long.
pub const SWEEP_EVERY: i64 = 6 * 3600;
/// Channel id -> when it last failed.
pub type Dead = HashMap<String, i64>;

fn dead_file(dir: &Path) -> std::path::PathBuf { dir.join("live-dead.json") }
fn read_dead(dir: &Path) -> (i64, Dead) {
    let v: Value = std::fs::read_to_string(dead_file(dir)).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null);
    (v["swept"].as_i64().unwrap_or(0), v["dead"].as_object().into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), t.as_i64()?))).collect())
}
fn write_dead(dir: &Path, swept: i64, dead: &Dead) {
    let tmp = dir.join("live-dead.tmp");
    if std::fs::write(&tmp, serde_json::json!({"swept": swept, "dead": dead}).to_string()).is_ok() { let _ = std::fs::rename(&tmp, dead_file(dir)); }
}
/// The channels that failed lately.
pub fn dead(dir: &Path, t: i64) -> Dead { let mut d = read_dead(dir).1; d.retain(|_, at| t - *at < DEAD_FOR); d }
/// One channel's news: it failed, or it plays.
pub fn set_dead(dir: &Path, id: &str, failed: bool, t: i64) {
    let (swept, mut d) = read_dead(dir);
    let changed = if failed { d.insert(id.into(), t); true } else { d.remove(id).is_some() };
    if changed { write_dead(dir, swept, &d); }
}

/// What a playlist's answer says: Some(true) it is there, Some(false) it is gone, None can't tell (busy, a server's bad minute).
pub fn verdict(status: u16, head: &str) -> Option<bool> {
    match status { 200 | 206 => Some(head.trim_start_matches('\u{feff}').trim_start().starts_with("#EXTM3U")), 401 | 403 | 404 | 410 | 451 => Some(false), _ => None }
}
/// Ask for a channel's playlist: the verdict and the address it ended at. No network = None.
pub fn probe(agent: &ureq::Agent, url: &str) -> (Option<bool>, String) {
    use std::io::Read;
    match agent.get(url).set("User-Agent", "Mozilla/5.0").timeout(Duration::from_secs(10)).call() {
        Ok(r) => {
            let (status, at) = (r.status(), r.get_url().to_string());
            let mut b = [0u8; 64];
            let n = r.into_reader().read(&mut b).unwrap_or(0);
            (if n == 0 { None } else { verdict(status, &String::from_utf8_lossy(&b[..n])) }, at)
        }
        Err(ureq::Error::Status(c, _)) => (verdict(c, ""), String::new()),
        Err(_) => (None, String::new()),
    }
}

/// The agent the sweep asks with, handed in by the app: it must refuse addresses that are not public, redirect hops
/// included (a lineup entry must never make us ask the home network). Not set = no sweep.
pub static PROBER: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();

/// Every channel's playlist once, two at a time, when the last round is old. Blocking: call on a thread of its own.
pub fn sweep(agent: &ureq::Agent, dir: &Path, chans: Vec<(String, String)>) {
    let t = now();
    if t - read_dead(dir).0 < SWEEP_EVERY { return; }
    // stamped first: a second opening of the page does not start a second round
    { let d = read_dead(dir).1; write_dead(dir, t, &d); }
    let got: Vec<(String, bool)> = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..2).map(|k| { let chans = &chans; s.spawn(move || chans.iter().skip(k).step_by(2)
            .filter_map(|(id, u)| Some((id.clone(), probe(agent, u).0?))).collect::<Vec<_>>()) }).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
    });
    let (swept, mut d) = read_dead(dir);
    for (id, ok) in &got { if *ok { d.remove(id); } else { d.insert(id.clone(), t); } }
    eprintln!("live: {} of {} channels checked, {} not answering", got.len(), chans.len(), got.iter().filter(|x| !x.1).count());
    write_dead(dir, swept, &d);
}

#[cfg(test)]
mod health_tests {
    use super::*;
    #[test]
    fn answers_are_read_and_failures_expire() {
        assert_eq!(verdict(200, "\u{feff}#EXTM3U\n#EXT-X-VERSION:3"), Some(true));
        assert_eq!((verdict(200, "<html>"), verdict(404, ""), verdict(403, "")), (Some(false), Some(false), Some(false)));
        assert_eq!((verdict(503, ""), verdict(429, "")), (None, None), "a busy server is not a dead channel");
        let dir = std::env::temp_dir().join(format!("ltv-dead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_dead(&dir, "a", true, 1000);
        set_dead(&dir, "b", true, 2000);
        set_dead(&dir, "b", false, 2000);
        assert_eq!(dead(&dir, 1001).keys().collect::<Vec<_>>(), ["a"]);
        assert!(dead(&dir, 1000 + DEAD_FOR).is_empty(), "tried again later");
        let _ = std::fs::remove_dir_all(dir);
    }
}
