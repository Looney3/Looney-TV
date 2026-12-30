//! The TV player's entry (tv.looney.web, JNI in crates/dl/src/jni_api.rs): request JSON -> response JSON, plus the cache
//! that lets Play join a prewarm still resolving and keeps late passes for the player's invisible failover.
//!
//! Request: the launcher's `#looney=` shape (crates/core data.rs site_sources: title, season, episode, kind "video"|"anime",
//! year, runtime ...; numbers or strings) plus the TV's extras: tmdb, step_ms, probe_ms, health {site: 0-100},
//! skip [site], dec {mime: [max w, max h]} (absent = decode everything), peek (answer from the cache only, never start).
//! Response: {streams: [{url, fmt, headers{}, label, site, lang, audio_lang, subs[url], intro, outro, width, height, bw,
//! source_type, variant, floor_h, floor_bps, score}], fresh, settled, steps {site: ok} (once settled), ms, why[], error}.
use crate::manifest::VIDEO_MIMES;
use crate::{resolve_with, Kind, Opts, Stream, Want};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// the CDN links are signed for days; 10 min keeps well inside
const TTL: Duration = Duration::from_secs(600);
/// titles browsed once and never played must not pile up for the life of the process
const MAX: usize = 24;

#[derive(Default)]
struct St {
    done: bool,
    settled: bool,
    streams: Vec<Stream>,
    late: Vec<Stream>,
    why: Vec<String>,
    steps: Vec<String>,
    ms: u64,
    err: String,
    late_done: bool,
    on_settled: Option<Box<dyn FnOnce(String) + Send>>,
}
struct Entry {
    at: Instant,
    st: Mutex<St>,
    cv: Condvar,
}
impl Entry {
    /// failed or empty is never served again
    fn dead(&self) -> bool {
        let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        st.done && st.streams.is_empty()
    }
    /// The steps' verdicts once nothing more can land: a step is ok when a pass came from it (vidvault, vixsrc ride the cinevu step).
    fn steps_json(st: &St) -> Value {
        let all: Vec<&Stream> = st.streams.iter().chain(&st.late).collect();
        let ok = |step: &str| all.iter().any(|s| s.site == step || step == "cinevu" && (s.site == "vidvault" || s.site == "vixsrc"));
        Value::Object(st.steps.iter().map(|s| (s.clone(), Value::Bool(ok(s)))).collect())
    }
    fn settle(&self) {
        let (cb, msg) = {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            if st.settled {
                return;
            }
            st.settled = true;
            (st.on_settled.take(), json!({"steps": Self::steps_json(&st), "ms": st.ms}).to_string())
        };
        if let Some(cb) = cb {
            cb(msg);
        }
    }
}

fn cache() -> &'static Mutex<Vec<(String, Arc<Entry>)>> {
    static C: OnceLock<Mutex<Vec<(String, Arc<Entry>)>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn num(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str()?.trim().parse::<f64>().ok().map(|f| f as i64)).unwrap_or(0)
}
fn text(v: &Value) -> String {
    match v { Value::String(s) => s.trim().to_string(), Value::Number(n) => n.to_string(), _ => String::new() }
}

