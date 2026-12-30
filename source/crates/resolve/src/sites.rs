//! The backbones: cinevu (movies/TV) and the anikoto / aniwave anime engines, plus the embed extractors.
use crate::gate::{self, Cand, GWant};
use crate::util::*;
use crate::Sub;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const TIMEOUT: u64 = 5000;
const CV_TIMEOUT: u64 = 10_000;
const CV_GRACE: Duration = Duration::from_millis(2000);
pub const CINEVU: &str = "https://cinevu.icu";
const CV_API: &str = "https://api.cinevu.icu";
/// every provider cinevu's own embed page lists (solis, aether, vale added 2026-12-10: gucci/prada/celine alone left ~40 % of the catalog with no stream)
/// 2026-12-19: the embed page still lists these six with the same API (only gucci gets format=json/audio); solis, aether, vale
/// answer a bare Cloudflare 502 for every title, prada 502s for most shows. Kept: they are what the page asks and may come back.
const CV_SOURCES: [&str; 6] = ["gucci", "solis", "aether", "prada", "celine", "vale"];
const CV_EMB: &str = "https://embed.cinevu.icu/";
// both moved in Nov 2026 (anikototv.to -> .bz, aniwaves.ru -> .tv); live() follows the 301 once, so the next move costs one hop
// 2026-12-19: aniwaves.tv lapsed (a registrar parking page, 200 with no redirect, so live() can't see the move); the site is
// animewave.to now (aniwave.cz 301s there), same engine and routes
pub const ANIME_SITES: [&str; 2] = ["https://anikototv.bz", "https://animewave.to"];
/// vidvault: TMDB id -> English 1080p/720p MKV files (has shows cinevu's providers lack: Seinfeld, House). The CDN 403s without this Referer.
const VV: &str = "https://vidvault.to/";
/// vixsrc: TMDB id -> plain HLS (standard AES-128 EXT-X-KEY segments, English + Italian audio, English subs), <= 720p.
/// Has what the others lack (Smallville S1E3, 2026-12-19). The token is bound to the asking IP: the device resolves for itself.
const VX: &str = "https://vixsrc.to/";
const VX_HOLD: Duration = Duration::from_millis(3000);

fn log(what: &str, e: &anyhow::Error) {
    if std::env::var_os("RESOLVE_DEBUG").is_some() {
        eprintln!("resolve {what}: {e}");
    }
}
fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}
fn result_html(d: &Value) -> String {
    match &d["result"] {
        Value::Object(o) => o.get("html").and_then(Value::as_str).unwrap_or("").to_string(),
        Value::Null => String::new(),
        Value::String(x) => x.clone(),
        x => x.to_string(),
    }
}
fn span_obj(j: &Value) -> Option<(f64, f64)> {
    let end = j["end"].as_f64().unwrap_or(0.0);
    (end > 0.0).then(|| (j["start"].as_f64().unwrap_or(0.0), end))
}
fn span_arr(a: &Value) -> Option<(f64, f64)> {
    let a = a.as_array().filter(|a| a.len() == 2)?;
    let e = a[1].as_f64().unwrap_or(0.0);
    (e > 0.0).then(|| (a[0].as_f64().unwrap_or(0.0), e))
}

/// New candidate with the headers the CDN needs (what mpv must send).
pub fn mk(url: &str, referer: &str, fmt: &str) -> Cand {
    let fmt = match fmt.to_lowercase().as_str() {
        "dash" | "mpd" => "dash".to_string(),
        "mp4" => "mp4".to_string(),
        "mkv" | "matroska" => "mkv".to_string(),
        "hls" | "m3u8" => "hls".to_string(),
        _ if url.contains(".mpd") => "dash".into(),
        _ if rx!(r"\.mp4(\?|$)").is_match(url) => "mp4".into(),
        _ if rx!(r"\.mkv(\?|$)").is_match(url) => "mkv".into(),
        _ => "hls".into(),
    };
    let mut headers = vec![("User-Agent".to_string(), UA.to_string())];
    if !referer.is_empty() {
        headers.push(("Referer".into(), referer.into()));
        headers.push(("Origin".into(), origin(referer)));
    }
    Cand { url: url.into(), source_type: gate::source_type(url).into(), fmt, headers, segments: -1, ..Default::default() }
}

// ================================================================================================ embeds
fn embed(url: &str, referer: &str, depth: u32) -> Result<Vec<Cand>> {
    let path = path_of(url);
    if host(url).contains("megaplay") || rx!(r"^/(videojs/)?stream/s-\d+/").is_match(&path) {
        return megaplay(url, referer);
    }
    if rx!(r"^/(e|d)/\w+").is_match(&path) {
        let d = dood(url, referer)?;
        if !d.is_empty() {
            return Ok(d);
        }
    }
    generic(url, referer, depth)
}

