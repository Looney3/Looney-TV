//! Title -> ranked direct streams, no web page. Rust port of web/.../resolve/*.java (the X96 TV web player's resolver),
//! Android-free, blocking, std threads only.
//!
//! Backbones: movies/TV via cinevu (TMDB id -> api.cinevu.icu gucci DASH / prada + celine HLS) plus vidvault (same TMDB id ->
//! progressive MKV) and vixsrc (same TMDB id -> HLS); anime via the anikoto
//! engine (ajax/server -> megaplay getSources, plain or AES-CBC "enc") and the aniwave engine. Every stream is probed
//! (manifest / MP4 header) and gated before it is returned: cams dropped, wrong episode rejected, anime English dub only.
mod gate;
mod manifest;
mod sites;
pub mod tv;
mod util;
pub use util::{all_public, public_only};

use anyhow::{bail, Result};
use gate::{Cand, GWant};
use manifest::Dec;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use util::fetch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Show,
    Anime,
}
#[derive(Clone, Debug)]
pub struct Want {
    pub title: String,
    pub kind: Kind,
    pub year: Option<i32>,
    pub season: i64,
    pub episode: i64,
    /// anime: English dub required (default true)
    pub dub: bool,
    /// 0 = no cap
    pub max_height: u32,
}
impl Want {
    pub fn new(title: &str, kind: Kind) -> Want {
        Want { title: title.into(), kind, year: None, season: 1, episode: 1, dub: true, max_height: 0 }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Hls,
    Dash,
    Mp4,
    /// Matroska, one progressive file (mpv and Media3's MatroskaExtractor play it)
    Mkv,
}
#[derive(Clone, Debug)]
pub struct Sub {
    pub lang: String,
    pub label: String,
    pub url: String,
}
#[derive(Clone, Debug)]
pub struct Stream {
    pub url: String,
    pub format: Format,
    /// Referer / Origin / User-Agent the CDN needs, ready for mpv --http-header-fields
    pub headers: Vec<(String, String)>,
    pub height: u32,
    pub bitrate: u64,
    /// "cinevu gucci", "anikototv HD-1" ...
    pub source: String,
    pub dub: bool,
    pub subs: Vec<Sub>,
    pub intro: Option<(f64, f64)>,
    pub outro: Option<(f64, f64)>,
    pub score: i32,
    pub width: u32,
    /// "dub" | "sub" | "original" | a language code | "" (the site's word, corrected by the probe)
    pub lang: String,
    /// the audio rendition to select, by language (HLS/DASH; "" = the default)
    pub audio_lang: String,
    /// "cinevu", "vidvault", "vixsrc", "anikototv" ...: what telemetry books the play under
    pub site: String,
    /// "web-dl" | "bluray" | "webrip" | "hdtv" | "cam" | "unknown"
    pub source_type: String,
    /// the chosen HLS rung's playlist ("" otherwise)
    pub variant: String,
    /// ABR floor: 720 / 1.2 Mbps when such a decodable rung exists, else 0
    pub floor_height: u32,
    pub floor_bitrate: u64,
}

/// What the TV's player adds to a Want. Default = the desktop's behaviour.
#[derive(Clone, Default)]
pub struct Opts {
    /// TMDB id: skips cinevu's title search
    pub tmdb: String,
    /// the kind is unknown (the launcher's "video" with no S/E): cinevu is searched for movies and shows
    pub any_kind: bool,
    /// catalog runtime in minutes (0 unknown): feeds the duration gate
    pub runtime_min: u32,
    /// the backbone budget (0 = STEP_MS) and the probe timeout (0 = PROBE_MS); nothing plays after step + probe + 300 ms
    pub step_ms: u64,
    pub probe_ms: u64,
    /// per-site health 0-100 from the TV's telemetry (missing = 80), and steps to skip (all tried when every one is skipped)
    pub health: HashMap<String, f64>,
    pub skip: Vec<String>,
    /// the device's decoders (manifest::Dec::dev)
    pub dev: Option<[(u32, u32); 5]>,
    /// called once, when the first candidate goes to the probe (the TV shows "Checking the stream")
    pub on_first: Option<Arc<dyn Fn() + Send + Sync>>,
    /// after an early exit: Some(stream) for each pass that lands later (the player's standby), then None when nothing is left
    pub on_late: Option<Arc<dyn Fn(Option<Stream>) + Send + Sync>>,
}

/// resolve_with's answer: the passes best first, every reject reason, and how it ended.
pub struct Resolved {
    pub streams: Vec<Stream>,
    pub why: Vec<String>,
    pub ms: u64,
    /// the backbone steps that ran ("cinevu", "anikototv", ...): what telemetry books
    pub steps: Vec<String>,
    /// a decisive stream ended the wait while steps or probes were still out: Opts::on_late will be called
    pub early: bool,
}

const PROBE_MS: u64 = 5000;
const STEP_MS: u64 = 10_000;
const FIRST_GRACE: Duration = Duration::from_millis(700); // after the first stream clears the gates, a better one this much later still wins
/// The grace when the first pass names no height (a bare media playlist): it may be 360p. prada's came first and beat
/// gucci's 1080p, arriving ~1 s later, on 9 of 45 episodes (2026-12-19 sweep).
const BLIND_GRACE: Duration = Duration::from_millis(2500);
const MAX_PROBES: usize = 8;
const HEALTH: f64 = 80.0; // no telemetry here: a neutral site health

enum Ev {
    StepDone,
    Probed(Box<Cand>),
}

/// Hands candidates to probe threads (at most MAX_PROBES, deduped by URL); results come back on the channel.
struct Sink {
    tx: mpsc::Sender<Ev>,
    pending: Arc<AtomicUsize>,
    seen: Arc<Mutex<HashSet<String>>>,
    dec: Dec,
    nodub: Arc<AtomicBool>,
    probe_ms: u64,
    health: Arc<HashMap<String, f64>>,
    on_first: Option<Arc<dyn Fn() + Send + Sync>>,
    first: AtomicBool,
}
impl Sink {
    fn push(&self, l: Vec<Cand>, w: &GWant) {
        let mut seen = self.seen.lock().unwrap();
        let mut any = false;
        for c in l {
            if seen.len() < MAX_PROBES && seen.insert(c.url.clone()) {
                any = true;
                self.pending.fetch_add(1, Relaxed);
                let (tx, w, dec, ms, health) = (self.tx.clone(), w.clone(), self.dec, self.probe_ms, self.health.clone());
                std::thread::spawn(move || {
                    let mut c = c;
                    probe(&mut c, &w, dec, ms);
                    if c.reject.is_none() {
                        c.reject = gate::reject(&c, &w);
                    }
                    c.score = gate::score(&c, &w, health.get(&c.site).copied().unwrap_or(HEALTH));
                    let _ = tx.send(Ev::Probed(Box::new(c)));
                });
            }
        }
        drop(seen);
        if any && !self.first.swap(true, Relaxed) {
            if let Some(f) = &self.on_first {
                f();
            }
        }
    }
}

fn prefs(w: &GWant) -> Vec<&str> {
    if w.anime || w.original_lang.is_empty() || w.original_lang == "en" { vec!["en"] } else { vec![w.original_lang.as_str(), "en"] }
}

/// The best decodable rung; when the height cap leaves none, the cap is dropped (mpv's ABR still plays it).
fn pick_best<'a>(m: &'a manifest::Master, redo: impl Fn() -> manifest::Master, hold: &'a mut Option<manifest::Master>) -> Option<&'a manifest::Variant> {
    if m.best().is_some() {
        return m.best();
    }
    *hold = Some(redo());
    hold.as_ref().and_then(|m| m.best())
}

/// Measure what the stream really is (manifest / MP4 header), never the site's word. Sets c.reject on a dead/slow stream.
fn probe(c: &mut Cand, w: &GWant, dec: Dec, probe_ms: u64) {
    if let Err(e) = probe_inner(c, w, dec, probe_ms) {
        c.reject = Some(if e.to_string().contains("timed out") { "probe timeout".into() } else { format!("probe {e}") });
    }
}
fn probe_inner(c: &mut Cand, w: &GWant, dec: Dec, probe_ms: u64) -> Result<()> {
    let uncapped = Dec { max_height: 0, ..dec }; // the device's decoders stay when the height cap is dropped
    let rec = |c: &mut Cand, f: &util::Fetched| {
        c.http_code = f.code;
        c.content_type = f.ctype.clone();
    };
    if c.fmt == "mkv" {
        let f = fetch(&c.url, &c.headers, Some("bytes=0-65535"), 65536, probe_ms)?;
        rec(c, &f);
        c.name = f.name.clone();
        c.source_type = gate::source_type(&format!("{} {}", c.source_type, c.name)).into();
        let Some(head) = f.body else { return Ok(()) };
        let mut r = manifest::mkv(&head);
        if let Some(at) = manifest::mkv_missing(&r) {
            if let Some(more) = fetch(&c.url, &c.headers, Some(&format!("bytes={at}-{}", at + 262_143)), 262_144, probe_ms)?.body {
                manifest::mkv_more(&more, &mut r); // Tracks/Info past the head: where the SeekHead points
            }
        }
        if let Some(why) = manifest::mkv_reject(&r, dec) {
            c.reject = Some(why); // a video or audio codec the TV can't decode (DTS / TrueHD only: silent)
        }
        c.parsed = r.ebml && r.video;
        c.no_audio = r.tracks && !r.audio;
        c.duration = r.duration;
        c.width = r.width;
        c.height = r.height;
        if !r.audio_langs.is_empty() {
            c.audio_langs = r.audio_langs; // the tracks, not the site's language field
        }
        if r.duration > 0.0 && f.total > 0 {
            c.bw = (f.total as f64 * 8.0 / r.duration) as u64;
        }
        return Ok(());
    }
    if c.fmt == "mp4" {
        let f = fetch(&c.url, &c.headers, Some("bytes=0-65535"), 65536, probe_ms)?;
        rec(c, &f);
        let Some(head) = f.body else { return Ok(()) };
        let mut r = manifest::mp4(&head);
        if !r.moov {
            if let Some(tail) = fetch(&c.url, &c.headers, Some("bytes=-1048576"), 1_048_576, probe_ms)?.body {
                r = manifest::mp4(&tail); // moov at the end
            }
        }
        c.parsed = r.moov && r.video;
        c.no_audio = r.moov && !r.audio;
        c.duration = r.duration;
        c.width = r.width;
        c.height = r.height;
        return Ok(());
    }
    let f = fetch(&c.url, &c.headers, None, 2_000_000, probe_ms)?; // a manifest is read whole: a cut playlist would look truncated
    rec(c, &f);
    let Some(b) = f.body else { return Ok(()) };
    let txt = String::from_utf8_lossy(&b).into_owned();
    let mut media = txt.clone();
    let apply = |c: &mut Cand, m: &manifest::Master, v: &manifest::Variant| {
        c.width = v.width;
        c.height = v.height;
        c.bw = v.bitrate();
        if m.variants.iter().any(|x| x.decodable && x.eff_height() >= 720 && x.bitrate() >= 1_200_000) {
            (c.floor_h, c.floor_bps) = (720, 1_200_000);
        }
        let langs = m.audio_langs();
        if !langs.is_empty() {
            c.audio_langs = langs;
        }
        c.no_audio = m.no_audio();
        if let Some(a) = m.audio(&v.audio_group, &prefs(w)) {
            c.mono = a.channels == 1;
            c.audio_lang = a.lang.clone();
        }
        if w.anime && !c.audio_langs.is_empty() && !gate::has_en(c) {
            c.lang = "sub".into(); // the container has no English track: not a dub, whatever the site says
        }
    };
    if c.fmt == "dash" {
        if !txt.contains("<MPD") {
            return Ok(());
        }
        let d = manifest::dash(&txt, dec);
        let mut hold = None;
        let Some(best) = pick_best(&d.m, || manifest::dash(&txt, uncapped).m, &mut hold).cloned() else {
            c.reject = Some("no decodable rung".into());
            return Ok(());
        };
        apply(c, hold.as_ref().unwrap_or(&d.m), &best);
        c.duration = d.duration;
        c.parsed = true;
        return Ok(());
    }
    if !txt.trim_start().starts_with("#EXTM3U") {
        return Ok(());
    }
    if manifest::is_master(&txt) {
        let m = manifest::hls(&txt, &c.url, dec);
        let mut hold = None;
        let Some(best) = pick_best(&m, || manifest::hls(&txt, &c.url, uncapped), &mut hold).cloned() else {
            c.reject = Some("no decodable rung".into());
            return Ok(());
        };
        apply(c, hold.as_ref().unwrap_or(&m), &best);
        c.variant = best.uri.clone();
        let Some(mb) = fetch(&best.uri, &c.headers, None, 2_000_000, probe_ms)?.body else {
            c.reject = Some("rung playlist dead".into());
            return Ok(());
        };
        media = String::from_utf8_lossy(&mb).into_owned();
    }
    let (n, d) = manifest::media(&media);
    c.segments = n as i64;
    c.duration = d;
    c.parsed = n > 0;
    Ok(())
}

/// Good enough to stop waiting: cleared every gate, >= 1080p, the audio the spec wants.
fn decisive(c: &Cand, w: &GWant) -> bool {
    c.reject.is_none() && util::eff_h(c.width, c.height) >= 1080 && gate::audio_matched(c, w)
}

/// Probe results as they land: a decisive stream ends the wait at once; any other first pass gives the rest FIRST_GRACE;
/// otherwise until nothing is pending or `hard_end`. Unfinished probes never play. Returns passes (best first) + every reject reason.
fn collect(rx: &mpsc::Receiver<Ev>, steps: &mut usize, pending: &AtomicUsize, w: &GWant, hard_end: Instant) -> (Vec<Cand>, Vec<String>, bool) {
    let (mut ok, mut why) = (vec![], vec![]);
    let (mut until, mut done) = (hard_end, false);
    while *steps > 0 || pending.load(Relaxed) > 0 {
        let ev = if done { rx.try_recv().ok() } else { rx.recv_timeout(until.saturating_duration_since(Instant::now())).ok() };
        match ev {
            None => break,
            Some(Ev::StepDone) => *steps = steps.saturating_sub(1),
            Some(Ev::Probed(c)) => {
                pending.fetch_sub(1, Relaxed);
                if let Some(r) = &c.reject {
                    why.push(format!("{}: {r}", c.label));
                    continue;
                }
                let h = util::eff_h(c.width, c.height);
                // blind (no height) or SD: a 1080p source is often a second behind (Dune Part Two: gucci 480p in 0.9 s,
                // vidvault 1080p at ~1.6 s, 2026-12-20), so these wait the long grace
                let weak = h < 720;
                if decisive(&c, w) {
                    done = true;
                } else if ok.is_empty() || !weak && ok.iter().all(|o: &Cand| util::eff_h(o.width, o.height) < 720) {
                    // the first pass, or the first HD one after blind/SD ones: from here a short grace
                    until = until.min(Instant::now() + if weak { BLIND_GRACE } else { FIRST_GRACE });
                }
                ok.push(*c);
            }
        }
    }
    let mut ok = gate::drop_cams(ok);
    ok.sort_by(|x, y| y.score.cmp(&x.score).then(y.bw.cmp(&x.bw)));
    (ok, why, done)
}

fn to_stream(c: Cand) -> Stream {
    Stream {
        format: match c.fmt.as_str() { "dash" => Format::Dash, "mp4" => Format::Mp4, "mkv" => Format::Mkv, _ => Format::Hls },
        height: c.height.max(0) as u32,
        bitrate: c.bw,
        source: c.label,
        dub: c.lang == "dub",
        url: c.url,
        headers: c.headers,
        subs: c.subs,
        intro: c.intro,
        outro: c.outro,
        score: c.score,
        width: c.width.max(0) as u32,
        lang: c.lang,
        audio_lang: c.audio_lang,
        site: c.site,
        source_type: c.source_type,
        variant: c.variant,
        floor_height: c.floor_h,
        floor_bitrate: c.floor_bps,
    }
}

/// Blocking; call off the UI thread. Best stream first. Err only when nothing playable was found (message in plain words).
pub fn resolve(w: &Want) -> Result<Vec<Stream>> {
    resolve_with(w, &Opts::default()).map(|r| r.streams)
}

/// resolve() with the TV's extras (Opts): catalog runtime, TMDB id, budgets, site health, device decoders, callbacks.
pub fn resolve_with(w: &Want, o: &Opts) -> Result<Resolved> {
    let t0 = Instant::now();
    let anime = w.kind == Kind::Anime;
    let (se, ep) = (w.season.max(0), if anime { w.episode.max(1) } else { w.episode.max(0) });
    let yr = w.year.map(|y| y.to_string()).unwrap_or_default();
    let title = w.title.trim().to_string();
    if title.is_empty() {
        bail!("no title given");
    }
    let mut gw = GWant { season: se, episode: ep, anime, dub_required: anime && w.dub, ..Default::default() };
    if o.runtime_min > 0 {
        gw.runtime = o.runtime_min as f64 * 60.0;
        gw.exact_runtime = w.kind == Kind::Movie && !o.any_kind;
    }
    let probe_ms = if o.probe_ms > 0 { o.probe_ms } else { PROBE_MS };
    let step_ms = if o.step_ms > 0 { o.step_ms } else { STEP_MS };

    let (tx, rx) = mpsc::channel();
    let (pending, nodub) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
    let sink = Arc::new(Sink {
        tx: tx.clone(),
        pending: pending.clone(),
        seen: Default::default(),
        dec: Dec { max_height: w.max_height, dev: o.dev },
        nodub: nodub.clone(),
        probe_ms,
        health: Arc::new(o.health.clone()),
        on_first: o.on_first.clone(),
        first: AtomicBool::new(false),
    });
    let all: Vec<&str> = if anime { sites::ANIME_SITES.to_vec() } else { vec![sites::CINEVU] };
    let id = |b: &str| util::host(b).split('.').next().unwrap_or("").to_string();
    let mut sites: Vec<&str> = all.iter().copied().filter(|b| !o.skip.contains(&id(b))).collect();
    if sites.is_empty() {
        sites = all; // every site is down-ranked: still try them
    }
    let tmdb = o.tmdb.chars().all(|c| c.is_ascii_digit()).then(|| o.tmdb.clone()).filter(|t| !t.is_empty() && !o.any_kind);
    for base in &sites {
        let (sink, tx, base, title, yr, mut gw, tmdb) = (sink.clone(), tx.clone(), base.to_string(), title.clone(), yr.clone(), gw.clone(), tmdb.clone());
        let kind = w.kind;
        let dub = w.dub;
        let cv_kind = if o.any_kind { "" } else if kind == Kind::Movie { "movie" } else { "show" };
        std::thread::spawn(move || {
            let r = (|| -> Result<()> {
                if anime {
                    let b = util::live(&base);
                    let url = if se <= 1 { sites::anime_search(&b, &title, &yr) } else { sites::season_url(&b, &title, se) };
                    let min = sites::aliases(&title).1;
                    if min > 0 && gw.runtime == 0.0 {
                        gw.runtime = min as f64 * 60.0;
                    }
                    let ep_re = regex::Regex::new(r"/ep-\d+$")?;
                    let l = match url {
                        Some(u) => sites::anime_streams(&ep_re.replace(&u, ""), ep, dub, &sink.nodub)?,
                        None if se > 1 => {
                            // numbered straight through (one long page) first; else the season is a title of its own on the
                            // sites ("... 2", "... Season 2"): AniList's sequel chain names it
                            let l = sites::anime_absolute(&b, &title, &yr, se, ep, dub, &sink.nodub).unwrap_or_default();
                            match l.is_empty().then(|| sites::season_title(&title, se)).flatten().and_then(|t| sites::anime_search(&b, &t, "")) {
                                Some(u) => sites::anime_streams(&ep_re.replace(&u, ""), ep, dub, &sink.nodub)?,
                                None => l,
                            }
                        }
                        None => vec![],
                    };
                    sink.push(l, &gw);
                } else if let Some((typ, id)) = tmdb.map(|t| ((if kind == Kind::Movie { "movie" } else { "tv" }).to_string(), t)).or_else(|| sites::cinevu_find(&title, &yr, cv_kind)) {
                    sites::cinevu(&typ, &id, se, ep, &mut gw, &mut |l, w| sink.push(l, w));
                }
                Ok(())
            })();
            if let Err(e) = r {
                if std::env::var_os("RESOLVE_DEBUG").is_some() {
                    eprintln!("resolve step {base}: {e}");
                }
            }
            let _ = tx.send(Ev::StepDone);
        });
    }
    drop(tx);
    // the catalog runtime is only known inside the step, so collect() judges "decisive" on the base want
    let hard_end = t0 + Duration::from_millis(step_ms + probe_ms + 300);
    let mut left = sites.len();
    let (ok, why, decided) = collect(&rx, &mut left, &pending, &gw, hard_end);
    let ms = t0.elapsed().as_millis() as u64;
    let steps: Vec<String> = sites.iter().map(|b| id(b)).collect();
    if ok.is_empty() {
        if nodub.load(Relaxed) {
            bail!("no English dub for \"{title}\" season {se} episode {ep}");
        }
        let what = match w.kind { Kind::Movie => "movie".to_string(), _ => format!("S{:02}E{:02}", se.max(1), ep) };
        let more = if why.is_empty() { String::new() } else { format!(" (rejected: {})", why.iter().take(4).cloned().collect::<Vec<_>>().join("; ")) };
        bail!("nothing playable found for \"{title}\" {what}{more}");
    }
    // after the early exit the rest still land until the hard end: late passes become the player's standby
    let early = decided && (left > 0 || pending.load(Relaxed) > 0) && o.on_late.is_some();
    if let (true, Some(cb)) = (early, o.on_late.clone()) {
        std::thread::spawn(move || {
            while left > 0 || pending.load(Relaxed) > 0 {
                let Ok(ev) = rx.recv_timeout(hard_end.saturating_duration_since(Instant::now())) else { break };
                match ev {
                    Ev::StepDone => left -= 1,
                    Ev::Probed(c) => {
                        pending.fetch_sub(1, Relaxed);
                        if c.reject.is_none() && c.source_type != "cam" {
                            cb(Some(to_stream(*c)));
                        }
                    }
                }
            }
            cb(None);
        });
    }
    Ok(Resolved { streams: ok.into_iter().map(to_stream).collect(), why, ms, steps, early })
}