/// The request as resolve_with reads it, and its cache key (title|kind|s|e, the kind normalised the same way).
pub fn parse(req: &Value) -> (Want, Opts, String) {
    let title = text(&req["title"]);
    let (s, e) = (num(&req["season"]).max(0), num(&req["episode"]).max(0));
    let kind = text(&req["kind"]);
    let anime = kind == "anime";
    // the launcher sends "video" for movies and shows alike: with S/E it is a show, without either may be (both are searched)
    let k = if anime { "anime".to_string() } else if kind.is_empty() || kind == "video" { if s > 0 || e > 0 { "show".into() } else { String::new() } } else { kind };
    let year = text(&req["year"]).chars().filter(char::is_ascii_digit).collect::<String>();
    let mut w = Want::new(&title, match k.as_str() { "anime" => Kind::Anime, "show" | "tv" => Kind::Show, _ => Kind::Movie });
    w.year = year.get(..4).and_then(|y| y.parse().ok()).filter(|y| *y > 0);
    (w.season, w.episode) = (s, if anime { e.max(1) } else { e });
    let mut o = Opts {
        tmdb: text(&req["tmdb"]),
        any_kind: k.is_empty(),
        runtime_min: num(&req["runtime"]).clamp(0, 100_000) as u32,
        step_ms: num(&req["step_ms"]).clamp(0, 60_000) as u64,
        probe_ms: num(&req["probe_ms"]).clamp(0, 30_000) as u64,
        skip: req["skip"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        ..Default::default()
    };
    if let Some(h) = req["health"].as_object() {
        o.health = h.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect();
    }
    if let Some(d) = req["dec"].as_object() {
        let mut dev = [(0u32, 0u32); 5];
        for (i, m) in VIDEO_MIMES.iter().enumerate() {
            let n = |j: usize| d.get(*m).map_or(0, |a| num(&a[j]).clamp(0, u32::MAX as i64) as u32);
            dev[i] = (n(0), n(1));
        }
        o.dev = Some(dev);
    }
    let key = format!("{}|{}|{}|{}", title.to_lowercase(), k, s, w.episode);
    (w, o, key)
}

fn stream_json(s: &Stream) -> Value {
    let span = |x: Option<(f64, f64)>| x.map_or(Value::Null, |(a, b)| json!([a, b]));
    json!({
        "url": s.url,
        "fmt": match s.format { crate::Format::Hls => "hls", crate::Format::Dash => "dash", crate::Format::Mp4 => "mp4", crate::Format::Mkv => "mkv" },
        "headers": Value::Object(s.headers.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<Map<_, _>>()),
        "label": s.source, "site": s.site, "lang": s.lang, "audio_lang": s.audio_lang,
        "subs": s.subs.iter().map(|x| x.url.clone()).collect::<Vec<_>>(),
        "intro": span(s.intro), "outro": span(s.outro),
        "width": s.width, "height": s.height, "bw": s.bitrate, "source_type": s.source_type, "variant": s.variant,
        "floor_h": s.floor_height, "floor_bps": s.floor_bitrate, "score": s.score,
    })
}
fn answer(e: &Entry, fresh: bool) -> String {
    let st = e.st.lock().unwrap_or_else(|e| e.into_inner());
    let mut v = json!({
        "streams": st.streams.iter().chain(&st.late).map(stream_json).collect::<Vec<_>>(),
        "fresh": fresh, "settled": st.settled, "ms": st.ms, "why": st.why, "error": st.err,
    });
    if st.settled {
        v["steps"] = Entry::steps_json(&st);
    }
    v.to_string()
}

/// Blocking: call off the UI thread. Served from the cache (TTL), or joins a resolve already running for the same request.
/// `on_first`: the first candidate went to the probe (fresh resolves only). `on_settled`: {"steps": {site: ok}, "ms"} once
/// nothing more can land, for the caller that ran the resolve (the TV books site health with it).
pub fn resolve_json(req: &str, on_first: Option<Arc<dyn Fn() + Send + Sync>>, on_settled: Option<Box<dyn FnOnce(String) + Send>>) -> String {
    let Ok(v) = serde_json::from_str::<Value>(req) else { return json!({"streams": [], "error": "bad request"}).to_string() };
    let (w, mut o, key) = parse(&v);
    let (entry, fresh) = {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|(_, e)| e.at.elapsed() < TTL && !e.dead());
        match c.iter().position(|(k, _)| *k == key) {
            Some(i) => {
                let hit = c.remove(i);
                let e = hit.1.clone();
                c.push(hit); // most recent last
                (e, false)
            }
            None if v["peek"].as_bool() == Some(true) => return json!({"streams": [], "fresh": false, "settled": true}).to_string(),
            None => {
                let e = Arc::new(Entry { at: Instant::now(), st: Mutex::new(St { on_settled, ..Default::default() }), cv: Condvar::new() });
                c.push((key, e.clone()));
                if c.len() > MAX {
                    c.remove(0);
                }
                (e, true)
            }
        }
    };
    if !fresh {
        if v["peek"].as_bool() != Some(true) {
            let mut st = entry.st.lock().unwrap_or_else(|e| e.into_inner());
            while !st.done {
                st = entry.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
        return answer(&entry, false);
    }
    o.on_first = on_first;
    let late = entry.clone();
    o.on_late = Some(Arc::new(move |s: Option<Stream>| {
        let mut st = late.st.lock().unwrap_or_else(|e| e.into_inner());
        match s {
            Some(s) => st.late.push(s),
            None if st.done => {
                drop(st);
                late.settle();
            }
            None => st.late_done = true, // landed before resolve_with returned: settled below
        }
    }));
    // a panic must still mark the entry done: a later Play of the same title waits on it
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resolve_with(&w, &o)));
    let settle_now = {
        let mut st = entry.st.lock().unwrap_or_else(|e| e.into_inner());
        let early = match r {
            Ok(Ok(r)) => {
                (st.streams, st.why, st.steps, st.ms) = (r.streams, r.why, r.steps, r.ms);
                r.early
            }
            Ok(Err(e)) => {
                st.err = e.to_string();
                false
            }
            Err(_) => {
                st.err = "resolver failed".into();
                false
            }
        };
        st.done = true;
        !early || st.late_done
    };
    entry.cv.notify_all();
    if settle_now {
        entry.settle(); // nothing more will land
    }
    answer(&entry, true)
}