/// megaplay.buzz/stream/s-2/<id>/<dub|sub> -> getSources (plain, or AES-CBC "enc") -> master.m3u8 (+ intro/outro, English subs).
fn megaplay(url: &str, referer: &str) -> Result<Vec<Cand>> {
    let page = get(url, Some(referer), false, TIMEOUT, None)?;
    let Some(m) = rx!(r#"data-id="(\d+)""#).captures(&page) else { return Ok(vec![]) };
    let o = origin(url);
    let d = jget(&format!("{o}/stream/getSources?id={}", &m[1]), Some(url), true, TIMEOUT)?;
    let mut files: Vec<String> = vec![];
    match &d["sources"] {
        Value::Object(_) => files.push(s(&d["sources"], "file")),
        Value::Array(a) => files.extend(a.iter().filter(|x| x.is_object()).map(|x| s(x, "file"))),
        _ if !s(&d, "enc").is_empty() => {
            let pt = aes_cbc_decrypt(&mega_key(), MEGA_IV, &b64url(&s(&d, "enc"))?)?;
            files.push(s(&serde_json::from_slice::<Value>(&pt)?, "file"));
        }
        _ => {}
    }
    let mut subs = vec![];
    for t in d["tracks"].as_array().into_iter().flatten() {
        let (label, file) = (s(t, "label"), s(t, "file"));
        if s(t, "kind") == "captions" && re("(?i)eng").is_match(&format!("{label}{file}")) {
            subs.push(Sub { lang: "en".into(), label, url: file });
        }
    }
    Ok(files
        .into_iter()
        .filter(|f| f.starts_with("http"))
        .map(|f| {
            let mut c = mk(&f, &format!("{o}/"), "");
            c.label = "megaplay".into();
            c.subs = subs.clone();
            c.intro = span_obj(&d["intro"]);
            c.outro = span_obj(&d["outro"]);
            c
        })
        .collect())
}

/// dood-family (/e/<id> page with /pass_md5/): base + 10 random chars + ?token=&expiry= (mp4).
fn dood(url: &str, referer: &str) -> Result<Vec<Cand>> {
    let page = get(url, Some(referer), false, TIMEOUT, None)?;
    let Some(m) = rx!(r#"/pass_md5/[^'"]+"#).find(&page) else { return Ok(vec![]) };
    let o = origin(url);
    let base = get(&format!("{o}{}", m.as_str()), Some(url), false, TIMEOUT, None)?.trim().to_string();
    if !base.starts_with("http") {
        return Ok(vec![]);
    }
    let tok = m.as_str().rsplit('/').next().unwrap_or("");
    let abc = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let mut x = now.as_nanos() as u64 | 1;
    let rnd: String = (0..10).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; abc[(x % 62) as usize] as char }).collect();
    let mut c = mk(&format!("{base}{rnd}?token={tok}&expiry={}", now.as_millis()), &format!("{o}/"), "mp4");
    c.label = "dood".into();
    Ok(vec![c])
}

/// Any page: a bare media URL in the HTML / unpacked JS, else follow its iframes (2 levels).
fn generic(url: &str, referer: &str, depth: u32) -> Result<Vec<Cand>> {
    let page = get(url, Some(referer), false, TIMEOUT, None)?;
    let mut out: Vec<Cand> = media_urls(&page).iter().map(|u| { let mut c = mk(u, url, ""); c.label = host(url); c }).collect();
    if !out.is_empty() || depth >= 2 {
        return Ok(out);
    }
    for f in rx!(r#"(?s)<iframe[^>]+src="([^"]+)""#).captures_iter(&page).take(3) {
        let fu = join(url, &unescape(&f[1]));
        match embed(&fu, url, depth + 1) {
            Ok(v) => out.extend(v),
            Err(e) => log(&format!("iframe {}", host(&fu)), &e),
        }
    }
    Ok(out)
}

// ================================================================================================ cinevu (movies + TV)
fn cjget(url: &str, referer: &str, timeout: u64) -> Result<Value> {
    match get(url, Some(referer), false, timeout, None) {
        Ok(t) => return Ok(serde_json::from_str(&t)?),
        Err(e) if e.to_string().starts_with("HTTP 4") => return Err(e),
        Err(_) => {} // one retry on a timeout / 5xx / reset
    }
    std::thread::sleep(Duration::from_millis(400));
    Ok(serde_json::from_str(&get(url, Some(referer), false, timeout, None)?)?)
}

