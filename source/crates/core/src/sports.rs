//! Sports scoreboard data (no UI): ESPN's public scoreboards per league, cached beside the store, shelves and the
//! featured game, the app a game's network belongs to.
use crate::{data::{self, Service}, now};
use serde_json::Value;
use std::{path::{Path, PathBuf}, time::Duration};

/// (chip, ESPN path) in the old order (hubapi LEAGUES), which is also how much a league counts for the featured game.
pub const LEAGUES: &[(&str, &str)] = &[("NFL", "football/nfl"), ("NBA", "basketball/nba"), ("MLB", "baseball/mlb"), ("NHL", "hockey/nhl"),
    ("Premier League", "soccer/eng.1"), ("Champions League", "soccer/uefa.champions"), ("MLS", "soccer/usa.1"), ("LaLiga", "soccer/esp.1"),
    ("UFC", "mma/ufc"), ("F1", "racing/f1"), ("NCAAF", "football/college-football"), ("NCAAB", "basketball/mens-college-basketball"),
    ("ATP", "tennis/atp"), ("PGA TOUR", "golf/pga")];
/// Today's scoreboard is asked for again after this long.
pub const TTL: u64 = 90;
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Team { pub name: String, pub abbr: String, pub logo: String, pub score: String, pub win: bool, pub mine: bool, pub color: u32, pub record: String }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Game {
    pub id: String, pub league: String, pub state: String, pub detail: String, pub start: i64,
    pub teams: Vec<Team>, pub leaders: Vec<String>, pub networks: Vec<String>, pub name: String,
    /// live: the last play or the down; before: where it is played
    pub note: String, pub league_logo: String,
}

impl Game {
    pub fn live(&self) -> bool { self.state == "in" }
    pub fn mine(&self) -> bool { self.teams.iter().any(|t| t.mine) }
    pub fn board(&self) -> bool { !self.leaders.is_empty() || self.teams.len() < 2 }
}

/// A team's colour for its bar and the scoreboard wash: ESPN's `color`, or `alternateColor` when the first is too
/// dark to see on the page; grey when neither is usable.
pub fn tint(color: &str, alt: &str) -> u32 {
    let rgb = |h: &str| u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6);
    let luma = |c: u32| (2 * (c >> 16 & 255) + 5 * (c >> 8 & 255) + (c & 255)) / 8;
    [rgb(color), rgb(alt)].into_iter().flatten().find(|c| luma(*c) >= 28).unwrap_or(0x5B6676)
}