/// The episode after S`s`E`e` by the season sizes (`counts[i]` = episodes in season i + 1): the next one, the next season's
/// first at a season's end, None after the last episode of the last season. Unknown sizes: E + 1.
pub fn next_after(counts: Option<&[i64]>, s: i64, e: i64) -> Option<(i64, i64)> {
    let Some(c) = counts.filter(|c| s >= 1 && (s as usize) <= c.len() && c[s as usize - 1] > 0) else { return Some((s, e + 1)) };
    if e < c[s as usize - 1] { return Some((s, e + 1)) }
    c.iter().enumerate().skip(s as usize).find(|(_, n)| **n > 0).map(|(i, _)| (i as i64 + 1, 1))
}

/// Up Next for the TV's player: the request of the episode playing -> {"season", "episode"} of the one to play next, or
/// {"end": true} after a show's last episode. Shows ask TMDB's season sizes (cinevu details: two quick requests); anime asks
/// AniList (each season is a title of its own there: the sequel chain). Blocking.
pub fn next_json(req: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(req) else { return json!({"error": "bad request"}).to_string() };
    let (w, o, _) = parse(&v);
    let (s, e) = (w.season, w.episode);
    // anime: past AniList's last episode of this season, the next season's first (the resolver finds it under this title or
    // as a title of its own) or the end
    if w.kind == Kind::Anime {
        let sn = s.max(1);
        if let Some((_, more)) = crate::sites::season_len(&w.title, sn).filter(|x| x.0 > 0 && e >= x.0) {
            return if more { json!({"season": sn + 1, "episode": 1}) } else { json!({"end": true}) }.to_string();
        }
    }
    let counts = (w.kind == Kind::Show && s >= 1).then(|| {
        let id = Some(o.tmdb.clone()).filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
            .or_else(|| crate::sites::cinevu_find(&w.title, &w.year.map(|y| y.to_string()).unwrap_or_default(), "show").map(|x| x.1))?;
        crate::sites::season_counts(&crate::sites::details("tv", &id))
    }).flatten();
    match next_after(counts.as_deref(), s, e) {
        Some((s, e)) => json!({"season": s, "episode": e}),
        None => json!({"end": true}),
    }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_next_crosses_seasons_and_stops_at_the_end() {
        let c = [12, 10, 0, 8];
        assert_eq!(next_after(Some(&c), 1, 3), Some((1, 4)));
        assert_eq!(next_after(Some(&c), 1, 12), Some((2, 1)), "the season finale goes on to the next season");
        assert_eq!(next_after(Some(&c), 2, 10), Some((4, 1)), "an empty season is skipped");
        assert_eq!(next_after(Some(&c), 4, 8), None, "the show's last episode");
        assert_eq!(next_after(None, 1, 12), Some((1, 13)), "sizes unknown: E + 1");
        assert_eq!(next_after(Some(&c), 7, 1), Some((7, 2)), "a season the sizes do not know: E + 1");
    }

    /// What crates/core data.rs site_sources puts after `#looney=` (a show episode), plus what the TV's shim adds.
    fn launcher_show() -> Value {
        json!({"title": "Seinfeld", "season": 1, "episode": 3, "site": "Some Site", "kind": "video", "type": "show", "year": "1989",
            "runtime": 22, "at": 0.0, "poster": "https://image.tmdb.org/t/p/w342/x.jpg", "backdrop": "", "accent": "#335577",
            "sites": [{"name": "Some Site", "search": "https://site.example/search?q=Seinfeld", "kind": "video", "login": false}]})
    }

    #[test]
    fn launcher_request_shape() {
        let (w, o, key) = parse(&launcher_show());
        assert_eq!((w.title.as_str(), w.kind, w.season, w.episode, w.year), ("Seinfeld", Kind::Show, 1, 3, Some(1989)));
        assert_eq!((o.runtime_min, o.any_kind, o.dev.is_none()), (22, false, true));
        assert_eq!(key, "seinfeld|show|1|3");
        // a movie: "video" with no S/E searches movies and shows (the Java resolver did the same); strings work as numbers
        let (w, o, key) = parse(&json!({"title": "Heat", "season": "0", "episode": "0", "kind": "video", "type": "movie", "year": "1995", "runtime": "170"}));
        assert_eq!((w.kind, w.season, w.episode, o.any_kind, o.runtime_min), (Kind::Movie, 0, 0, true, 170));
        assert_eq!(key, "heat||0|0");
        // anime: episode 0 means 1, the dub is required
        let (w, _, key) = parse(&json!({"title": "Classroom of the Elite", "season": 1, "episode": 0, "kind": "anime", "year": ""}));
        assert_eq!((w.kind, w.episode, w.dub, w.year), (Kind::Anime, 1, true, None));
        assert_eq!(key, "classroom of the elite|anime|1|1");
        // the TV's extras
        let (_, o, _) = parse(&json!({"title": "x", "kind": "movie", "tmdb": "949", "step_ms": 7000, "probe_ms": 3500,
            "health": {"cinevu": 55.5}, "skip": ["animewave"], "dec": {"video/avc": [1920, 1088], "video/hevc": [3840, 2160]}}));
        assert_eq!((o.tmdb.as_str(), o.step_ms, o.probe_ms, o.health["cinevu"], o.skip.as_slice()), ("949", 7000, 3500, 55.5, &["animewave".to_string()][..]));
        assert_eq!(o.dev.unwrap(), [(1920, 1088), (3840, 2160), (0, 0), (0, 0), (0, 0)]);
    }

    #[test]
    fn cache_never_serves_a_failure_and_peek_never_starts() {
        let peek = json!({"title": "never asked", "season": 1, "episode": 1, "kind": "video", "peek": true}).to_string();
        let v: Value = serde_json::from_str(&resolve_json(&peek, None, None)).unwrap();
        assert_eq!(v["streams"].as_array().unwrap().len(), 0);
        assert!(cache().lock().unwrap().iter().all(|(k, _)| k != "never asked|show|1|1"), "peek started nothing");
        // no title: fails at once (no network); the caller still hears it settled, and the failure is not served again
        let got = Arc::new(Mutex::new(String::new()));
        let g = got.clone();
        let bad = json!({"title": "  ", "kind": "video"}).to_string();
        let v: Value = serde_json::from_str(&resolve_json(&bad, None, Some(Box::new(move |m| *g.lock().unwrap() = m)))).unwrap();
        assert_eq!((v["error"].as_str().unwrap(), v["fresh"].as_bool(), v["settled"].as_bool()), ("no title given", Some(true), Some(true)));
        assert_eq!(serde_json::from_str::<Value>(&got.lock().unwrap()).unwrap()["steps"], json!({}));
        let v: Value = serde_json::from_str(&resolve_json(&bad, None, None)).unwrap();
        assert_eq!(v["fresh"].as_bool(), Some(true), "an empty result is resolved again, not served from the cache");
        assert_eq!(serde_json::from_str::<Value>(&resolve_json("{nope", None, None)).unwrap()["error"], "bad request");
    }

    /// Live: the launcher's request for Seinfeld S1E3 (vidvault MKV only) through the TV's JSON entry, then served from the cache.
    /// `cargo test -p resolve --lib tv_json_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn tv_json_live() {
        let mut r = launcher_show();
        r["step_ms"] = json!(7000);
        r["probe_ms"] = json!(3500);
        r["dec"] = json!({"video/avc": [1920, 1088], "video/hevc": [3840, 2160], "video/x-vnd.on2.vp9": [3840, 2160]}); // an X96-like box
        let firsts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = firsts.clone();
        let t = Instant::now();
        let v: Value = serde_json::from_str(&resolve_json(&r.to_string(), Some(Arc::new(move || { f.fetch_add(1, std::sync::atomic::Ordering::Relaxed); })), None)).unwrap();
        let l = v["streams"].as_array().unwrap();
        eprintln!("{} streams in {:?}: {}", l.len(), t.elapsed(), serde_json::to_string_pretty(&l.first()).unwrap());
        assert!(!l.is_empty(), "{v}");
        assert!(t.elapsed() < Duration::from_millis(7000 + 3500 + 1500), "inside the TV's 12 s budget");
        assert_eq!(firsts.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(l[0]["url"].as_str().unwrap().starts_with("https://") && l[0]["headers"]["Referer"].is_string());
        let again: Value = serde_json::from_str(&resolve_json(&r.to_string(), None, None)).unwrap();
        assert_eq!((again["fresh"].as_bool(), again["streams"][0]["url"].clone()), (Some(false), l[0]["url"].clone()));
    }
}