/// -> (type, tmdb id) via cinevu's own TMDB search; exact/near title (+year) wins; every phrasing x type asked at once.
pub fn cinevu_find(title: &str, year: &str, kind: &str) -> Option<(String, String)> {
    let types: &[&str] = match kind { "show" => &["tv"], "movie" => &["movie"], _ => &["movie", "tv"] };
    let (tx, rx) = mpsc::channel();
    let mut n = 0;
    for q in queries(title) {
        for t in types {
            n += 1;
            let (tx, q, t) = (tx.clone(), q.clone(), t.to_string());
            std::thread::spawn(move || {
                let r = get(&format!("{CINEVU}/api/search?query={}&type={t}&page=1", urlenc(&q)), None, false, TIMEOUT, None)
                    .or_else(|_| { std::thread::sleep(Duration::from_millis(400)); get(&format!("{CINEVU}/api/search?query={}&type={t}&page=1", urlenc(&q)), None, false, TIMEOUT, None) })
                    .ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
                let _ = tx.send((q, t, r));
            });
        }
    }
    let end = Instant::now() + Duration::from_secs(12);
    let (mut best, mut pick) = (-1.0f64, None);
    for _ in 0..n {
        let Ok((q, t, r)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) else { break };
        let Some(res) = r.and_then(|r| r["results"].as_array().cloned()) else { continue };
        for (i, x) in res.iter().take(10).enumerate() {
            let name = s(x, "title");
            let ty = x["type"].as_str().unwrap_or(&t).to_string();
            let Some(sc) = cinevu_score(title, &q, year, &name, &s(x, "date"), ty == "movie").map(|c| c - i as f64 * 0.01) else { continue };
            if sc > best {
                best = sc;
                pick = Some((ty, x["id"].as_i64().unwrap_or(0).to_string()));
            }
        }
    }
    pick
}

/// How well a search hit is the title asked for, None = it is not. The same rule as the TV's Resolver.cinevuScore.
fn cinevu_score(title: &str, query: &str, year: &str, name: &str, date: &str, movie: bool) -> Option<f64> {
    // a hit that only fits half the title ("Ready or Not" for "Ready or Not 2: Here I Come") is second to one that fits it all
    let sim = similar(title, name).max(0.9 * similar(query, name));
    let num = |y: &str| y.get(..4).and_then(|y| y.parse::<i32>().ok());
    let off = num(year).zip(num(date)).map(|(a, b)| (a - b).abs());
    if movie && off.is_some_and(|o| o > 2) { return None; } // another film of that name: the next source is better than the wrong film
    // (release years differ by one between countries: Team America 2004 / 2005)
    (sim >= 0.85 || sim >= 0.6 && off == Some(0)).then(|| sim * 3.0 + match off { Some(0) => 2.0, Some(1) => 1.5, _ => 0.0 })
}

#[test]
fn the_film_asked_for_wins() {
    let sc = |t: &str, q: &str, y: &str, n: &str, d: &str| cinevu_score(t, q, y, n, d, true).unwrap_or(-1.0);
    let r = "Ready or Not 2: Here I Come";
    assert!(sc(r, r, "2026", r, "2026-03-01") > sc(r, "Ready or Not 2", "2026", "Ready or Not", "2026-01-01"));
    let t = "Team America: World Police";
    assert!(sc(t, t, "2005", t, "2004-10-11") > sc(t, "Team America", "2005", "Team America: Building the World", "2005-05-17"));
    assert!(sc("Ex Machina", "Ex Machina", "2015", "Ex Machina", "2015-01-21") > sc("Ex Machina", "Ex Machina", "2015", "Appleseed: Ex Machina", "2007-10-19"));
    assert_eq!(sc("The Changeling", "The Changeling", "2023", "The Changeling", "1980-03-28"), -1.0, "another film of that name");
    assert!(sc("Heat", "Heat", "", "Heat", "1995-12-15") > 0.0, "no year known: the name decides");
}

/// gucci (DASH, English audio asked for TV), prada and celine (HLS), vidvault (MKV) and vixsrc (HLS) at once; the first answer gives the others a grace.
/// Each answer goes to `sink` the moment it lands (the race probes it while the others are still out). vixsrc is the fallback:
/// it answers first but tops out at 720p, so it is held until every other source has answered, or VX_HOLD has passed; the ranking (score) then picks.
fn cinevu_streams(typ: &str, tid: &str, se: i64, ep: i64, sink: &mut dyn FnMut(Vec<Cand>)) {
    let path = if typ == "tv" { format!("{typ}/{tid}/{}/{}", se.max(1), ep.max(1)) } else { format!("{typ}/{tid}") };
    let (tx, rx) = mpsc::channel();
    for src in CV_SOURCES {
        let (tx, path, typ) = (tx.clone(), path.clone(), typ.to_string());
        std::thread::spawn(move || { let _ = tx.send((false, cinevu_one(src, &typ, &path))); });
    }
    let (t2, p2) = (tx.clone(), path.clone());
    std::thread::spawn(move || { let _ = t2.send((false, vidvault(&p2))); }); // same TMDB path, same race and grace
    let (t3, p3) = (tx.clone(), path.clone());
    std::thread::spawn(move || { let _ = t3.send((true, vixsrc(&p3))); });
    drop(tx);
    let t0 = Instant::now();
    let hold = t0 + VX_HOLD;
    let (mut first, mut held, mut left): (Option<Instant>, Option<Vec<Cand>>, usize) = (None, None, CV_SOURCES.len() + 1);
    loop {
        let mut until = first.map_or(t0 + Duration::from_millis(2 * CV_TIMEOUT + 3000), |f| f + CV_GRACE);
        if held.is_some() {
            until = until.min(hold);
        }
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((true, l)) => held = Some(l),
            Ok((false, l)) => {
                left -= 1;
                if !l.is_empty() {
                    first.get_or_insert_with(Instant::now);
                    sink(l);
                }
            }
            Err(_) if held.is_none() || Instant::now() < hold => break, // the grace ran out / all in (a held vixsrc goes below)
            Err(_) => {}
        }
        if held.is_some() && (left == 0 || Instant::now() >= hold) {
            let l = held.take().unwrap_or_default();
            if !l.is_empty() {
                first.get_or_insert_with(Instant::now);
                sink(l);
            }
        }
    }
    if let Some(l) = held.filter(|l| !l.is_empty()) {
        sink(l);
    }
}