/// One ESPN scoreboard into games. `mine` = my teams (sports-teams.json names).
pub fn parse(v: &Value, league: &str, mine: &[String]) -> Vec<Game> {
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let logos = v["leagues"][0]["logos"].as_array().cloned().unwrap_or_default();
    // the league's mark for dark pages when ESPN has one
    let league_logo = logos.iter().find(|l| l["rel"].as_array().is_some_and(|r| r.iter().any(|x| x == "dark"))).or(logos.first()).map(|l| s(l, "href")).unwrap_or_default();
    let mut out = vec![];
    for ev in v["events"].as_array().into_iter().flatten() {
        let st = &ev["status"]["type"];
        if s(st, "name").contains("POSTPONED") || s(st, "name").contains("CANCEL") { continue; }
        let comps = ev["competitions"].as_array().cloned().unwrap_or_default();
        let comp = if league == "UFC" { comps.last() } else { comps.first() }.cloned().unwrap_or(Value::Null);
        let cs = comp["competitors"].as_array().cloned().unwrap_or_default();
        let board = cs.len() > 2 || matches!(league, "F1" | "PGA TOUR");
        let start = chrono::NaiveDateTime::parse_from_str(&s(ev, "date").chars().take(16).collect::<String>(), "%Y-%m-%dT%H:%M").map(|d| d.and_utc().timestamp()).unwrap_or(0);
        let mut g = Game { id: s(ev, "id"), league: league.into(), state: s(st, "state"), detail: [s(st, "shortDetail"), s(st, "description")].into_iter().find(|x| !x.is_empty()).unwrap_or_default(), start, name: s(ev, "shortName"), league_logo: league_logo.clone(), ..Default::default() };
        g.networks = comp["broadcasts"].as_array().into_iter().flatten().flat_map(|b| b["names"].as_array().cloned().unwrap_or_default()).filter_map(|n| n.as_str().map(String::from)).collect();
        let sit = &comp["situation"];
        g.note = if g.live() { [s(sit, "downDistanceText"), s(&sit["lastPlay"], "text")].into_iter().map(|x| x.trim().to_string()).find(|x| !x.is_empty()).unwrap_or_default() }
            else { s(&comp["venue"], "fullName") };
        if board {
            let mut ls: Vec<(i64, String)> = cs.iter().map(|c| {
                let a = if c["athlete"].is_object() { &c["athlete"] } else { &c["team"] };
                let name = [s(a, "shortName"), s(a, "displayName")].into_iter().find(|x| !x.is_empty()).unwrap_or_default();
                // golf carries the score to par; a race has none
                (c["order"].as_i64().unwrap_or(999), match c["score"].as_str() { Some(sc) if !sc.is_empty() && !name.is_empty() => format!("{name}   {sc}"), _ => name })
            }).filter(|x| !x.1.is_empty()).collect();
            ls.sort_by_key(|x| x.0);
            g.leaders = ls.into_iter().take(5).map(|x| x.1).collect();
            g.name = s(ev, "name");
        } else {
            for c in &cs {
                let t = &c["team"];
                let name = Some(s(t, "shortDisplayName")).filter(|x| !x.is_empty()).unwrap_or_else(|| s(t, "displayName"));
                let full = s(t, "displayName");
                let logo = [s(t, "logoDark"), s(t, "logo")].into_iter().find(|x| !x.is_empty()).or_else(|| t["logos"][0]["href"].as_str().map(String::from)).unwrap_or_default();
                let mine = mine.iter().any(|m| store::norm(m) == store::norm(&full) || store::norm(m) == store::norm(&name));
                let record = c["records"].as_array().into_iter().flatten().find(|r| r["type"] == "total").or(c["records"].get(0)).map(|r| s(r, "summary")).unwrap_or_default();
                let tm = Team { name, abbr: s(t, "abbreviation"), logo, score: s(c, "score"), win: c["winner"].as_bool().unwrap_or(false), mine,
                                color: tint(&s(t, "color"), &s(t, "alternateColor")), record };
                // away team first, like a scoreboard reads ("A at B")
                if s(c, "homeAway") == "home" { g.teams.push(tm) } else { g.teams.insert(0, tm) }
            }
        }
        out.push(g);
    }
    out
}

/// Network as ESPN names it -> the official app on this box that carries it (no cable apps here).
pub fn watch_on(networks: &[String]) -> Option<&'static Service> {
    const MAP: &[(&str, &str)] = &[("peacock", "peacock"), ("nbc", "peacock"), ("prime", "prime"), ("amazon", "prime"), ("apple", "appletv"),
        ("paramount", "paramount"), ("cbs", "paramount"), ("netflix", "netflix"), ("tnt", "max"), ("tbs", "max"), ("trutv", "max"), ("max", "max"), ("youtube", "youtube")];
    networks.iter().find_map(|n| { let l = n.to_lowercase(); MAP.iter().find(|(k, _)| l.contains(k)).and_then(|(_, id)| data::service(id)) })
}

/// A free channel in the Live guide that shows this game: ESPN's network name against the guide's channel names.
/// Only pairs that are the same channel (never "NBA TV" for "The NBA Channel").
pub fn on_channel<'a>(networks: &[String], chans: &'a [crate::live::Chan]) -> Option<&'a crate::live::Chan> {
    const MAP: &[(&str, &str)] = &[("golazo", "golazo"), ("cbs sports hq", "cbs sports hq"), ("roku sports", "roku sports channel"), ("roku channel", "roku sports channel"),
        ("draftkings", "draftkings"), ("ocho", "espn8"), ("bein sports xtra", "bein sports xtra"), ("fox soccer plus", "fox soccer plus"), ("fifa+", "fifa+")];
    networks.iter().find_map(|n| {
        let l = n.to_lowercase();
        let want = MAP.iter().find(|(k, _)| l.contains(k))?.1;
        chans.iter().find(|c| c.name.to_lowercase().contains(want) && crate::live::stream(c).is_some())
    })
}