fn cinevu_one(src: &str, typ: &str, path: &str) -> Vec<Cand> {
    let u = format!("{CV_API}/api/{path}{}?source={src}&format=json", if src == "gucci" { "/" } else { "" });
    let gucci_tv = src == "gucci" && typ == "tv";
    let d = match cjget(&format!("{u}{}", if gucci_tv { "&audio=english" } else { "" }), CV_EMB, CV_TIMEOUT) {
        Ok(d) => d,
        Err(e) if !gucci_tv => { log(&format!("cinevu {src}"), &e); return vec![] }
        Err(_) => match get(&format!("{u}&audio=original"), Some(CV_EMB), false, CV_TIMEOUT, None).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            Some(d) => d, // no English track for this episode: original audio
            None => return vec![],
        },
    };
    let lang = s(&d, "language");
    if src == "celine" && re("(?i)viet|thuy").is_match(&lang) {
        return vec![]; // Vietnamese hard-sub / voice-over
    }
    let url = s(&d, "url");
    if url.is_empty() {
        return vec![];
    }
    let mut c = mk(&url, CV_EMB, &s(&d, "format"));
    c.label = format!("cinevu {src}");
    c.lang = d["audio"].as_str().map(str::to_string).unwrap_or(lang);
    c.site = "cinevu".into();
    if c.lang.to_lowercase().starts_with("en") {
        c.audio_langs.push("en".into());
    }
    for x in d["subtitles"].as_array().into_iter().flatten() {
        let code = s(x, "language_code");
        if code.starts_with("en") && !s(x, "url").is_empty() {
            let label = [s(x, "label"), s(x, "language")].into_iter().find(|l| !l.is_empty()).unwrap_or_else(|| "English".into());
            c.subs.push(Sub { lang: code, label, url: s(x, "url") });
        }
    }
    vec![c]
}

/// vidvault.to/api/{movie/<id> | tv/<id>/<s>/<e>} -> {"files":[{quality, language, size, url}]}. The language field is TMDB's
/// spoken-languages list (Inception: "Japanese. French."), not the audio: the MKV probe reads the real track languages.
fn vidvault(path: &str) -> Vec<Cand> {
    let d = match cjget(&format!("{VV}api/{path}"), VV, CV_TIMEOUT) {
        Ok(d) => d,
        Err(e) => { log("vidvault", &e); return vec![] }
    };
    d["files"].as_array().into_iter().flatten().take(2).filter(|f| s(f, "url").starts_with("https://")).map(|f| {
        let mut c = mk(&s(f, "url"), VV, "mkv");
        c.label = format!("vidvault {}", s(f, "quality")).trim().to_string();
        c.site = "vidvault".into();
        c
    }).collect()
}

/// vixsrc.to/api/<path> -> {"src": "/embed/<id>?token&expires&t=<b64 title>&d=<b64 "S1:E3 Hothead">"} -> the embed page's
/// window.streams (active one) + window.masterPlaylist.params -> master.m3u8, exactly as the page's own plain player script
/// builds it (3 requests, no decryption). The "d" episode tag becomes the candidate's name: the gate's wrong-episode check reads it.
fn vixsrc(path: &str) -> Vec<Cand> {
    let page = format!("{VX}{path}");
    let r = (|| -> Result<Option<Cand>> {
        let src = s(&cjget(&format!("{VX}api/{path}"), &page, CV_TIMEOUT)?, "src");
        if !src.starts_with("/embed/") {
            return Ok(None);
        }
        let emb = join(VX, &src);
        let Some(url) = vixsrc_master(&get(&emb, Some(&page), false, TIMEOUT, None)?) else { return Ok(None) };
        let mut c = mk(&url, VX, "hls");
        c.label = "vixsrc".into();
        c.site = "vixsrc".into();
        c.name = vixsrc_episode(&src);
        Ok(Some(c))
    })();
    match r {
        Ok(c) => c.into_iter().collect(),
        Err(e) => { log("vixsrc", &e); vec![] }
    }
}
/// The embed page -> the master playlist URL: active stream (else masterPlaylist.url) + every non-empty param + lang=en.
fn vixsrc_master(page: &str) -> Option<String> {
    let streams: Value = rx!(r"window\.streams\s*=\s*(\[.*?\]);").captures(page).and_then(|m| serde_json::from_str(&m[1]).ok()).unwrap_or(Value::Null);
    let active = streams.as_array().into_iter().flatten().find(|x| x["active"].as_bool() == Some(true)).map(|x| s(x, "url"));
    let mp = &page[page.find("window.masterPlaylist")?..];
    let mut url = active.filter(|u| u.starts_with("https://")).or_else(|| rx!(r"url:\s*'(https://[^']+)'").captures(mp).map(|m| m[1].to_string()))?;
    let params = &mp[..mp.find('}').unwrap_or(mp.len())];
    for p in rx!(r"'(\w+)':\s*'([^']*)'").captures_iter(params).filter(|p| !p[2].is_empty()) {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&format!("{}={}", &p[1], urlenc(&p[2])));
    }
    url.push_str(if url.contains('?') { "&lang=en" } else { "?lang=en" });
    Some(url)
}
/// The embed src's "d" (base64 "S1:E3 Hothead") as "S1E3 Hothead"; "" for a movie or when absent.
fn vixsrc_episode(src: &str) -> String {
    let Some(d) = rx!(r"[?&]d=([^&]+)").captures(src) else { return String::new() };
    let d = d[1].replace("%3D", "=").replace("%2B", "+").replace("%2F", "/");
    let t = b64url(&d).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    rx!(r"(?i)\bS(\d+):E(\d+)").replace(&t, "S${1}E${2}").into_owned()
}