/// One of ESPN's own clips for a game (the recap, then the plays).
#[derive(Clone, Debug, PartialEq)]
pub struct Clip { pub title: String, pub url: String, pub secs: u32 }

/// ESPN's game summary -> its clips, the game highlights first. Only https files on ESPN's own hosts.
pub fn parse_clips(v: &Value) -> Vec<Clip> {
    let ok = |u: &str| u.strip_prefix("https://").and_then(|r| r.split(['/', '?', '#']).next()).is_some_and(|h| !h.contains(['@', ':'])
        && ["espn.com", "espncdn.com", "akamaized.net", "dssott.com"].iter().any(|d| h == *d || h.ends_with(&format!(".{d}"))));
    let mut out: Vec<Clip> = v["videos"].as_array().into_iter().flatten().filter_map(|x| {
        let src = &x["links"]["source"];
        let url = [src["HD"]["href"].as_str(), src["href"].as_str(), src["HLS"]["href"].as_str()].into_iter().flatten().find(|u| ok(u))?;
        Some(Clip { title: x["headline"].as_str().unwrap_or("Highlights").trim().to_string(), url: url.to_string(), secs: x["duration"].as_u64().unwrap_or(0) as u32 })
    }).collect();
    // the recap leads (stable: the plays keep ESPN's order)
    out.sort_by_key(|c| !c.title.to_lowercase().contains("highlights"));
    out.truncate(30);
    out
}

/// A game's clips from ESPN (network; empty when there are none or it does not answer).
pub fn clips(league: &str, id: &str) -> Vec<Clip> {
    let Some(path) = LEAGUES.iter().find(|l| l.0 == league).map(|l| l.1) else { return vec![] };
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) { return vec![] }
    let url = format!("https://site.api.espn.com/apis/site/v2/sports/{path}/summary?event={id}");
    ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).build().get(&url).call().ok().and_then(|r| r.into_string().ok())
        .and_then(|b| serde_json::from_str::<Value>(&b).ok()).map(|v| parse_clips(&v)).unwrap_or_default()
}

/// Leagues worth asking often: a game is on, or starts within a quarter of an hour (or started and ESPN has not said so yet).
pub fn hot(games: &[Game], t: i64) -> Vec<String> {
    let mut v: Vec<String> = games.iter().filter(|g| g.live() || (g.state == "pre" && g.start - t < 900 && t - g.start < 4 * 3600)).map(|g| g.league.clone()).collect();
    v.sort(); v.dedup();
    v
}

/// Games whose score moved between two fetches (their ids): what the page ticks.
pub fn scored(old: &[Game], new: &[Game]) -> Vec<String> {
    new.iter().filter(|g| old.iter().find(|o| o.id == g.id).is_some_and(|o| o.teams.len() == g.teams.len()
        && o.teams.iter().zip(&g.teams).any(|(a, b)| a.score != b.score && !b.score.is_empty()))).map(|g| g.id.clone()).collect()
}

/// The date `offset` days from the one `t` falls on. By the calendar, not by 24-hour steps: the days the clocks
/// change are 23 and 25 hours long.
pub fn day_of<Z: chrono::TimeZone>(d: chrono::DateTime<Z>, offset: i64) -> String {
    let date = d.naive_local().date();
    let step = chrono::Days::new(offset.unsigned_abs());
    if offset < 0 { date.checked_sub_days(step) } else { date.checked_add_days(step) }.map(|d| d.format("%Y%m%d").to_string()).unwrap_or_default()
}
pub fn day(t: i64, offset: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| day_of(d, offset)).unwrap_or_default()
}
pub fn local_day(t: i64) -> String { day(t, 0) }
pub fn rank(league: &str) -> usize { LEAGUES.iter().position(|l| l.0 == league).unwrap_or(LEAGUES.len()) }