#[test]
fn vixsrc_parse() {
    let page = r#"window.video = { id: '318719', filename: '', timestamps: [], };
        window.streams = [{"name":"Server1","active":true,"url":"https:\/\/vixsrc.to\/playlist\/318719?cf=1"},{"name":"Server2","active":false,"url":"https:\/\/vixsrc.to\/playlist\/318719?cf=0"}];
        window.masterPlaylist = { params: { 'token': '3322bac4', 'expires': '1802923138', 'asn': '', }, url: 'https://vixsrc.to/playlist/318719', }
        window.canPlayFHD = false"#;
    assert_eq!(vixsrc_master(page).unwrap(), "https://vixsrc.to/playlist/318719?cf=1&token=3322bac4&expires=1802923138&lang=en");
    let bare = page.replace(r#""active":true"#, r#""active":false"#);
    assert_eq!(vixsrc_master(&bare).unwrap(), "https://vixsrc.to/playlist/318719?token=3322bac4&expires=1802923138&lang=en");
    assert_eq!(vixsrc_master("<html>gone</html>"), None);
    let src = "/embed/318719?token=9c&t=U21hbGx2aWxsZQ%3D%3D&expires=1&lang=en&skin=vixsrc&d=UzE6RTMgSG90aGVhZA%3D%3D";
    assert_eq!(vixsrc_episode(src), "S1E3 Hothead");
    assert!(gate::wrong_episode(&vixsrc_episode(src), 1, 4).is_some(), "the tag names another episode: rejected");
    assert!(gate::wrong_episode(&vixsrc_episode(src), 1, 3).is_none());
    assert_eq!(vixsrc_episode("/embed/1?token=x"), "");
}

/// cinevu's TMDB details: runtime (s), original language, per-season episode counts.
pub fn details(typ: &str, id: &str) -> Value {
    get(&format!("{CINEVU}/api/details?type={typ}&id={id}"), None, false, TIMEOUT, None).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}
fn fill(w: &mut GWant, typ: &str, d: &Value) {
    if typ == "movie" && d["runtime"].as_i64().unwrap_or(0) > 0 {
        w.runtime = d["runtime"].as_f64().unwrap_or(0.0) * 60.0;
        w.exact_runtime = true;
    }
    let rt = d["episode_run_time"][0].as_f64().unwrap_or(0.0);
    if typ == "tv" && rt > 0.0 && w.runtime == 0.0 {
        w.runtime = rt * 60.0; // a series average: only the 60 % / 90 s floors use it
    }
    if w.original_lang.is_empty() {
        w.original_lang = s(d, "original_language");
    }
}
pub(crate) fn season_counts(d: &Value) -> Option<Vec<i64>> {
    let a = d["seasons"].as_array()?;
    let max = a.iter().map(|x| x["season_number"].as_i64().unwrap_or(0)).max().unwrap_or(0).max(0) as usize;
    let mut c = vec![0i64; max];
    for x in a {
        let sn = x["season_number"].as_i64().unwrap_or(0);
        if sn >= 1 {
            c[sn as usize - 1] = x["episode_count"].as_i64().unwrap_or(0);
        }
    }
    Some(c)
}

/// cinevu streams + its details (in parallel) for one TMDB id. Streams reach `sink` only after the details filled `w`:
/// the gate needs the catalog runtime (a wrong cut must not slip through).
pub fn cinevu(typ: &str, id: &str, se: i64, ep: i64, w: &mut GWant, sink: &mut dyn FnMut(Vec<Cand>, &GWant)) {
    let (tx, rx) = mpsc::channel();
    let (t2, i2) = (typ.to_string(), id.to_string());
    std::thread::spawn(move || { let _ = tx.send(details(&t2, &i2)); });
    let mut filled = false;
    cinevu_streams(typ, id, se, ep, &mut |l| {
        if !filled {
            filled = true;
            if let Ok(d) = rx.recv_timeout(Duration::from_secs(3)) {
                fill(w, typ, &d);
            }
        }
        sink(l, w);
    });
}

// ================================================================================================ anime engines
fn alias_cache() -> &'static Mutex<HashMap<String, (Vec<String>, i64)>> {
    static A: OnceLock<Mutex<HashMap<String, (Vec<String>, i64)>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// The anime's names on AniList (english, romaji, synonyms) and its episode length in minutes (0 unknown).
pub fn aliases(title: &str) -> (Vec<String>, i64) {
    if let Some(v) = alias_cache().lock().unwrap().get(title) {
        return v.clone();
    }
    let mut names = vec![title.to_string()];
    let mut minutes = 0;
    let body = json!({"query": "query($q:String){Media(search:$q,type:ANIME){title{english romaji} synonyms seasonYear duration}}", "variables": {"q": base_title(title)}});
    match get("https://graphql.anilist.co", None, false, TIMEOUT, Some(&body.to_string())).and_then(|t| Ok(serde_json::from_str::<Value>(&t)?)) {
        Ok(d) => {
            let m = &d["data"]["Media"];
            if m.is_object() {
                let (en, ro) = (s(&m["title"], "english"), s(&m["title"], "romaji"));
                if similar(title, &en).max(similar(title, &ro)) >= 0.6 {
                    names.push(en);
                    names.push(ro);
                    minutes = m["duration"].as_i64().unwrap_or(0);
                    names.extend(m["synonyms"].as_array().into_iter().flatten().take(4).filter_map(|x| x.as_str().map(str::to_string)));
                }
            }
        }
        Err(e) => log("anilist", &e),
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| !n.is_empty() && seen.insert(n.clone()));
    alias_cache().lock().unwrap().insert(title.to_string(), (names.clone(), minutes));
    (names, minutes)
}

/// AniList's Media for `title` exactly (normalized english or romaji: never "Quintuplets" for "Quintuplets 2"), or by id.
fn anilist_media(title: Option<&str>, id: i64) -> Option<Value> {
    const F: &str = "id episodes title{english romaji} relations{edges{relationType node{id format status}}}";
    let body = match title {
        Some(t) => json!({"query": format!("query($q:String){{Media(search:$q,type:ANIME){{{F}}}}}"), "variables": {"q": t}}),
        None => json!({"query": format!("query($i:Int){{Media(id:$i,type:ANIME){{{F}}}}}"), "variables": {"i": id}}),
    };
    let d: Value = get("https://graphql.anilist.co", None, false, TIMEOUT, Some(&body.to_string())).ok().and_then(|t| serde_json::from_str(&t).ok())?;
    let m = d["data"]["Media"].clone();
    let me = title.map(norm);
    (m.is_object() && me.is_none_or(|k| norm(&s(&m["title"], "english")) == k || norm(&s(&m["title"], "romaji")) == k)).then_some(m)
}
/// The next TV season (aired or airing) of an AniList Media: its id.
fn sequel_id(m: &Value) -> Option<i64> {
    m["relations"]["edges"].as_array()?.iter().find(|e| {
        e["relationType"] == "SEQUEL" && matches!(e["node"]["format"].as_str(), Some("TV" | "TV_SHORT" | "ONA")) && matches!(e["node"]["status"].as_str(), Some("FINISHED" | "RELEASING"))
    })?["node"]["id"].as_i64()
}
fn media_name(m: &Value) -> Option<String> {
    let en = s(&m["title"], "english");
    Some(if en.is_empty() { s(&m["title"], "romaji") } else { en }).filter(|t| !t.is_empty())
}

/// Season `n` of the anime called `title` on AniList: `title` itself for 1 (exactly), then n - 1 steps along its SEQUEL
/// chain (TV seasons that aired). Cached per (title, n): every anime site's step and Up Next ask.
fn season_media(title: &str, n: i64) -> Option<Value> {
    static C: OnceLock<Mutex<HashMap<(String, i64), Option<Value>>>> = OnceLock::new();
    let c = C.get_or_init(Default::default);
    if let Some(v) = c.lock().unwrap_or_else(|e| e.into_inner()).get(&(title.to_string(), n)) { return v.clone() }
    let r = (|| {
        let mut m = anilist_media(Some(title), 0)?;
        for _ in 1..n.clamp(1, 8) { m = anilist_media(None, sequel_id(&m)?)?; }
        Some(m)
    })();
    c.lock().unwrap_or_else(|e| e.into_inner()).insert((title.to_string(), n), r.clone());
    r
}

/// Season `n` (2+) of an anime that the sites file as a title of its own ("The Quintessential Quintuplets 2").
pub fn season_title(title: &str, n: i64) -> Option<String> {
    if n < 2 { return None }
    season_media(title, n).and_then(|m| media_name(&m))
}

/// Up Next at an anime's season end: season `n`'s episode count, and whether a next season is out.
pub fn season_len(title: &str, n: i64) -> Option<(i64, bool)> {
    let m = season_media(title, n.max(1))?;
    Some((m["episodes"].as_i64()?, sequel_id(&m).is_some()))
}

/// Watch page of the best match against every AniList name (never a different series: "Naruto" is not "Naruto: Shippuden").
pub fn anime_search(base: &str, title: &str, year: &str) -> Option<String> {
    let want = aliases(title).0;
    let mut qs = queries(title);
    qs.extend(want.iter().skip(1).take(2).cloned());
    let (mut best, mut pick) = (-1.0f64, None);
    for q in qs {
        let h = match jget(&format!("{base}/ajax/anime/search?keyword={}", urlenc(&q)), None, true, TIMEOUT) {
            Ok(d) => result_html(&d),
            Err(e) => { log(&format!("anime search {}", host(base)), &e); continue }
        };
        for (i, a) in rx!(r#"(?s)<a[^>]+href="([^"]*/watch/[^"]+)"(.*?)</a>"#).captures_iter(&h).enumerate() {
            let mut names = vec![];
            for n in rx!(r#"(?s)class="name[^"]*"[^>]*>([^<]+)<|data-jp="([^"]+)""#).captures_iter(&a[2]) {
                names.extend((1..=2).filter_map(|k| n.get(k)).filter(|m| !m.as_str().is_empty()).map(|m| unescape(m.as_str())));
            }
            let yes = !year.is_empty() && rx!(r#"<span class="dot">[^<]*?((?:19|20)\d\d)"#).captures(&a[2]).map_or(false, |y| year.starts_with(&y[1]));
            let mut sim = 0.0f64;
            let mut lat = false;
            for nm in &names {
                for w in &want {
                    sim = sim.max(similar(w, nm));
                }
                lat |= later().is_match(nm);
            }
            let sc = sim * 3.0 + if yes { 1.0 } else { 0.0 } - i as f64 * 0.01 - if lat && !later().is_match(title) { 1.5 } else { 0.0 };
            if (sim >= 0.9 || sim >= 0.7 && yes) && sc > best {
                best = sc;
                pick = Some(join(&format!("{base}/"), &unescape(&a[1])));
            }
        }
        if best >= 3.0 {
            break;
        }
    }
    pick
}

/// Season n (>= 2) of this anime on an engine site: the slug must name season n and the show.
pub fn season_url(base: &str, title: &str, n: i64) -> Option<String> {
    let slug = re(&format!(r"(?i)season-?{n}\b|{n}(?:st|nd|rd|th)-season|-s{n}\b|part-?{n}\b"));
    let bt = base_title(title);
    let w: Vec<&str> = bt.split(' ').collect();
    let h = result_html(&jget(&format!("{base}/ajax/anime/search?keyword={}", urlenc(&format!("{bt} Season {n}"))), None, true, TIMEOUT).ok()?);
    rx!(r#"href="([^"]*/watch/[^"]+)""#)
        .captures_iter(&h)
        .map(|m| m[1].to_string())
        .find(|u| slug.is_match(u) && w.iter().take(2).all(|x| u.to_lowercase().contains(x)))
        .map(|u| join(&format!("{base}/"), &u))
}

/// Streams of episode `ep` in the wanted audio: episode list -> server list (dub/sub block) -> each server's embed.
/// `nodub` is set when the episode exists but has no English dub (the error says so).
pub fn anime_streams(watch: &str, ep: i64, dub: bool, nodub: &std::sync::atomic::AtomicBool) -> Result<Vec<Cand>> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out: Vec<Cand> = vec![];
    let base = origin(watch);
    let page = get(watch, None, false, TIMEOUT, None)?;
    let Some(id) = rx!(r#"data-(?:anime-)?id="(\d+)""#).captures(&page) else { return Ok(out) };
    let list = result_html(&jget(&format!("{base}/ajax/episode/list/{}", &id[1]), Some(watch), true, TIMEOUT)?);
    let (mut ids, mut has_dub) = (None, false);
    for a in rx!(r"(?s)<a[^>]*>").find_iter(&list) {
        let a = a.as_str();
        let n = rx!(r#"data-num="([\d.]+)""#).captures(a);
        let i = rx!(r#"data-ids="([^"]+)""#).captures(a);
        if let (Some(n), Some(i)) = (n, i) {
            if n[1].parse::<f64>().map_or(false, |f| f as i64 == ep) {
                ids = Some(unescape(&i[1]));
                has_dub = rx!(r#"data-dub="(\d)""#).captures(a).map_or(true, |d| &d[1] == "1");
                break;
            }
        }
    }
    let Some(ids) = ids else { return Ok(out) };
    if dub && !has_dub {
        nodub.store(true, Relaxed);
        return Ok(out);
    }
    let h = result_html(&jget(&format!("{base}/ajax/server/list?servers={}", urlenc(&ids).replace("%3D", "=").replace("%26", "&")), Some(watch), true, TIMEOUT)?);
    let want = if dub { "dub" } else { "sub" };
    let Some(at) = h.find(&format!("data-type=\"{want}\"")) else {
        if dub { nodub.store(true, Relaxed) }
        return Ok(out);
    };
    let mut block = &h[at..];
    if let Some(n) = rx!(r#"data-type="(\w+)""#).captures_iter(&block[10..]).find(|c| &c[1] != want) {
        block = &block[..10 + n.get(0).unwrap().start()];
    }
    let site = host(&base).split('.').next().unwrap_or("").to_string();
    for l in rx!(r#"data-link-id="([^"]+)"[^>]*>([^<]+)<"#).captures_iter(block).take(4) {
        for p in ["/ajax/server?get=", "/ajax/sources?id="] {
            // anikoto engine / aniwave engine
            let Ok(r) = jget(&format!("{base}{p}{}", &l[1]), Some(watch), true, TIMEOUT) else { continue };
            let res = &r["result"];
            if r["status"].as_i64() != Some(200) || !res.is_object() || s(res, "url").is_empty() {
                continue;
            }
            let (intro, outro) = (span_arr(&res["skip_data"]["intro"]), span_arr(&res["skip_data"]["outro"]));
            match embed(&s(res, "url"), &format!("{base}/"), 0) {
                Ok(v) => {
                    for mut c in v {
                        c.intro = c.intro.or(intro);
                        c.outro = c.outro.or(outro);
                        c.label = format!("{site} {}", l[2].trim());
                        c.lang = want.into();
                        c.site = site.clone();
                        if !out.iter().any(|x| x.url == c.url) {
                            out.push(c);
                        }
                    }
                }
                Err(e) => log(&format!("embed {}", host(&s(res, "url"))), &e),
            }
            break;
        }
    }
    Ok(out)
}

/// Anime season s >= 2 with no own page on the site: the show's page with the absolute episode number (TMDB season counts).
pub fn anime_absolute(base: &str, title: &str, yr: &str, se: i64, ep: i64, dub: bool, nodub: &std::sync::atomic::AtomicBool) -> Result<Vec<Cand>> {
    let Some((_, id)) = cinevu_find(title, "", "show") else { return Ok(vec![]) };
    let abs = gate::absolute(se, ep, season_counts(&details("tv", &id)).as_deref());
    let w = if abs > 0 { anime_search(base, title, yr) } else { None };
    let Some(w) = w else { return Ok(vec![]) };
    anime_streams(&rx!(r"/ep-\d+$").replace(&w, ""), abs, dub, nodub)
}

/// Live, each anime site on its own (the race in resolve() hides a dead second site): search -> watch page -> episode 3 dub streams.
/// `cargo test -p resolve --lib anime_sites_live -- --ignored --nocapture`
#[test]
#[ignore]
fn anime_sites_live() {
    for base in ANIME_SITES {
        let b = live(base);
        let w = anime_search(&b, "Classroom of the Elite", "").unwrap_or_else(|| panic!("{b}: search found nothing"));
        let l = anime_streams(&rx!(r"/ep-\d+$").replace(&w, ""), 3, true, &Default::default()).unwrap_or_else(|e| panic!("{b}: {e}"));
        eprintln!("{b}: {w} -> {} candidates {:?}", l.len(), l.iter().map(|c| c.label.as_str()).collect::<Vec<_>>());
        assert!(!l.is_empty(), "{b}: no episode 3 streams");
    }
}