/// Games for a tab: 0 live now, 1 today, 2 tomorrow, 3 results (yesterday and today's finals, newest first).
pub fn pick(games: &[Game], tab: usize, league: Option<&str>, t: i64) -> Vec<Game> {
    let (y, d, m) = (day(t, -1), day(t, 0), day(t, 1));
    let mut v: Vec<Game> = games.iter().filter(|g| league.map_or(true, |l| g.league == l)).filter(|g| match tab {
        0 => g.live(),
        1 => local_day(g.start) == d,
        2 => local_day(g.start) == m,
        _ => g.state == "post" && (local_day(g.start) == y || local_day(g.start) == d),
    }).cloned().collect();
    if tab == 3 { v.sort_by_key(|g| std::cmp::Reverse(g.start)); }
    else { v.sort_by_key(|g| (!g.live(), !g.mine(), g.state == "post", g.start)); }
    v
}

/// The page's shelves, top to bottom; empty ones are left out. Live: my teams first, then by league. My teams: their
/// games that are not live (those lead Live now). Later today and Tomorrow by start time. Final: newest first.
pub fn shelves(games: &[Game], league: Option<&str>, t: i64) -> Vec<(&'static str, Vec<Game>)> {
    let mut live = pick(games, 0, league, t);
    live.sort_by_key(|g| (!g.mine(), rank(&g.league), g.start));
    let mut mine: Vec<Game> = games.iter().filter(|g| g.mine() && !g.live() && league.map_or(true, |l| g.league == l)).cloned().collect();
    mine.sort_by_key(|g| (g.state == "post", if g.state == "post" { -g.start } else { g.start }));
    let pre = |tab| pick(games, tab, league, t).into_iter().filter(|g| g.state == "pre").collect::<Vec<_>>();
    [("Live now", live), ("My teams", mine), ("Later today", pre(1)), ("Tomorrow", pre(2)), ("Final", pick(games, 3, league, t))]
        .into_iter().filter(|s| !s.1.is_empty()).collect()
}

/// The game for the scoreboard on top: a live one before an upcoming one before a result; among those my team's,
/// then one an app on this box carries, then two teams before a field, then the bigger league, then the soonest
/// (for results: the latest).
pub fn featured(games: &[Game]) -> Option<&Game> {
    games.iter().min_by_key(|g| {
        let state = match g.state.as_str() { "in" => 0, "pre" => 1, _ => 2 };
        (state, !g.mine(), watch_on(&g.networks).is_none(), g.board(), rank(&g.league), if state == 2 { -g.start } else { g.start })
    })
}

/// (yesterday's results barely move, today is live, tomorrow's schedule is settled) -> seconds a cached day stays fresh
pub fn ttl(offset: i64) -> u64 { match offset { 0 => TTL, _ => 3600 } }
pub fn cache_file(dir: &Path, path: &str, day: &str) -> PathBuf { dir.join(format!("espn-{}-{day}.json", path.replace('/', "_"))) }

/// One league's scoreboard for one day: the fresh cache, else the network, else whatever the cache still holds.
pub fn board(dir: &Path, path: &str, day: &str, max_age: u64, net: bool) -> Option<Value> {
    let file = cache_file(dir, path, day);
    let cached = || std::fs::read_to_string(&file).ok().and_then(|j| serde_json::from_str::<Value>(&j).ok());
    let fresh = std::fs::metadata(&file).ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).is_some_and(|a| a.as_secs() < max_age);
    if fresh || !net { return cached(); }
    // one day per request: ESPN refuses date ranges for most leagues ("Failed to get events endpoint")
    let url = format!("https://site.api.espn.com/apis/site/v2/sports/{path}/scoreboard?dates={day}&limit=200");
    let got = ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).build().get(&url).call().ok().and_then(|r| r.into_string().ok())
        .and_then(|body| Some((serde_json::from_str::<Value>(&body).ok().filter(|v| v["events"].is_array())?, body)));
    let Some((v, body)) = got else { return cached() };
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, &body).is_ok() { let _ = std::fs::rename(&tmp, &file); }
    Some(v)
}

/// Every league's games for yesterday..tomorrow. `net` false = the disk cache only (tests, screenshots).
pub fn fetch(dir: &Path, net: bool, mine: &[String]) -> Vec<Game> {
    let t = now();
    let _ = std::fs::create_dir_all(dir);
    if net {
        // days that have passed are never read again
        for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = f.metadata().ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).is_some_and(|a| a.as_secs() > 3 * 86_400);
            if old && f.file_name().to_string_lossy().starts_with("espn-") { let _ = std::fs::remove_file(f.path()); }
        }
    }
    let jobs: Vec<_> = LEAGUES.iter().map(|(label, path)| {
        let (dir, mine) = (dir.to_path_buf(), mine.to_vec());
        std::thread::spawn(move || {
            let mut out: Vec<Game> = vec![];
            for off in -1..=1 {
                let Some(v) = board(&dir, path, &day(t, off), ttl(off), net) else { continue };
                for g in parse(&v, label, &mine) { if !out.iter().any(|x| x.id == g.id) { out.push(g) } }
            }
            out
        })
    }).collect();
    jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
}

/// The quick tick while games are on: only `leagues`, only today's board (and yesterday's before 4 am, where a late
/// game still lives), straight from the network. Put onto the full list with `merge`.
pub fn fetch_today(dir: &Path, mine: &[String], leagues: &[String]) -> Vec<Game> {
    use chrono::{TimeZone, Timelike};
    let t = now();
    let late = chrono::Local.timestamp_opt(t, 0).single().is_some_and(|d| d.hour() < 4);
    let jobs: Vec<_> = LEAGUES.iter().filter(|l| leagues.iter().any(|x| x == l.0)).map(|(label, path)| {
        let (dir, mine) = (dir.to_path_buf(), mine.to_vec());
        std::thread::spawn(move || {
            let mut out: Vec<Game> = vec![];
            for off in if late { -1..=0 } else { 0..=0 } {
                let Some(v) = board(&dir, path, &day(t, off), 15, true) else { continue };
                for g in parse(&v, label, &mine) { if !out.iter().any(|x| x.id == g.id) { out.push(g) } }
            }
            out
        })
    }).collect();
    jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
}

/// Fresh games onto the list: each replaces the one with its id (a new one is added).
pub fn merge(games: &mut Vec<Game>, fresh: Vec<Game>) {
    for g in fresh {
        match games.iter_mut().find(|x| x.id == g.id && x.league == g.league) { Some(x) => *x = g, None => games.push(g) }
    }
}

pub fn my_teams(db: &Path) -> Vec<String> {
    rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok().and_then(|c| {
        let mut q = c.prepare("SELECT json FROM raw WHERE profile_id=1 AND file='sports-teams.json'").ok()?;
        let v: Vec<String> = q.query_map([], |r| r.get::<_, String>(0)).ok()?.flatten()
            .filter_map(|j| serde_json::from_str::<Value>(&j).ok()).filter_map(|v| v["name"].as_str().map(String::from)).collect();
        Some(v)
    }).unwrap_or_default()
}


#[cfg(test)]
mod day_tests {
    use chrono::TimeZone;
    #[test]
    fn days_step_by_the_calendar() {
        let east = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        // 11:30 PM the evening the clocks go back
        let d = east.with_ymd_and_hms(2026, 11, 1, 23, 30, 0).unwrap();
        assert_eq!([-1, 0, 1].map(|o| super::day_of(d, o)), ["20261031", "20261101", "20261102"]);
        // the same moment is already the next day in London: the viewer's zone decides
        assert_eq!(super::day_of(d.with_timezone(&chrono::Utc), 0), "20261102");
    }
}
