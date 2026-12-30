//! The PC's player: mpv for the picture, driven over its JSON IPC (a named pipe), and every control on it the box's own
//! (web/.../Osd.java Pendant OSD, Hud.java loader / Up Next / badge / error card), drawn as an ASS overlay in the box's
//! grid units (1920 wide at 16:9, 1080 high) with the box's fonts (InterLooney: Inter Display + the icon glyphs).
//! Forked from watch-mac/src/player.rs (the Mac keeps its own design); the transport, the state machine and the
//! public-address check come from there.
//!
//! Loader: while the stream is found, mpv shows a still we compose (the backdrop under the box's dim and vignette, the
//! poster at 120,270), so the ASS text sits over it exactly as Hud.drawLoader draws it.
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Write}, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::{Arc, Mutex}, time::{Duration, Instant}};

#[derive(Clone, Debug, Default)]
pub struct Play {
    pub title: String,
    /// Osd eyebrow: "S1 · E5" (caps, accent); movies the year; YouTube the channel
    pub eyebrow: String,
    /// "1080p · DUB · CINEVU" (Osd detail line, the 4 s badge)
    pub detail: String,
    /// the loader's grey meta line ("2010 · English dub")
    pub meta: String,
    pub plot: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub start: f64,
    pub subs: Vec<(String, String)>,
    pub intro: Option<(f64, f64)>,
    /// the end credits (Up Next comes with them)
    pub outro: Option<(f64, f64)>,
    pub accent: [u8; 3],
    pub ytdl: bool,
    pub live: bool,
    /// "S1 · E6" when another one follows (Up Next), else empty
    pub next: String,
    pub poster: String,
    pub backdrop: String,
    /// the My List / Like / Not for me pills (titles only; the box keeps these on the player's side too)
    pub pills: bool,
    /// a channel of a live lineup: Up / Down and numbers change channel (zap.rs)
    pub zap: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Progress { pos: f64, dur: f64 },
    Ended { pos: f64, dur: f64, eof: bool, error: bool },
    Next,
    /// error card: "retry" | "another"
    Action(String),
    /// a channel key on a live lineup: "up" "down" "chup" "chdn" "last" or a digit
    Zap(String),
    /// a pill: ("mylist" | "like" | "dislike", on)
    Pill(String, bool),
    Closed,
    /// after Closed: the sleep timer did it
    Slept,
}

mod ass;
mod osd;
use ass::*;
pub(crate) use ass::lift;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Band { Pills, Timeline, Chain }
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit { None, Disc(usize), Pill(usize), Seek(f64), Err(usize), Menu(usize) }

const CHAIN: [(&str, &str); 5] = [("menu", "Audio & Subtitles"), ("back", "Back 10 Seconds"), ("play", ""), ("fwd", "Forward 10 Seconds"), ("next", "")];
const SPEEDS: [f64; 6] = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
const SLEEP: [&str; 5] = ["Off", "30 min", "60 min", "90 min", "When this ends"];
/// Subtitle size: mpv's sub-scale. Place: sub-pos, the line's foot in % of the height.
const SUB_SIZE: [(&str, f64); 4] = [("Small", 0.8), ("Normal", 1.0), ("Large", 1.3), ("Extra large", 1.6)];
const SUB_POS: [(&str, f64); 4] = [("Bottom", 100.0), ("Raised", 93.0), ("Higher", 85.0), ("Top", 14.0)];
/// Where a subtitle's foot may be at most while the controls (or the Up Next card) are up: above them.
const SUB_OVER_OSD: f64 = 63.0;
const SUB_OVER_CARD: f64 = 72.0;
/// Picture modes: brightness, contrast, saturation, gamma (mpv's -100..100).
const LOOKS: [(&str, [i64; 4]); 4] = [("Standard", [0, 0, 0, 0]), ("Cinema", [0, 0, -3, -8]), ("Vivid", [0, 5, 14, 0]), ("Night", [-5, -14, -5, 0])];
fn look_cmds(i: usize) -> Vec<Value> { ["brightness", "contrast", "saturation", "gamma"].iter().zip(LOOKS[i].1).map(|(k, v)| json!(["set_property", k, v])).collect() }
const ERR: [&str; 4] = ["Try again", "Another source", "Back", "Watch on YouTube"];
/// A picture that has not moved this long (not paused) has stalled; a stream that shows none this long after it was asked for is dead.
const STALL: Duration = Duration::from_secs(20);
const START: Duration = Duration::from_secs(25);
const START_YTDL: Duration = Duration::from_secs(45);
/// A live channel that works is there in 2 to 3 s; surfing should not wait long on a dead one.
const START_LIVE: Duration = Duration::from_secs(12);
/// An mpv that has said nothing on its pipe for this long has hung (it is asked something every second): it is put down.
const HUNG: Duration = Duration::from_secs(8);
/// Back or Stop from a remote when mpv has been silent for this long does not wait for it.
const DEAF: Duration = Duration::from_millis(2500);
/// However often a YouTube play is taken up again, the loader is not on screen longer than this: then it says so.
const LOADER: Duration = Duration::from_secs(30);
/// What the stream panel shows: watched only while it is open.
const INFO: [&str; 16] = ["video-format", "video-params", "container-fps", "hwdec-current", "video-bitrate", "audio-codec-name", "audio-params", "audio-bitrate", "current-ao", "demuxer-cache-duration",
    "frame-drop-count", "decoder-frame-drop-count", "vo-delayed-frame-count", "display-sync-active", "video-target-params", "cache-speed"];

/// One audio or subtitle track of mpv's `track-list`. `lang` is what is remembered for the show.
struct Track { audio: bool, id: i64, name: String, lang: String, on: bool }
fn tracks(v: &Value) -> Vec<Track> {
    let mut n = [0, 0];
    let mut out: Vec<Track> = vec![];
    for t in v.as_array().into_iter().flatten() {
        let audio = match t["type"].as_str() { Some("audio") => true, Some("sub") => false, _ => continue };
        let Some(id) = t["id"].as_i64() else { continue };
        n[audio as usize] += 1;
        let lang = t["lang"].as_str().unwrap_or("").to_lowercase();
        let l = match lang.split(['-', '_']).next().unwrap_or("") {
            "" | "und" => "", "en" | "eng" => "English", "ja" | "jpn" => "Japanese", "es" | "spa" => "Spanish", "fr" | "fra" | "fre" => "French", "de" | "deu" | "ger" => "German",
            "it" | "ita" => "Italian", "pt" | "por" => "Portuguese", "ko" | "kor" => "Korean", "zh" | "zho" | "chi" => "Chinese", "ar" | "ara" => "Arabic", "ru" | "rus" => "Russian", "hi" | "hin" => "Hindi", _ => lang.as_str() };
        let title = t["title"].as_str().unwrap_or("").trim();
        let on = t["selected"].as_bool().unwrap_or(false);
        // YouTube: "251-18 - audio only (English (US) original (default), medium)", once per language and quality
        if let Some(x) = title.split_once("audio only (").map(|x| x.1.rsplit_once(',').map_or(x.1.trim_end_matches(')'), |y| y.0).replace(" original", "").replace(" (default)", "")) {
            match out.iter_mut().find(|o| o.audio && o.lang == x) { Some(o) => if on { o.on = true; o.id = id; }, None => out.push(Track { audio, id, name: ellip(&x, 13.0, 330.0), lang: x, on }) }
            continue;
        }
        let name = match (title, l) { ("", "") => format!("Track {}", n[audio as usize]), ("", l) => l.into(), (t, "") => t.into(), (t, l) if t.eq_ignore_ascii_case(&lang) || t.to_lowercase().contains(&l.to_lowercase()) => if t.eq_ignore_ascii_case(&lang) { l.into() } else { t.into() }, (t, l) => format!("{l} \u{b7} {t}") };
        out.push(Track { audio, id, lang: if l.is_empty() { name.clone() } else { l.into() }, name: ellip(&name, 13.0, 330.0), on });
    }
    out
}

/// The opening ("Opening", "OP", "Intro") or the end credits by the file's own chapters: from..to.
fn chapter_span(ch: &[(f64, String)], dur: f64, credits: bool) -> Option<(f64, f64)> {
    ch.iter().enumerate().find_map(|(i, (a, t))| {
        let t = t.trim().to_lowercase(); let b = ch.get(i + 1).map_or(dur, |c| c.0);
        let named = if credits { t == "ed" || t == "outro" || t.starts_with("ending") || t.starts_with("ed ") || (t.contains("credits") && !t.contains("opening")) }
            else { t == "op" || t == "intro" || t.starts_with("op ") || t.starts_with("opening") || t.starts_with("intro ") || t == "title sequence" };
        let place = if credits { *a > dur * 0.6 } else { *a < dur * 0.4 && (10.0..200.0).contains(&(b - a)) };
        (named && place && b > *a).then_some((*a, b))
    })
}

/// Seconds per press while an arrow is held: `n` presses came one after another.
fn step(n: u32, dur: f64) -> f64 { let s: f64 = match n { 0..=5 => 10.0, 6..=15 => 20.0, 16..=30 => 40.0, _ => 80.0 }; s.min((dur / 40.0).max(10.0)) }

/// What the user chose, kept beside the store (player.json): how pictures and subtitles look, and each show's languages.
#[derive(Default)]
struct Prefs { file: Option<PathBuf>, v: Value }
impl Prefs {
    fn read(file: PathBuf) -> Prefs { let v = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({})); Prefs { file: Some(file), v } }
    fn idx(&self, k: &str, n: usize, or: usize) -> usize { self.v[k].as_u64().map(|x| x as usize).filter(|x| *x < n).unwrap_or(or) }
    fn lang(&self, show: &str, k: &str) -> Option<String> { self.v["shows"][show][k].as_str().map(String::from) }
    fn save(&self) {
        let Some(f) = &self.file else { return };
        let t = f.with_extension("json.new");
        if let Err(e) = std::fs::write(&t, self.v.to_string()).and_then(|_| std::fs::rename(&t, f)) { eprintln!("player: choices not saved: {e}"); }
    }
    fn set(&mut self, k: &str, x: Value) { if !self.v.is_object() { self.v = json!({}); } self.v[k] = x; self.save(); }
    fn set_lang(&mut self, show: &str, k: &str, x: &str) {
        if show.is_empty() { return; }
        if !self.v.is_object() { self.v = json!({}); }
        self.v["shows"][show][k] = x.into(); self.v["shows"][show]["at"] = chrono::Local::now().timestamp().into();
        // the 500 shows chosen for last
        if let Some(m) = self.v["shows"].as_object_mut() { while m.len() > 500 { let Some(old) = m.iter().min_by_key(|(_, v)| v["at"].as_i64().unwrap_or(0)).map(|x| x.0.clone()) else { break }; m.remove(&old); } }
        self.save();
    }
}

/// Seeking with the arrows: the playhead goes to `to` at once, mpv follows when the presses pause.
#[derive(Clone, Copy)]
struct Scrub { to: f64, sent: f64, n: u32, dir: i64, at: Instant }

/// How far each layer has faded in (0..1).
#[derive(Clone, Copy, Default, PartialEq)]
struct Fades { osd: f64, menu: f64, info: f64, load: f64, next: f64, note: f64 }

#[derive(Default)]
struct St {
    play: Play,
    stage: String,
    step: usize,
    /// the loader still is what mpv shows (not the stream)
    still: bool,
    /// the stream's picture is up
    loaded: bool,
    pos: f64, dur: f64, paused: bool,
    w: f64, h: f64, mx: f64, my: f64,
    /// full screen: the pointer is hidden, so where it is means nothing (a click is OK, moving it does nothing)
    fs: bool,
    /// the display's size, and when it last changed (the receiver goes from 1080p to 720p and back)
    dw: f64, dh: f64, unfit: Option<Instant>, refits: u32, back_to_fs: bool, display_at: Option<Instant>,
    fps: f64,
    shown_at: Option<Instant>,
    paused_at: Option<Instant>,
    band: Option<Band>,
    focus: usize,
    pill_on: [bool; 3],
    error: Option<String>,
    /// the launcher has another source for this title (the card offers it)
    another: bool,
    /// YouTube asked for a pause: the card offers its own page instead
    watch: bool,
    err_focus: usize,
    toast: Option<(String, Instant)>,
    badge_at: Option<Instant>,
    upnext_off: bool,
    next_sent: bool,
    intro_done: bool,
    /// where the end credits were entered: Up Next counts from there
    credits_at: Option<f64>,
    chapters: Vec<(f64, String)>,
    drawn: String,
    last_report: Option<Instant>,
    closed: bool,
    /// we told mpv to quit: a new play needs a new player
    quitting: bool,
    /// the sleep timer closed it
    slept: bool,
    asked: Option<Instant>,
    /// since when the loader has been up for this video
    since: Option<Instant>,
    /// mpv's last line
    heard: Option<Instant>,
    /// the play's number: whatever belongs to an older one is dropped
    no: u64,
    /// the address in `play` has passed the check and was not opened since
    checked: bool,
    /// mpv's playlist entries of this play (its answer to our loadfile; a playlist opens into more), and the entry it is on
    entry: Option<(i64, i64)>, cur: i64,
    /// this stream has shown a picture, and was opened again since it last played for a while
    seen: bool, again: bool,
    /// the picture last moved
    moved: Option<Instant>,
    waiting: bool, waited: i64,
    scrub: Option<Scrub>,
    /// where the last jump went, and when
    sought: Option<(f64, Instant)>,
    /// the jump that has been given its push (`stands`)
    pushed: Option<Instant>,
    tracks: Vec<Track>,
    /// languages to choose once the tracks are known (audio, subtitles)
    want: [Option<String>; 2],
    /// the Audio & Subtitles menu is open on this row (Hud.drawMenu)
    menu: Option<usize>,
    menu_row: usize,
    info_on: bool,
    info: std::collections::BTreeMap<String, Value>,
    prefs: Prefs,
    speed: usize,
    zoom: bool,
    look: usize, sub_size: usize, sub_pos: usize, sub_delay: i64,
    sub_at: f64, sub_side: u8,
    sleep: usize, sleep_at: Option<Instant>,
    no_audio: bool, silent: bool,
    fade: Fades,
}

impl St {
    fn gw(&self) -> f64 { let (w, h) = (if self.w > 0.0 { self.w } else { 1920.0 }, if self.h > 0.0 { self.h } else { 1080.0 }); if h > w { 1080.0 } else { 1080.0 * w / h } }
    fn gh(&self) -> f64 { let (w, h) = (if self.w > 0.0 { self.w } else { 1920.0 }, if self.h > 0.0 { self.h } else { 1080.0 }); if h > w { 1080.0 * h / w } else { 1080.0 } }
    fn pointer(&self) -> (f64, f64) { let k = self.gw() / if self.w > 0.0 { self.w } else { 1920.0 }; (self.mx * k, self.my * k) }
    fn accent(&self) -> [u8; 3] { lift(self.play.accent) }
    /// The playhead: where the arrows have taken it, before the picture is there.
    fn at(&self) -> f64 { self.scrub.map_or(self.pos, |s| s.to) }
    fn frac(&self) -> f64 { if self.dur > 0.0 && !self.play.live { (self.at() / self.dur).clamp(0.0, 1.0) } else { 1.0 } }
    fn has_next(&self) -> bool { !self.play.next.is_empty() }
    /// What a show's choices are kept under: its title, a YouTube channel; nothing for live.
    fn show(&self) -> String { if self.play.live { String::new() } else { let s = if self.play.ytdl { &self.play.eyebrow } else { &self.play.title }; s.trim().to_lowercase() } }
    fn intro(&self) -> Option<(f64, f64)> { self.play.intro.or_else(|| if self.play.ytdl { None } else { chapter_span(&self.chapters, self.dur, false) }) }
    fn credits(&self) -> Option<f64> { self.play.outro.map(|x| x.0).filter(|a| self.dur > 0.0 && *a > self.dur * 0.6).or_else(|| if self.play.ytdl { None } else { chapter_span(&self.chapters, self.dur, true).map(|x| x.0) }) }
    fn chapter(&self, t: f64) -> Option<&str> { self.chapters.iter().rev().find(|c| c.0 <= t + 0.5).map(|c| c.1.as_str()).filter(|t| !t.is_empty()) }
    fn upnext(&self) -> Option<i64> {
        let left = (self.dur - self.pos).min(self.credits_at.map_or(f64::MAX, |c| 12.0 - (self.pos - c)));
        (self.loaded && self.has_next() && !self.upnext_off && !self.play.live && self.sleep != 4 && self.scrub.is_none() && self.dur > 120.0 && left <= 12.0).then(|| left.ceil().max(0.0) as i64)
    }
    /// What the error card's button says: of a video, "another" is the next one.
    fn err_label(&self, i: usize) -> &'static str { if i == 1 && self.play.ytdl { "Next video" } else { ERR[i] } }
    fn errs(&self) -> Vec<usize> { if self.watch { vec![3, 0, 2] } else if self.another { vec![0, 1, 2] } else { vec![0, 2] } }
    fn pills(&self) -> Vec<String> {
        if !self.play.pills { return vec![]; }
        let [m, l, d] = self.pill_on;
        vec![if m { format!("{CHECK_G}  In My List") } else { format!("{ADD_G}  My List") }, if l { "\u{2665}  Liked".into() } else { "\u{2661}  Like".into() },
             if d { "\u{2298}  Not for me".into() } else { "Not for me".into() }]
    }
    /// Osd.chainTarget: Play under now, clamped so the necklace stays on screen.
    fn chain_x(&self) -> f64 {
        let (gw, ip) = (self.gw(), 2.0);
        (120.0 + (gw - 240.0) * self.frac()).clamp(120.0 + ip * SP + 44.0, gw - 120.0 - (4.0 - ip) * SP - 44.0)
    }
    fn disc(&self, i: usize) -> (f64, f64, f64) {
        let k = i as f64 - 2.0; let ch = self.gh() - 150.0;
        (self.chain_x() + k * SP, ch - SAG * k * k, if i == 2 { HERO } else { DISC })
    }
    fn pill_box(&self, i: usize) -> (f64, f64, f64) {
        let mut x = 120.0;
        let p = self.pills();
        for (j, l) in p.iter().enumerate() { let w = width(l, 24.0) + 56.0; if j == i { return (x, 262.0, w); } x += w + 16.0; }
        (x, 262.0, 0.0)
    }
    /// The menu's rows: label, values, the one chosen.
    fn menu_rows(&self) -> Vec<(&'static str, Vec<String>, usize)> {
        let of = |a: bool| self.tracks.iter().filter(move |t| t.audio == a);
        let mut subs = vec!["Off".to_string()]; subs.extend(of(false).map(|t| t.name.clone()));
        let mut audio: Vec<String> = of(true).map(|t| t.name.clone()).collect(); if audio.is_empty() { audio.push("Default".into()); }
        let names = |x: &[(&str, f64)]| x.iter().map(|v| v.0.to_string()).collect::<Vec<_>>();
        let sub = of(false).position(|t| t.on).map_or(0, |i| i + 1);
        let mut v = vec![("Audio", audio, of(true).position(|t| t.on).unwrap_or(0)), ("Subtitles", subs, sub)];
        if sub > 0 {
            v.push(("Subtitle size", names(&SUB_SIZE), self.sub_size));
            v.push(("Subtitle place", names(&SUB_POS), self.sub_pos));
            v.push(("Subtitle timing", (-40..=40).map(|i: i64| if i == 0 { "As made".into() } else { format!("{:.2} s {}", i.abs() as f64 / 4.0, if i > 0 { "later" } else { "earlier" }) }).collect(), (self.sub_delay + 40) as usize));
        }
        if !self.play.live { v.push(("Speed", SPEEDS.iter().map(|x| format!("{x}\u{d7}")).collect(), self.speed)); }
        v.push(("Picture", LOOKS.iter().map(|l| l.0.into()).collect(), self.look));
        v.push(("Screen", vec!["Fit".into(), "Fill".into()], self.zoom as usize));
        v.push(("Sleep timer", SLEEP.map(String::from).to_vec(), self.sleep));
        v.push(("What is playing", vec!["Show".into()], 0));
        v
    }
    /// Left (-1) or Right (+1) on a row: the next value, applied at once. Returns mpv's commands.
    fn menu_turn(&mut self, d: i64) -> Vec<Value> {
        let rows = self.menu_rows();
        let Some((label, vals, at)) = self.menu.and_then(|m| rows.get(m)) else { return vec![] };
        let to = (*at as i64 + d).rem_euclid(vals.len() as i64) as usize;
        if to == *at { return vec![]; }
        let show = self.show();
        let pick = |a: bool, i: usize| self.tracks.iter().filter(|t| t.audio == a).nth(i).map(|t| (t.id, t.lang.clone()));
        match *label {
            "Audio" => {
                let Some((id, lang)) = pick(true, to) else { return vec![] };
                for t in self.tracks.iter_mut().filter(|t| t.audio) { t.on = t.id == id; }
                self.prefs.set_lang(&show, "audio", &lang);
                vec![json!(["set_property", "aid", id])]
            }
            "Subtitles" => {
                let p = to.checked_sub(1).and_then(|i| pick(false, i)); let id = p.as_ref().map(|p| p.0);
                for t in self.tracks.iter_mut().filter(|t| !t.audio) { t.on = Some(t.id) == id; }
                self.prefs.set_lang(&show, "subs", p.as_ref().map_or("", |p| &p.1));
                vec![match id { Some(i) => json!(["set_property", "sid", i]), None => json!(["set_property", "sid", "no"]) }]
            }
            "Subtitle size" => { self.sub_size = to; self.prefs.set("sub_size", to.into()); vec![json!(["set_property", "sub-scale", SUB_SIZE[to].1])] }
            "Subtitle place" => { self.sub_pos = to; self.prefs.set("sub_pos", to.into()); vec![] }   // the ticker moves them (sub_target)
            "Subtitle timing" => { self.sub_delay = to as i64 - 40; vec![json!(["set_property", "sub-delay", self.sub_delay as f64 / 4.0])] }
            "Speed" => { self.speed = to; vec![json!(["set_property", "speed", SPEEDS[to]])] }
            "Picture" => { self.look = to; self.prefs.set("look", to.into()); look_cmds(to) }
            "Screen" => { self.zoom = to == 1; vec![json!(["set_property", "panscan", to as f64])] }
            _ => { self.sleep = to; self.sleep_at = (1..4).contains(&to).then(|| Instant::now() + Duration::from_secs(to as u64 * 1800)); vec![] }
        }
    }
    /// The languages this show was last watched in, chosen as soon as the tracks are there.
    fn choose(&mut self) -> Vec<Value> {
        let mut out = vec![];
        for (i, audio, prop) in [(0, true, "aid"), (1, false, "sid")] {
            let Some(l) = self.want[i].clone() else { continue };
            if l.is_empty() { self.want[i] = None; continue; }
            let Some(id) = self.tracks.iter().find(|t| t.audio == audio && t.lang == l).map(|t| t.id) else { continue };
            self.want[i] = None;
            if self.tracks.iter().any(|t| t.id == id && t.audio == audio && t.on) { continue; }
            for t in self.tracks.iter_mut().filter(|t| t.audio == audio) { t.on = t.id == id; }
            out.push(json!(["set_property", prop, id]));
        }
        out
    }
    /// An arrow on the picture: 10 s, more the longer it is held. The first press seeks at once.
    fn seek_by(&mut self, d: i64) -> Option<Value> {
        if self.dur <= 0.0 { return Some(json!(["seek", 10 * d, "relative"])); }
        let old = self.scrub.filter(|s| s.at.elapsed() < Duration::from_millis(800));
        let n = old.filter(|s| s.dir == d && s.at.elapsed() < Duration::from_millis(250)).map_or(0, |s| s.n + 1);
        let from = old.map_or(self.pos, |s| s.to);
        let to = (from + d as f64 * step(n, self.dur)).clamp(0.0, (self.dur - 3.0).max(0.0));
        let first = old.is_none();
        self.scrub = Some(Scrub { to, sent: if first { to } else { old.map_or(f64::NAN, |s| s.sent) }, n, dir: d, at: Instant::now() });
        if first { self.sought = Some((to, Instant::now())); }
        first.then(|| json!(["seek", to, "absolute"]))
    }
    /// The stream broke or stalled. True: open it again at the same second; false: it had its second chance, the next source takes over.
    fn paused_youtube(&self) -> bool { self.play.ytdl && matches!(ltv_core::yt::link(&self.play.url), ltv_core::yt::Link::Video(..)) && ltv_core::ytgate::paused() }
    fn broke(&mut self) -> bool {
        let second = self.seen && !self.again;
        // a jump that had not landed goes on from where it was headed
        if self.seen { self.play.start = self.jump().unwrap_or(self.pos); }
        self.loaded = false; self.since.get_or_insert_with(Instant::now); self.menu = None; self.info_on = false; self.scrub = None; self.moved = None; self.waiting = false; self.step = 2;
        self.no += 1; self.entry = None; self.checked = false;   // nothing the broken one still says counts
        if second { self.again = true; self.seen = false; self.stage = "Picking up where you left off".into(); self.asked = Some(Instant::now()); } else { self.asked = None; }
        second
    }
    /// mpv's entry `id` is this play's, not the loader's still or the file before it.
    fn mine(&self, id: i64) -> bool { self.entry.is_some_and(|(a, b)| (a..b).contains(&id)) }
    /// Nothing has come for too long.
    fn dead(&self) -> bool {
        if self.error.is_some() || self.quitting { return false; }
        if self.loaded { !self.paused && self.moved.is_some_and(|t| t.elapsed() > STALL) }
        else { self.asked.is_some_and(|t| t.elapsed() > if self.play.ytdl { START_YTDL } else if self.play.live { START_LIVE } else { START }) }
    }
    /// Where the arrows were taking the picture, if that was just now.
    fn jump(&self) -> Option<f64> { self.scrub.map(|s| s.to).or_else(|| self.sought.filter(|x| x.1.elapsed() < Duration::from_secs(8)).map(|x| x.0)) }
    /// After some jumps back in a two-file video mpv stands on the new place: no error, nothing loading (seen on screen,
    /// 1080p and 4K). The same jump once more sets it going. Whether the picture stands like that, short of the end.
    fn stands(&self) -> bool {
        self.loaded && !self.paused && !self.waiting && !self.play.live && self.scrub.is_none() && self.dur - self.pos > 5.0
            && self.sought.is_some_and(|x| x.1.elapsed() < Duration::from_secs(30)) && self.moved.is_some_and(|t| t.elapsed() > Duration::from_millis(1500))
    }
    /// The end of the file at `pos`: the title's own end, not a connection that closed early.
    /// (A file that ends as a jump lands well short of the end has been refused, whatever the clock says.)
    fn whole(&self) -> bool { !self.play.live && self.seen && self.jump().is_none_or(|t| t > self.dur - 5.0) && (self.dur <= 0.0 || self.dur - self.pos < (self.dur * 0.03).max(20.0)) }
    fn sub_target(&self) -> f64 {
        let p = SUB_POS[self.sub_pos].1;
        if self.menu.is_some() || self.info_on { p } else if self.shown() && self.loaded { if self.osd_on() { SUB_OVER_OSD } else { p.min(SUB_OVER_CARD) } } else { p }
    }
    /// The menu and the stream panel stand on the right: subtitles step aside. 0 as ever, 1 to the left (a subtitle row is being set), 2 away.
    fn sub_aside(&self) -> u8 {
        if self.info_on { 2 } else { match self.menu { None => 0, Some(m) => if self.menu_rows().get(m).is_some_and(|r| r.0.starts_with("Subtitle")) { 1 } else { 2 } } }
    }
    fn menu_h(&self, n: usize) -> f64 { if n > 6 { 76.0 } else { 84.0 } }
    fn menu_box(&self, n: usize) -> (f64, f64, f64) { let gw = self.gw(); (gw - 736.0, self.gh() / 2.0 - n as f64 * self.menu_h(n) / 2.0 + 30.0, gw - 104.0) }
    /// The controls are asked for (a key a moment ago, a pause, a seek).
    fn osd_on(&self) -> bool { self.shown_at.is_some_and(|t| t.elapsed() < HIDE) || self.paused || self.scrub.is_some() }
    fn shown(&self) -> bool { self.osd_on() || !self.loaded || self.error.is_some() || self.upnext().is_some() }
    /// Where each layer is heading; `tick` moves them there.
    fn fade_to(&self) -> Fades {
        let b = |x: bool| f64::from(u8::from(x));
        let pic = self.loaded && self.error.is_none(); let clear = pic && self.menu.is_none() && !self.info_on;
        Fades { osd: b(clear && self.osd_on()), menu: b(pic && self.menu.is_some()), info: b(pic && self.info_on), load: b(!pic), next: b(clear && self.upnext().is_some()),
            note: b(self.toast.as_ref().is_some_and(|t| t.1.elapsed() < Duration::from_millis(2600))) }
    }
    /// One step of `dt` seconds. True while something still moves.
    fn animate(&mut self, dt: f64) -> bool {
        let to = self.fade_to(); let k = dt / 0.2;
        let go = |v: &mut f64, t: f64| *v = if *v < t { (*v + k).min(t) } else { (*v - k).max(t) };
        let f = &mut self.fade;
        go(&mut f.osd, to.osd); go(&mut f.menu, to.menu); go(&mut f.info, to.info); go(&mut f.next, to.next); go(&mut f.note, to.note);
        if to.load > 0.0 { f.load = 1.0; } else { go(&mut f.load, 0.0); }   // the loader is there at once and fades into the picture
        *f != to
    }
    fn hit(&self) -> Hit {
        let (x, y) = self.pointer();
        if self.error.is_some() {
            let mut bx = 500.0;
            for (n, i) in self.errs().into_iter().enumerate() { let w = width(self.err_label(i), 26.0) + 64.0; if x >= bx && x <= bx + w && (784.0..=848.0).contains(&y) { return Hit::Err(n); } bx += w + 16.0; }
            return Hit::None;
        }
        if !self.loaded { return Hit::None; }
        if self.menu.is_some() {
            let n = self.menu_rows().len(); let (x0, top, x1) = self.menu_box(n);
            return (0..n).find(|i| x >= x0 && x <= x1 && (0.0..=64.0).contains(&(y - top - *i as f64 * self.menu_h(n)))).map_or(Hit::None, Hit::Menu);
        }
        for i in 0..5 { let (cx, cy, r) = self.disc(i); if (x - cx).hypot(y - cy) <= r + 8.0 { return Hit::Disc(i); } }
        for i in 0..self.pills().len() { let (px, py, w) = self.pill_box(i); if x >= px && x <= px + w && y >= py && y <= py + PILL_H { return Hit::Pill(i); } }
        let tl = self.gh() - 290.0;
        if (y - tl).abs() <= 22.0 && x >= 110.0 && x <= self.gw() - 110.0 && self.dur > 0.0 && !self.play.live { return Hit::Seek(((x - 120.0) / (self.gw() - 240.0)).clamp(0.0, 1.0)); }
        Hit::None
    }
}

// ---------------------------------------------------------------------------------------------------- transport
/// mpv's IPC named pipe. A synchronous pipe handle serialises I/O: a blocked read would hold every write behind it, so
/// the reader only ever reads what PeekNamedPipe says is there. The pipe's name carries 128 random bits; the client
/// connects at identification level only and checks that the server is our own mpv child before saying anything.
#[cfg(windows)]
mod pipe {
    use std::{fs::File, io::{Read, Write}, os::windows::{fs::OpenOptionsExt, io::AsRawHandle}, time::Duration};
    use windows_sys::Win32::{Storage::FileSystem::SECURITY_IDENTIFICATION, System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe}};
    pub struct Conn(File);
    pub fn name() -> String {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("random");
        format!(r"\\.\pipe\looneytv-mpv-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
    }
    impl Conn {
        pub fn connect(p: &str, server_pid: u32) -> std::io::Result<Conn> {
            let f = std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(p)?;
            let mut pid = 0u32;
            if unsafe { GetNamedPipeServerProcessId(f.as_raw_handle() as _, &mut pid) } == 0 || pid != server_pid {
                return Err(std::io::Error::other(format!("pipe server is pid {pid}, not our mpv {server_pid}")));
            }
            Ok(Conn(f))
        }
        pub fn try_clone(&self) -> std::io::Result<Conn> { Ok(Conn(self.0.try_clone()?)) }
    }
    impl Read for Conn {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            loop {
                let mut avail = 0u32;
                let ok = unsafe { PeekNamedPipe(self.0.as_raw_handle() as _, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
                if ok == 0 { return Ok(0); }   // mpv closed the pipe
                if avail > 0 { let n = buf.len().min(avail as usize); return self.0.read(&mut buf[..n]); }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    impl Write for Conn {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.write(b) }
        fn flush(&mut self) -> std::io::Result<()> { self.0.flush() }
    }
}
#[cfg(unix)]
mod pipe {
    pub use std::os::unix::net::UnixStream as Conn;
    pub fn name() -> String { std::env::temp_dir().join(format!("looneytv-mpv-{}.sock", std::process::id())).display().to_string() }
    pub trait Connect { fn connect_to(p: &str, _pid: u32) -> std::io::Result<Conn>; }
    impl Connect for Conn { fn connect_to(p: &str, _pid: u32) -> std::io::Result<Conn> { Conn::connect(p) } }
}
use pipe::Conn;
#[cfg(unix)] use pipe::Connect;
fn connect(p: &str, pid: u32) -> std::io::Result<Conn> {
    #[cfg(windows)] { Conn::connect(p, pid) }
    #[cfg(unix)] { Conn::connect_to(p, pid) }
}

type Tx = Arc<Mutex<Box<dyn Write + Send>>>;
/// Commands go through a thread of their own: a write into the pipe of an mpv that is not reading never returns, and it
/// must not hold up whoever sends it (the UI, a remote key, mpv's own reader with the state locked).
struct Queued(std::sync::mpsc::Sender<Vec<u8>>);
impl Queued {
    fn new(mut to: impl Write + Send + 'static) -> Queued {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || for b in rx { if to.write_all(&b).is_err() { break; } });
        Queued(tx)
    }
}
impl Write for Queued {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { let _ = self.0.send(b.to_vec()); Ok(b.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn send(tx: &Tx, cmd: Value) { send_as(tx, cmd, 0) }
/// With a number that comes back in mpv's answer.
fn send_as(tx: &Tx, cmd: Value, id: u64) {
    if let Ok(mut s) = tx.lock() { let _ = writeln!(s, "{}", json!({ "command": cmd, "request_id": id })); }
}

/// Remote content only: an http(s) URL whose host resolves only to public addresses. Paths, UNC / `//host` names
/// (SMB, NTLM) and every other scheme are refused; the loader still is the one local file, and it never goes through here.
/// ponytail: mpv resolves again itself, so DNS rebinding between the two lookups is not covered.
pub fn net_ok(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() { return false; }
    let (Some(host), Some(port)) = (u.host_str(), u.port_or_known_default()) else { return false };
    resolve::all_public(&format!("{}:{port}", if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() }))
}

/// Why a stream's address may not be opened, in the user's words.
fn blocked(url: &str) -> Option<&'static str> {
    if net_ok(url) { return None; }
    use std::net::ToSocketAddrs;
    let host = url::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).and_then(|u| Some((u.host_str()?.to_string(), u.port_or_known_default()?)));
    Some(match host { Some(h) if h.to_socket_addrs().is_err() => "the stream's server was not found", _ => "the stream points at a local or non-web address: blocked" })
}
/// No name can be looked up: the internet is away, not the stream. (Waits for the network: not on the UI thread.)
/// (QA: LOONEYTV_OFFLINE=1 says so without touching the PC's network.)
pub fn offline() -> bool { use std::net::ToSocketAddrs; std::env::var_os("LOONEYTV_OFFLINE").is_some() || ("www.microsoft.com", 443).to_socket_addrs().is_err() && ("one.one.one.one", 443).to_socket_addrs().is_err() }

/// The CDN's headers go in as global properties, not per-file options: an HLS URL that mpv opens as a playlist expands
/// into new entries, and per-file options do not follow them (the variants then 403).
fn header_cmds(p: &Play) -> Vec<Value> {
    let get = |n: &str| p.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.replace(['\r', '\n'], "")).unwrap_or_default();
    let ua = get("user-agent");
    let hdr: Vec<String> = p.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent")).map(|(k, v)| format!("{k}: {v}").replace(['\r', '\n'], "")).collect();
    vec![json!(["set_property", "user-agent", if ua.is_empty() { "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".into() } else { ua }]),
         json!(["set_property", "referrer", get("referer")]),
         json!(["set_property", "http-header-fields", hdr])]
}

fn load_cmd(url: &str, p: &Play) -> Value {
    let mut opts = vec![format!("start={}", if p.start > 5.0 { p.start } else { 0.0 })];
    opts.push(format!("ytdl={}", if p.ytdl { "yes" } else { "no" }));
    // YouTube slows an open-ended request down to about the video's own speed; pieces of this size come at full speed
    if p.ytdl { opts.push("curl-max-request-size=10MiB".into()); }
    let t = clean(&p.title); opts.push(format!("force-media-title=%{}%{}", t.len(), t));
    json!(["loadfile", url, "replace", -1, opts.join(",")])
}

/// Art fetches: every connection, redirect hops included, may only reach public addresses (the resolver refuses the rest).
fn art_agent() -> &'static ureq::Agent {
    static A: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    A.get_or_init(|| ureq::AgentBuilder::new().resolver(resolve::public_only).redirects(3).timeout(Duration::from_secs(4)).build())
}

/// The loader's still (Hud.drawLoader's art layer): the backdrop full bleed under the box's 80 % dim and left vignette,
/// the poster 300 x 450 at 120,270 (grid units) with rounded corners. PNG at the window's real pixels.
pub(crate) fn compose_still(w: u32, h: u32, backdrop: &str, poster: &str, out: &Path) -> bool {
    use image::{imageops, Rgba, RgbaImage};
    let get = |u: &str| -> Option<image::DynamicImage> {
        if !net_ok(u) { return None; }
        let r = art_agent().get(u).call().ok()?;
        let mut b = vec![]; std::io::Read::read_to_end(&mut r.into_reader().take(12 << 20), &mut b).ok()?;
        image::load_from_memory(&b).ok()
    };
    use std::io::Read;
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
    let k = w as f64 / if h > w { 1080.0 } else { 1920.0 * (w as f64 / h as f64) / (16.0 / 9.0) };
    let k = if h > w { k } else { h as f64 / 1080.0 };
    let bd = get(backdrop).or_else(|| get(poster));
    let had_backdrop = bd.is_some() && !backdrop.is_empty();
    if let Some(b) = bd {
        let s = ((w as f64 + 40.0 * k) / b.width() as f64).max((h as f64 + 40.0 * k) / b.height() as f64);
        let (bw, bh) = ((b.width() as f64 * s) as u32, (b.height() as f64 * s) as u32);
        let r = b.resize_exact(bw, bh, imageops::FilterType::Triangle).to_rgba8();
        let (ox, oy) = ((bw - w) / 2, (bh - h) / 2);
        let op = if had_backdrop { 1.0 } else { 0.28 };
        for (x, y, p) in img.enumerate_pixels_mut() { let q = r.get_pixel(x + ox, y + oy); for c in 0..3 { p[c] = (q[c] as f64 * op) as u8; } }
    }
    // 0xCC080B11 over everything, then a left vignette (the text side)
    let bgc = [8.0, 11.0, 17.0];
    for (x, _, p) in img.enumerate_pixels_mut() {
        let v = 0.8 + 0.15 * (1.0 - (x as f64 / w as f64 / 0.6).min(1.0));
        for c in 0..3 { p[c] = (p[c] as f64 * (1.0 - v) + bgc[c] * v) as u8; }
    }
    if let Some(pst) = get(poster) {
        let (pw, ph) = ((300.0 * k) as u32, (450.0 * k) as u32);
        let s = (pw as f64 / pst.width() as f64).max(ph as f64 / pst.height() as f64);
        let r = pst.resize_exact((pst.width() as f64 * s) as u32, (pst.height() as f64 * s) as u32, imageops::FilterType::Triangle).to_rgba8();
        let (ox, oy) = ((r.width() - pw) / 2, (r.height() - ph) / 2);
        let (x0, y0, rad) = ((120.0 * k) as u32, (270.0 * k) as u32, 14.0 * k);
        for y in 0..ph { for x in 0..pw {
            let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
            let (dx, dy) = ((rad - fx).max(fx - (pw as f64 - rad)).max(0.0), (rad - fy).max(fy - (ph as f64 - rad)).max(0.0));
            let cov = (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if cov <= 0.0 || x0 + x >= w || y0 + y >= h { continue; }
            let q = r.get_pixel(x + ox, y + oy); let p = img.get_pixel_mut(x0 + x, y0 + y);
            for c in 0..3 { p[c] = (p[c] as f64 * (1.0 - cov) + q[c] as f64 * cov) as u8; }
        } }
    }
    img.save(out).is_ok()
}

type On = Arc<dyn Fn(Event) + Send + Sync>;
/// What the player's threads share. `check` says why an address may not be opened (`blocked`; only the tests' generated files have another).
#[derive(Clone)]
struct Hub { st: Arc<Mutex<St>>, tx: Tx, on: On, check: fn(&str) -> Option<&'static str> }
pub struct Player { hub: Hub, st: Arc<Mutex<St>>, tx: Tx, child: Arc<Mutex<Option<Child>>>, dir: PathBuf }

fn quit(s: &mut St, tx: &Tx) { s.quitting = true; send(tx, json!(["quit"])); }

/// Open the stream in `s.play`: its headers, then the file. Refused unless its address has just passed the check.
fn begin(s: &mut St, tx: &Tx) -> bool {
    if !std::mem::take(&mut s.checked) { eprintln!("player: an address that was not checked is not opened"); return false; }
    s.asked = Some(Instant::now());
    for c in header_cmds(&s.play) { send(tx, c); }
    send_as(tx, load_cmd(&s.play.url, &s.play), s.no);
    send(tx, json!(["set_property", "pause", false]));
    true
}

/// Check the address of play number `no`, then open it: first time and every retry (a name may lead elsewhere the second
/// time). Names are looked up here, on a thread, never on the caller's (the UI's, or mpv's reader).
fn check_and_begin(hub: &Hub, no: u64, subs: Vec<(String, String)>) -> std::thread::JoinHandle<()> {
    let hub = hub.clone();
    std::thread::spawn(move || {
        let url = { let s = hub.st.lock().unwrap(); if s.no != no { return; } s.play.url.clone() };
        let bad = (hub.check)(&url);
        let subs: Vec<_> = subs.into_iter().filter(|(_, u)| sub_ok(&hub, u)).collect();
        let mut s = hub.st.lock().unwrap();
        if s.no != no || s.quitting { return; }
        if let Some(why) = bad {
            eprintln!("player: {why}");
            s.asked = None; let pos = s.play.start; drop(s);
            return (hub.on)(Event::Ended { pos, dur: 0.0, eof: false, error: true });
        }
        s.play.subs = subs; s.checked = true;
        begin(&mut s, &hub.tx);
    })
}
fn sub_ok(hub: &Hub, u: &str) -> bool { u.starts_with("https://") && (hub.check)(u).is_none() }

/// The stream's subtitles, each address checked again as it is handed over.
fn add_subs(hub: &Hub, no: u64, subs: Vec<(String, String)>) -> std::thread::JoinHandle<()> {
    let hub = hub.clone();
    std::thread::spawn(move || for (lang, u) in subs {
        if !sub_ok(&hub, &u) { continue; }
        let s = hub.st.lock().unwrap(); if s.no != no { return; }
        send(&hub.tx, json!(["sub-add", u, "auto", lang, lang]));
    })
}

/// The stream failed: the same one again at the same second, or tell the launcher's side to find another.
/// The loader has been up long enough: the card, with what can be done. Nothing still on its way counts any more.
fn give_up(s: &mut St, tx: &Tx) {
    eprintln!("player: no picture after {} s of trying, at {:.0} s", LOADER.as_secs(), s.play.start);
    s.since = None; s.asked = None; s.no += 1; s.entry = None; s.checked = false;
    s.error = Some("This video isn't starting.".into()); s.another = s.has_next(); s.err_focus = 0; s.watch = s.paused_youtube();
    send(tx, json!(["stop"]));
}
fn fail(s: &mut St, hub: &Hub, why: &str, out: &mut Vec<Event>) {
    let again = s.broke();
    // YouTube: fresh addresses, not the kept ones that just failed
    if s.play.ytdl { ltv_core::ytplay::forget_url(&s.play.url); }
    eprintln!("player: {why} at {:.0} s, {}", s.play.start, if again { "opening it again" } else { "giving up on this stream" });
    if again { check_and_begin(hub, s.no, s.play.subs.clone()); }
    else { let pos = s.play.start; out.push(Event::Ended { pos, dur: s.dur, eof: false, error: true }); send(&hub.tx, json!(["stop"])); }
}

impl Player {
    /// Opens the player full screen at once with the loader; `load` starts the picture when the stream is known.
    pub fn open(mpv: &Path, ytdl: Option<&Path>, fonts: &Path, data: &Path, first: Play, stage: &str, muted: bool, on: impl Fn(Event) + Send + Sync + 'static) -> std::io::Result<Arc<Player>> {
        Player::open_with(blocked, mpv, ytdl, fonts, data, first, stage, muted, on)
    }
    #[allow(clippy::too_many_arguments)]
    fn open_with(check: fn(&str) -> Option<&'static str>, mpv: &Path, ytdl: Option<&Path>, fonts: &Path, data: &Path, mut first: Play, stage: &str, muted: bool, on: impl Fn(Event) + Send + Sync + 'static) -> std::io::Result<Arc<Player>> {
        first.subs.clear();   // `load` brings the checked ones
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("looneytv-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&dir)?;
        let sock = pipe::name();
        let conf = dir.join("input.conf");
        // held arrows repeat (mpv repeats no script-message unless asked)
        std::fs::write(&conf, "SPACE cycle pause\nMBTN_LEFT script-message ltv click\nMBTN_LEFT_DBL ignore\nMBTN_RIGHT script-message ltv back\nMBTN_BACK script-message ltv back\n\
LEFT repeatable script-message ltv left\nRIGHT repeatable script-message ltv right\nUP repeatable script-message ltv up\nDOWN repeatable script-message ltv down\nENTER script-message ltv ok\nKP_ENTER script-message ltv ok\n\
ESC script-message ltv back\nBS script-message ltv back\nGO_BACK script-message ltv back\nq script-message ltv close\nf cycle fullscreen\nm cycle mute\nn script-message ltv next\nc script-message ltv cc\ni script-message ltv info\n\
WHEEL_UP add volume 2\nWHEEL_DOWN add volume -2\nPLAY cycle pause\nPAUSE cycle pause\nPLAYPAUSE cycle pause\nPLAYONLY set pause no\nPAUSEONLY set pause yes\nNEXT script-message ltv next\n\
MEDIA_NEXT script-message ltv next\nPREV script-message ltv prev\nMEDIA_PREV script-message ltv prev\nPGUP script-message ltv chup\nPGDWN script-message ltv chdn\n\
FORWARD repeatable script-message ltv right\nREWIND repeatable script-message ltv left\nMENU script-message ltv menu\n\
KP_LEFT repeatable script-message ltv left\nKP_RIGHT repeatable script-message ltv right\nKP_UP repeatable script-message ltv up\nKP_DOWN repeatable script-message ltv down\nSTOP script-message ltv close\nCLOSE_WIN script-message ltv close\nMOUSE_MOVE script-message ltv move\n")?;
        let digits: String = (0..10).map(|d| format!("{d} script-message ltv {d}\nKP{d} script-message ltv {d}\n")).collect();
        std::fs::OpenOptions::new().append(true).open(&conf)?.write_all(digits.as_bytes())?;
        let prefs = Prefs::read(data.join("player.json"));
        let (look, sub_size, sub_pos) = (prefs.idx("look", LOOKS.len(), 0), prefs.idx("sub_size", SUB_SIZE.len(), 1), prefs.idx("sub_pos", SUB_POS.len(), 0));
        let mut c = Command::new(mpv);
        c.arg("--no-config").arg("--no-terminal").arg("--idle=yes").arg("--force-window=immediate").arg("--osc=no").arg("--osd-bar=no").arg("--osd-level=0")
            .arg("--input-default-bindings=no").arg(format!("--input-conf={}", conf.display())).arg(format!("--input-ipc-server={sock}")).arg("--input-ar-delay=400").arg("--input-ar-rate=10")
            .arg("--keep-open=no").arg("--cursor-autohide=always").arg("--cursor-autohide-fs-only=yes").arg("--sid=no").arg("--alang=en,eng")
            // the window: full screen from its first pixel (no small window first), black, no taskbar button of its own
            .arg("--fullscreen").arg("--border=no").arg("--geometry=100%x100%+0+0").arg("--background-color=#000000").arg("--title=Looney TV").arg("--stop-screensaver=yes")
            // the picture: decoded on the card, frames in step with the display, no banding. The scaler that came closest to the original at
            // 360p -> 720p here (PSNR 28.2; the driver's own, RTX mode asked for or not, 27.9). HDR goes through as it is when
            // the display is in HDR (target-colorspace-hint=auto) and is tone mapped when it is not (mpv's own default curve)
            .arg("--vo=gpu-next").arg("--gpu-api=d3d11,auto").arg("--hwdec=d3d11va,auto-safe").arg("--video-sync=display-resample")
            .arg("--scale=ewa_lanczos4sharpest").arg("--cscale=ewa_lanczossharp").arg("--dscale=mitchell").arg("--deband=yes").arg("--deband-iterations=2").arg("--deband-threshold=35").arg("--deband-grain=6")
            // the sound: shared mode (the device's own format, never a bitstream it may not take); a receiver that goes away does not stop the picture
            .arg("--audio-fallback-to-null=yes")
            .arg("--cache=yes").arg("--demuxer-max-bytes=400MiB").arg("--demuxer-max-back-bytes=200MiB").arg("--network-timeout=15")
            .arg("--image-display-duration=inf").arg("--sub-font=Inter Display SemiBold").arg("--sub-font-size=40").arg("--sub-border-size=2.5").arg("--sub-margin-y=43").arg(format!("--sub-scale={}", SUB_SIZE[sub_size].1))
            .arg(format!("--osd-fonts-dir={}", fonts.display())).arg(format!("--sub-fonts-dir={}", fonts.display()))
            .arg("--ytdl-format=bestvideo[height<=?2160]+bestaudio/best").arg("--ytdl-raw-options=sub-lang=en.*,no-playlist=");
        // mpv's log holds whole stream addresses (tokens and all): only when debugging
        if std::env::var_os("LOONEYTV_DEBUG").is_some() { c.arg(format!("--log-file={}", data.join("mpv.log").display())); }
        // (nor a "now playing" card of the desktop's over the film)
        #[cfg(windows)] c.arg("--show-in-taskbar=no").arg("--media-controls=no").arg("--taskbar-progress=no");
        if let Some(y) = ytdl { c.arg(format!("--script-opts=ytdl_hook-ytdl_path={}", y.display())); }
        if muted { c.arg("--mute=yes").arg("--volume=0").arg("--ao=null"); }
        #[cfg(windows)] { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
        let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let pid = child.id();
        let mut stream = None;
        for _ in 0..500 { if let Ok(s) = connect(&sock, pid) { stream = Some(s); break; } if !matches!(child.try_wait(), Ok(None)) { break; } std::thread::sleep(Duration::from_millis(10)); }
        let Some(stream) = stream else { let _ = child.kill(); let _ = child.wait(); return Err(std::io::Error::other("mpv did not start")) };
        let rx = stream.try_clone()?;
        let tx: Tx = Arc::new(Mutex::new(Box::new(Queued::new(stream))));
        let st = Arc::new(Mutex::new(St { play: first, stage: stage.into(), speed: 1, prefs, look, sub_size, sub_pos, sub_at: 100.0, fps: 60.0, no_audio: muted, ..Default::default() }));
        for c in look_cmds(look) { send(&tx, c); }
        for (i, p) in ["pause", "time-pos", "duration", "osd-width", "osd-height", "mouse-pos", "track-list", "fullscreen", "chapter-list", "display-fps",
            "paused-for-cache", "cache-buffering-state", "current-ao", "audio-device-list"].iter().enumerate() { send(&tx, json!(["observe_property", i + 1, p])); }
        let on: On = Arc::new(on);
        let hub = Hub { st: st.clone(), tx: tx.clone(), on: on.clone(), check };
        let wake: Arc<std::sync::OnceLock<std::thread::Thread>> = Default::default();
        let me = Arc::new(Player { hub: hub.clone(), st: st.clone(), tx: tx.clone(), child: Arc::new(Mutex::new(Some(child))), dir });
        me.still();
        { let (st, on, wake, hub) = (st.clone(), on.clone(), wake.clone(), hub.clone());
          std::thread::spawn(move || {
            for l in BufReader::new(rx).lines() {
                let Ok(l) = l else { break };
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                let mut out: Vec<Event> = vec![];
                { let mut s = st.lock().unwrap(); s.heard = Some(Instant::now()); event(&mut s, &hub, &v, &mut out); }
                if v["event"] == "client-message" { if let Some(t) = wake.get() { t.unpark(); } }   // a key shows at once
                for e in out { on(e); }
            }
            // gone: by us, or by itself (then the place is still told)
            let (left, slept) = { let mut s = st.lock().unwrap(); s.closed = true; if !s.quitting { eprintln!("player: mpv ended by itself"); }
                (std::mem::take(&mut s.loaded).then_some((s.pos, s.dur)), s.slept) };
            if let Some((pos, dur)) = left { on(Event::Ended { pos, dur, eof: false, error: false }); }
            on(Event::Closed);
            if slept { on(Event::Slept); }
          }); }
        st.lock().unwrap().heard = Some(Instant::now());
        { let child = me.child.clone();
          std::thread::spawn(move || {
            let _ = wake.set(std::thread::current());
            let mut last = Instant::now(); let mut moving = false; let mut asked = Instant::now();
            loop {
                let fps = { st.lock().unwrap().fps }.clamp(24.0, 240.0);
                // fades run at the display's rate; still pictures are looked at ten times a second
                std::thread::park_timeout(if moving { Duration::from_secs_f64(1.0 / fps) } else { Duration::from_millis(100) });
                let dt = if moving { last.elapsed().as_secs_f64().min(0.05) } else { 1.0 / fps }; last = Instant::now();
                let mut out = vec![];
                { let mut s = st.lock().unwrap();
                  if s.closed { break; }
                  // this loop itself stood still (the PC slept): mpv had no chance to answer either
                  if asked.elapsed() > Duration::from_secs(4) { s.heard = Some(Instant::now()); }
                  if asked.elapsed() > Duration::from_secs(1) { asked = Instant::now(); send(&tx, json!(["get_property", "pid"])); }
                  if !s.quitting && s.heard.is_some_and(|t| t.elapsed() > HUNG) {
                      eprintln!("player: mpv stopped answering: ended"); s.quitting = true;
                      if let Some(c) = child.lock().unwrap().as_mut() { let _ = c.kill(); }
                  }
                  tick(&mut s, &hub, &mut out);
                  moving = s.animate(dt);
                  let data = s.draw();
                  if data != s.drawn {
                      send(&tx, json!({"name": "osd-overlay", "id": 1, "format": if data.is_empty() { "none" } else { "ass-events" }, "data": data, "res_x": s.gw().round() as i64, "res_y": s.gh().round() as i64}));
                      s.drawn = data;
                  }
                }
                for e in out { on(e); }
            }
          }); }
        Ok(me)
    }

    /// Compose the loader's still for what is in `st.play` and show it (off the caller's thread; a newer play wins).
    fn still(self: &Arc<Self>) {
        let g = { let mut s = self.st.lock().unwrap(); s.no += 1; s.no };
        let me = self.clone();
        std::thread::spawn(move || {
            let (mut w, mut h) = (0.0, 0.0);
            for _ in 0..30 { { let s = me.st.lock().unwrap(); (w, h) = (s.w, s.h); } if w > 0.0 { break; } std::thread::sleep(Duration::from_millis(50)); }
            if w <= 0.0 { (w, h) = (1920.0, 1080.0); }
            let (bd, ps) = { let s = me.st.lock().unwrap(); (s.play.backdrop.clone(), s.play.poster.clone()) };
            if bd.is_empty() && ps.is_empty() { return; }
            let f = me.dir.join(format!("still-{g}.png"));
            if !compose_still(w as u32, h as u32, &bd, &ps, &f) { return; }
            let mut s = me.st.lock().unwrap();
            if s.no != g || s.loaded || s.asked.is_some() { return; }
            s.still = true;
            send(&me.tx, json!(["loadfile", f.display().to_string(), "replace"]));
        });
    }

    pub fn stage(&self, text: &str, step: usize) { let mut s = self.st.lock().unwrap(); s.stage = text.into(); s.step = s.step.max(step); }

    pub fn load(&self, mut p: Play) {
        let subs = std::mem::take(&mut p.subs);
        let no = self.ready(&p);
        check_and_begin(&self.hub, no, subs);
    }

    /// The state for a new stream, before it is opened: nothing checked, no subtitles yet. Its number.
    fn ready(&self, p: &Play) -> u64 { renew(&mut self.st.lock().unwrap(), &self.tx, p) }

    /// Back to the loader for something new (the picture that was playing stops).
    pub fn load_wait(self: &Arc<Self>, p: Play, stage: &str) {
        self.ready(&p);
        { let mut s = self.st.lock().unwrap(); s.stage = stage.into(); s.step = 0; s.asked = None; }
        send(&self.tx, json!(["stop"]));
        self.still();
    }

    /// The error card; `another`: there is another source to offer.
    pub fn error(&self, msg: &str, another: bool) { let mut s = self.st.lock().unwrap(); s.error = Some(msg.into()); s.another = another; s.err_focus = 0; s.watch = s.paused_youtube(); s.loaded = false; s.asked = None; }
    /// (never waits: the UI thread asks all the time, and an mpv that hangs may hold the state)
    /// The stream opened, but nothing has moved since `at` (its sound or picture was refused).
    pub fn stuck(&self, at: f64) -> bool { let s = self.st.lock().unwrap(); s.loaded && !s.paused && !s.closed && s.pos < at + 0.5 && s.moved.is_some_and(|t| t.elapsed() > Duration::from_millis(2500)) }
    /// What follows became known after the start (Up Next).
    pub fn set_next(&self, t: String) { self.st.lock().unwrap().play.next = t; }
    pub fn toast(&self, text: &str) { self.st.lock().unwrap().toast = Some((text.into(), Instant::now())); }
    pub fn closed(&self) -> bool { self.st.try_lock().is_ok_and(|s| s.closed || s.quitting) }
    pub fn quit(&self) {
        let (st, tx, child) = (self.st.clone(), self.tx.clone(), self.child.clone());
        if let Ok(mut s) = st.try_lock() { quit(&mut s, &tx); } else { let st = st.clone(); std::thread::spawn(move || quit(&mut st.lock().unwrap(), &tx)); }
        std::thread::spawn(move || end(&child));
    }
    /// A remote key from elsewhere (the gamepad): "up" "down" "left" "right" "ok" "back" "playpause".
    pub fn key(&self, k: &str) {
        // keys normally go round through mpv: one that is not answering cannot keep the viewer in
        if matches!(k, "back" | "close") && gone_quiet(&self.st) { return self.quit(); }
        if k == "playpause" { return send(&self.tx, json!(["cycle", "pause"])); }
        send(&self.tx, json!(["script-message", "ltv", k]));
    }
    pub fn set_pills(&self, on: [bool; 3]) { self.st.lock().unwrap().pill_on = on; }
}

/// mpv has said nothing for DEAF. (The state held for a moment is not silence: nothing that waits on mpv holds it.)
fn gone_quiet(st: &Mutex<St>) -> bool {
    match st.try_lock() {
        Ok(s) => s.heard.is_some_and(|t| t.elapsed() > DEAF),
        Err(e) => matches!(e, std::sync::TryLockError::Poisoned(_)),
    }
}

fn renew(s: &mut St, tx: &Tx, p: &Play) -> u64 {
    s.loaded = false; s.error = None; s.stage = "Starting playback".into(); s.step = 2; s.pos = p.start; s.dur = 0.0; s.next_sent = false; s.upnext_off = false; s.intro_done = false;
    s.credits_at = None; s.chapters.clear(); s.seen = false; s.again = false; s.moved = None; s.scrub = None; s.sought = None; s.info_on = false; s.waiting = false;
    s.last_report = None; s.play = p.clone(); s.play.subs.clear(); s.no += 1; s.checked = false; s.entry = None; s.asked = Some(Instant::now()); s.since = s.asked; s.still = false; s.menu = None;
    let show = s.show(); s.want = [s.prefs.lang(&show, "audio"), s.prefs.lang(&show, "subs")];
    s.sub_delay = 0; send(tx, json!(["set_property", "sub-delay", 0])); send(tx, json!(["set_property", "sid", "no"]));
    s.no
}

/// What mpv says.
fn event(s: &mut St, hub: &Hub, v: &Value, out: &mut Vec<Event>) {
    let tx = &hub.tx;
    // the answer to our loadfile: which entry is ours
    if v["event"].is_null() {
        if let (Some(id), true) = (v["data"]["playlist_entry_id"].as_i64(), s.no > 0 && v["request_id"].as_u64() == Some(s.no)) { s.entry = Some((id, id + 1)); }
        return;
    }
    let of = v["playlist_entry_id"].as_i64().unwrap_or(-1);
    let d = &v["data"]; let num = d.as_f64();
    match v["event"].as_str() {
        Some("property-change") => match v["name"].as_str().unwrap_or("") {
            "pause" => {
                s.paused = d.as_bool().unwrap_or(false); s.paused_at = s.paused.then(Instant::now); s.moved = Some(Instant::now());
                if s.paused { s.shown_at = Some(Instant::now()); if s.band.is_none() { s.band = Some(Band::Chain); s.focus = 2; } if s.loaded { out.push(Event::Progress { pos: s.pos, dur: s.dur }); } }
            }
            // (not while another stream is on its way: the old one's last word is not the new one's place)
            "time-pos" => if let (Some(t), true) = (num, s.loaded) {
                if (t - s.pos).abs() > 0.001 { s.moved = Some(Instant::now()); }
                if s.again && t > s.play.start + 60.0 { s.again = false; }
                s.pos = t;
            }
            "duration" => if let (Some(t), false) = (num, !s.mine(s.cur)) { s.dur = t; }
            "track-list" => { s.tracks = tracks(d); for c in s.choose() { send(tx, c); } }
            "chapter-list" => s.chapters = d.as_array().into_iter().flatten().filter_map(|c| Some((c["time"].as_f64()?, c["title"].as_str().unwrap_or("").to_string()))).collect(),
            "osd-width" => s.w = num.unwrap_or(0.0),
            "osd-height" => s.h = num.unwrap_or(0.0),
            "display-fps" => s.fps = num.filter(|f| *f > 1.0).unwrap_or(60.0),
            "paused-for-cache" => { s.waiting = d.as_bool().unwrap_or(false); s.waited = 0; }
            "cache-buffering-state" => s.waited = d.as_i64().unwrap_or(0),
            // the receiver is back: the sound with it
            "current-ao" => { s.silent = d.as_str().is_none_or(|a| a == "null"); }
            "audio-device-list" if !s.no_audio && s.loaded && s.silent => send(tx, json!(["ao-reload"])),
            "fullscreen" => { s.fs = d.as_bool().unwrap_or(false); if s.fs { (s.mx, s.my) = (-1000.0, -1000.0); } }
            "mouse-pos" if s.fs => {}
            "mouse-pos" => { s.mx = d["x"].as_f64().unwrap_or(0.0); s.my = d["y"].as_f64().unwrap_or(0.0); }
            k if s.info_on && INFO.contains(&k) => { s.info.insert(k.into(), d.clone()); }
            _ => {}
        },
        Some("start-file") => s.cur = of,
        // a playlist: its entries are ours too
        Some("end-file") if v["reason"] == "redirect" => if let (true, Some(a)) = (s.mine(of), v["playlist_insert_id"].as_i64()) { s.entry = Some((a, a + v["playlist_insert_num_entries"].as_i64().unwrap_or(1).max(1))); },
        // the loader's still, or the last words of the file before
        Some("end-file") if !s.mine(of) => {}
        Some("file-loaded" | "playback-restart") if !s.mine(s.cur) => {}
        Some("file-loaded") => if !s.play.subs.is_empty() { add_subs(hub, s.no, s.play.subs.clone()); },
        Some("playback-restart") if !s.loaded && s.asked.is_some() => {
            s.loaded = true; s.seen = true; s.since = None; s.moved = Some(Instant::now()); s.stage.clear(); s.error = None; s.band = None;
            if !s.again { s.badge_at = Some(Instant::now()); }
            if let Some(t) = s.asked.take() { eprintln!("player: first frame {:.1} s after the stream was asked for ({})", t.elapsed().as_secs_f64(), if s.play.ytdl { "yt-dlp" } else { "direct" }); }
        }
        Some("end-file") => match v["reason"].as_str().unwrap_or("") {
            "eof" if s.whole() => {
                s.loaded = false; s.stage.clear();
                out.push(Event::Ended { pos: s.pos, dur: s.dur, eof: true, error: false });
                if s.sleep == 4 { s.slept = true; quit(s, tx); }
                else if s.has_next() { if !s.next_sent { s.next_sent = true; out.push(Event::Next); } }
                else { quit(s, tx); }   // the end: back to the launcher
            }
            why @ ("eof" | "error") if (s.loaded || s.asked.is_some()) && !s.quitting => {
                let m = if why == "eof" { "the stream ended early".to_string() } else { format!("the stream failed ({})", v["file_error"].as_str().unwrap_or("no reason given")) };
                fail(s, hub, &m, out);
            }
            "quit" if s.loaded => { s.loaded = false; out.push(Event::Ended { pos: s.pos, dur: s.dur, eof: false, error: false }); }
            _ => {}
        },
        Some("client-message") if v["args"][0] == "ltv" => {
            let act = match v["args"][1].as_str().unwrap_or("") { "click" if s.fs => "ok", "move" if s.fs => return, a => a }.to_string();
            if let (Some(_), "move") = (s.menu, act.as_str()) { if let Hit::Menu(i) = s.hit() { s.menu = Some(i); } }
            else if act == "move" { s.shown_at = Some(Instant::now()); s.band = None; }
            else { key(s, tx, &act, out); }
            if let Some(m) = s.menu { s.menu_row = m; }
        }
        _ => {}
    }
}

/// The display's shorter side as it is now (0: unknown), for what is worth fetching.
pub fn screen() -> u32 { display().map_or(0, |(w, h)| w.min(h) as u32) }

/// The main display's mode, in its own pixels.
#[cfg(windows)]
fn display() -> Option<(f64, f64)> {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    let mut m: DEVMODEW = unsafe { std::mem::zeroed() }; m.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    (unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut m) } != 0).then_some((m.dmPelsWidth as f64, m.dmPelsHeight as f64))
}
#[cfg(not(windows))]
fn display() -> Option<(f64, f64)> { None }

/// What time brings: the intro, the stall, the sleep timer, Up Next, the place for Continue Watching.
fn tick(s: &mut St, hub: &Hub, out: &mut Vec<Event>) {
    let tx = &hub.tx;
    let now = Instant::now();
    if s.loaded && !s.intro_done { if let Some((a, b)) = s.intro() { if s.pos >= a && s.pos < b - 3.0 && s.pos < a + 20.0 {
        s.intro_done = true; send(tx, json!(["seek", b, "absolute"])); s.toast = Some(("Skipped intro".into(), now)); } } }
    if s.sleep_at.is_some_and(|t| t <= now) { s.sleep_at = None; s.slept = true; quit(s, tx); }
    if s.stands() {
        let jump = s.sought.map(|x| x.1);
        if s.pushed != jump {
            eprintln!("player: the picture stands at {:.0} s after a jump, pushed", s.pos);
            s.pushed = jump; s.moved = Some(now); send(tx, json!(["seek", s.pos, "absolute"]));
        } else { fail(s, hub, "the picture stood still after a jump", out); }
    }
    if s.play.ytdl && !s.loaded && !s.quitting && s.error.is_none() && s.since.is_some_and(|t| t.elapsed() > LOADER) { give_up(s, tx); }
    if s.dead() { fail(s, hub, if s.asked.is_some() { "no picture came" } else { "the picture stood still" }, out); }
    if let Some(c) = s.scrub {
        if c.to != c.sent && c.at.elapsed() > Duration::from_millis(280) { send(tx, json!(["seek", c.to, "absolute"])); s.sought = Some((c.to, now)); s.scrub = Some(Scrub { sent: c.to, ..c }); s.moved = Some(now); }
        else if c.to == c.sent && c.at.elapsed() > Duration::from_millis(900) && ((s.pos - c.to).abs() < 8.0 || c.at.elapsed() > Duration::from_secs(8)) { s.scrub = None; s.shown_at = Some(now); }
    }
    if s.loaded && s.has_next() { match s.credits() {
        Some(c) if s.pos >= c => if s.credits_at.is_none_or(|x| s.pos < x) { s.credits_at = Some(s.pos); }
        _ => s.credits_at = None,
    } }
    if s.upnext() == Some(0) && !s.next_sent { s.next_sent = true; out.push(Event::Next); }
    if s.loaded && !s.paused && s.last_report.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) { s.last_report = Some(now); out.push(Event::Progress { pos: s.pos, dur: s.dur }); }
    // subtitles stay clear of the controls
    let at = s.sub_target(); if at != s.sub_at { s.sub_at = at; send(tx, json!(["set_property", "sub-pos", at])); }
    let side = s.sub_aside(); if side != s.sub_side {
        s.sub_side = side;
        send(tx, json!(["set_property", "sub-align-x", if side == 1 { "left" } else { "center" }])); send(tx, json!(["set_property", "sub-visibility", side != 2]));
    }
    // the display changed its mode under us (the receiver, 1080p <-> 720p): mpv does not notice and keeps the old size until
    // full screen is set anew
    if s.back_to_fs { s.back_to_fs = false; send(tx, json!(["set_property", "fullscreen", true])); s.unfit = Some(now); return; }
    if s.display_at.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
        s.display_at = Some(now);
        if let Some((w, h)) = display() { if s.dw > 0.0 && (w, h) != (s.dw, s.dh) { s.unfit = Some(now); s.refits = 0; } (s.dw, s.dh) = (w, h); }
    }
    if s.fs && s.unfit.is_some_and(|t| t.elapsed() > Duration::from_millis(700)) {
        if (s.w, s.h) == (s.dw, s.dh) || s.refits >= 3 { s.unfit = None; }
        else {
            eprintln!("player: the display is {} x {} now, the window {} x {}: fitted again", s.dw, s.dh, s.w, s.h);
            s.refits += 1; s.back_to_fs = true; send(tx, json!(["set_property", "fullscreen", false]));
        }
    }
}

/// The stream panel's numbers are watched only while it is open.
fn info(s: &mut St, tx: &Tx, on: bool) {
    s.info_on = on; s.menu = None;
    if on { s.info.clear(); }
    for (i, p) in INFO.iter().enumerate() { let id = 100 + i; send(tx, if on { json!(["observe_property", id, p]) } else { json!(["unobserve_property", id]) }); }
}

/// The box's remote rules (Osd.key): three bands (pills, timeline, necklace); Up/Down change band, Left/Right move (on
/// the timeline and on the bare picture: seek, faster while held), OK acts, Back hides the OSD, then leaves.
fn key(s: &mut St, tx: &Tx, k: &str, out: &mut Vec<Event>) {
    let live = s.play.live;
    // channel keys work on the loader and the error card too: surfing does not wait for a picture
    if s.play.zap && s.menu.is_none() {
        let z = match k { "up" | "down" | "chup" | "chdn" => Some(k), "left" if s.band.is_none() && s.error.is_none() => Some("last"), k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => Some(k), _ => None };
        if let Some(z) = z { out.push(Event::Zap(z.into())); return; }
    }
    // channel up / down and numbers elsewhere: main.rs's
    if matches!(k, "chup" | "chdn") || (k.len() == 1 && k.as_bytes()[0].is_ascii_digit()) { out.push(Event::Action(k.into())); return; }
    if s.error.is_some() {
        let b = s.errs();
        match k {
            "left" => s.err_focus = s.err_focus.saturating_sub(1),
            "right" => s.err_focus = (s.err_focus + 1).min(b.len() - 1),
            "ok" | "click" => {
                let i = if k == "click" { match s.hit() { Hit::Err(i) => i, _ => return } } else { s.err_focus };
                match b.get(i) { Some(0) => out.push(Event::Action("retry".into())), Some(1) => out.push(Event::Action("another".into())), Some(3) => out.push(Event::Action("watch".into())), _ => quit(s, tx) }
            }
            "back" | "close" => quit(s, tx),
            _ => {}
        }
        return;
    }
    if !s.loaded { if matches!(k, "back" | "close") { quit(s, tx); } return; }
    if s.info_on { match k { "close" => quit(s, tx), "back" | "ok" | "click" | "info" | "menu" | "left" => info(s, tx, false), _ => {} } return; }
    if let Some(row) = s.menu {
        let n = s.menu_rows().len();
        let last = row == n - 1;
        match k {
            "up" => s.menu = Some(row.saturating_sub(1)),
            "down" => s.menu = Some((row + 1).min(n - 1)),
            "ok" | "right" if last => info(s, tx, true),
            "left" | "right" => for c in s.menu_turn(if k == "left" { -1 } else { 1 }) { send(tx, c); },
            "click" => match s.hit() { Hit::Menu(i) if i == n - 1 => info(s, tx, true), Hit::Menu(i) => { s.menu = Some(i); for c in s.menu_turn(1) { send(tx, c); } } _ => s.menu = None },
            "close" => quit(s, tx),
            _ => { s.menu = None; s.shown_at = None; s.band = None; }
        }
        return;
    }
    let was_shown = s.shown_at.is_some_and(|t| t.elapsed() < HIDE) || s.paused;
    s.shown_at = Some(Instant::now());
    let npills = s.pills().len();
    let act = |s: &mut St, id: &str, out: &mut Vec<Event>| match id {
        "play" => send(tx, json!(["cycle", "pause"])),
        "back" | "fwd" if !live => if let Some(c) = s.seek_by(if id == "back" { -1 } else { 1 }) { send(tx, c); },
        "menu" => { s.menu = Some(0); s.scrub = None; }
        "next" if s.has_next() => { if !s.next_sent { s.next_sent = true; out.push(Event::Next); } }
        "next" if !live => send(tx, json!(["seek", 0, "absolute"])),
        _ => {}
    };
    let pill = |s: &mut St, i: usize, out: &mut Vec<Event>| {
        let id = ["mylist", "like", "dislike"][i];
        s.pill_on[i] = !s.pill_on[i];
        if s.pill_on[i] && i == 1 { s.pill_on[2] = false; }
        if s.pill_on[i] && i == 2 { s.pill_on[1] = false; }
        let on = s.pill_on[i];
        s.toast = Some((match (i, on) { (0, true) => "Added to My List", (0, false) => "Removed from My List", (1, true) => "Liked", (2, true) => "Not for me", _ => "Rating cleared" }.into(), Instant::now()));
        out.push(Event::Pill(id.into(), on));
    };
    match k {
        "click" => match s.hit() {
            Hit::Disc(i) => act(s, CHAIN[i].0, out),
            Hit::Pill(i) => pill(s, i, out),
            Hit::Seek(f) if !live => send(tx, json!(["seek", f * s.dur, "absolute"])),
            _ => send(tx, json!(["cycle", "pause"])),
        },
        "ok" if s.upnext().is_some() => { if !s.next_sent { s.next_sent = true; out.push(Event::Next); } }
        // OK while seeking: there, now
        "ok" if s.scrub.is_some_and(|c| c.to != c.sent) => if let Some(c) = s.scrub.as_mut() { c.sent = c.to; send(tx, json!(["seek", c.to, "absolute"])); },
        "ok" => match s.band {
            None if !was_shown => { s.band = Some(Band::Chain); s.focus = 2; }
            None => { s.band = Some(Band::Chain); s.focus = 2; act(s, "play", out) }
            Some(Band::Chain) => act(s, CHAIN[s.focus].0, out),
            Some(Band::Pills) => pill(s, s.focus, out),
            Some(Band::Timeline) => send(tx, json!(["cycle", "pause"])),
        },
        "up" | "down" => {
            let order: Vec<Band> = if npills > 0 { vec![Band::Pills, Band::Timeline, Band::Chain] } else { vec![Band::Timeline, Band::Chain] };
            let cur = s.band.unwrap_or(Band::Chain);
            if s.band.is_none() { s.band = Some(Band::Chain); s.focus = 2; return; }
            let i = order.iter().position(|b| *b == cur).unwrap_or(order.len() - 1);
            let j = if k == "up" { i.saturating_sub(1) } else { (i + 1).min(order.len() - 1) };
            s.band = Some(order[j]);
            s.focus = match order[j] { Band::Chain => 2, _ => 0 };
        }
        "left" | "right" => {
            let d: i64 = if k == "left" { -1 } else { 1 };
            match s.band {
                Some(Band::Chain) => s.focus = (s.focus as i64 + d).clamp(0, 4) as usize,
                Some(Band::Pills) => s.focus = (s.focus as i64 + d).clamp(0, npills as i64 - 1) as usize,
                _ if !live => if let Some(c) = s.seek_by(d) { send(tx, c); },
                _ => {}
            }
        }
        "back" if s.upnext().is_some() => { s.upnext_off = true; s.shown_at = None; }
        // Back while the playhead travels: stay where the picture is
        "back" if s.scrub.is_some_and(|c| c.to != c.sent) => { s.scrub = None; }
        "back" if s.band.is_some() || (was_shown && !s.paused) => { s.band = None; s.shown_at = None; s.scrub = None; }
        "back" | "close" => quit(s, tx),
        "next" => act(s, "next", out),
        "menu" => act(s, "menu", out),
        "info" => info(s, tx, true),
        "prev" if !live => send(tx, json!(["seek", 0, "absolute"])),
        "audio" => { send(tx, json!(["cycle", "audio"])); s.toast = Some(("Next audio track".into(), Instant::now())); }
        "cc" => { s.menu = Some(1); for c in s.menu_turn(1) { send(tx, c); } let r = s.menu_rows(); s.menu = None; s.toast = Some((format!("Subtitles: {}", r[1].1[r[1].2]), Instant::now())); }
        _ => {}
    }
}

/// Our own child, asked to quit: put down if it has not after 3 s.
fn end(child: &Mutex<Option<Child>>) {
    for _ in 0..60 {
        { let mut c = child.lock().unwrap(); match c.as_mut().map(|c| c.try_wait()) { Some(Ok(None)) => {} _ => { *c = None; return; } } }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(mut c) = child.lock().unwrap().take() { eprintln!("player: mpv did not quit in 3 s: ended"); let _ = c.kill(); let _ = c.wait(); }
}

impl Drop for Player {
    fn drop(&mut self) {
        let (tx, child, dir) = (self.tx.clone(), self.child.clone(), std::mem::take(&mut self.dir));
        // (as the process ends no thread can start: mpv then goes with the app's job object)
        let _ = std::thread::Builder::new().spawn(move || {
            let c = child.clone(); let e = std::thread::spawn(move || end(&c));
            send(&tx, json!(["quit"]));
            let _ = e.join();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    impl St { fn settle(&mut self) { while self.animate(0.05) {} } }

    #[test]
    fn a_broken_stream_is_opened_again_once_at_the_same_second() {
        let mut s = St { loaded: true, seen: true, dur: 6000.0, pos: 1234.5, ..Default::default() };
        assert!(!s.whole(), "an early end is not the end");
        assert!(s.broke() && s.play.start == 1234.5 && s.asked.is_some(), "again, at the same second");
        assert!(!s.broke() && s.play.start == 1234.5, "then the next source, the place kept");
        let mut s = St { asked: Some(Instant::now()), play: Play { start: 77.0, ..Default::default() }, ..Default::default() };
        assert!(!s.broke() && s.play.start == 77.0, "a stream that never showed a picture has no second chance");
        let s = St { loaded: true, seen: true, dur: 6000.0, pos: 5950.0, ..Default::default() }; assert!(s.whole());
        let s = St { loaded: true, seen: true, dur: 0.0, play: Play { live: true, ..Default::default() }, ..Default::default() }; assert!(!s.whole(), "live never ends by itself");
    }

    /// A hub that writes to memory: what mpv would be told.
    fn hub(st: St, check: fn(&str) -> Option<&'static str>) -> (Hub, Arc<Mutex<Vec<u8>>>, Arc<Mutex<Vec<Event>>>) {
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W { fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) } fn flush(&mut self) -> std::io::Result<()> { Ok(()) } }
        let (sent, got) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![]))); let g = got.clone();
        (Hub { st: Arc::new(Mutex::new(st)), tx: Arc::new(Mutex::new(Box::new(W(sent.clone())))), on: Arc::new(move |e| g.lock().unwrap().push(e)), check }, sent, got)
    }
    fn said(b: &Arc<Mutex<Vec<u8>>>) -> String { String::from_utf8(b.lock().unwrap().clone()).unwrap() }
    const BAD_SUBS: [&str; 5] = [r"\\host\share\a.srt", "//host/share/a.srt", "file:///C:/a.srt", "https://192.168.1.10/a.srt", "https://127.0.0.1/a.srt"];

    #[test]
    fn late_words_of_the_file_before_do_nothing() {
        let (h, sent, _) = hub(St::default(), blocked);
        let mut s = h.st.lock().unwrap(); let mut out = vec![];
        event(&mut s, &h, &json!({"event": "start-file", "playlist_entry_id": 4}), &mut out);
        let p = Play { url: "https://example.com/new.mkv".into(), start: 300.0, subs: vec![("en".into(), BAD_SUBS[0].into())], ..Default::default() };
        let no = renew(&mut s, &h.tx, &p);
        assert!(s.play.subs.is_empty() && !s.checked, "unchecked addresses are not even kept");
        let old = |s: &mut St, out: &mut Vec<Event>| for v in [json!({"event": "file-loaded"}), json!({"event": "playback-restart"}), json!({"event": "end-file", "reason": "error", "playlist_entry_id": 4}), json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 4})] { event(s, &h, &v, out); };
        old(&mut s, &mut out);
        s.play.subs = vec![("en".into(), "https://example.com/a.srt".into())]; s.checked = true;
        assert!(begin(&mut s, &h.tx));
        old(&mut s, &mut out);
        event(&mut s, &h, &json!({"request_id": no, "error": "success", "data": {"playlist_entry_id": 5}}), &mut out);
        old(&mut s, &mut out);   // mpv may answer before the old file's last events are through
        assert!(out.is_empty() && !s.loaded && !s.seen && s.asked.is_some() && s.no == no);
        assert!(!said(&sent).contains("sub-add"));
        // its own events do count, through a playlist too
        event(&mut s, &h, &json!({"event": "start-file", "playlist_entry_id": 5}), &mut out);
        event(&mut s, &h, &json!({"event": "end-file", "reason": "redirect", "playlist_entry_id": 5, "playlist_insert_id": 6, "playlist_insert_num_entries": 1}), &mut out);
        event(&mut s, &h, &json!({"event": "start-file", "playlist_entry_id": 6}), &mut out);
        event(&mut s, &h, &json!({"event": "playback-restart"}), &mut out);
        assert!(s.loaded && s.seen);
    }

    #[test]
    fn a_local_subtitle_never_reaches_mpv() {
        let (h, sent, _) = hub(St { no: 1, play: Play { url: "x".into(), ..Default::default() }, ..Default::default() }, |u| if u == "x" { None } else { blocked(u) });
        let subs: Vec<_> = BAD_SUBS.map(|u| ("en".to_string(), u.to_string())).to_vec();
        check_and_begin(&h, 1, subs.clone()).join().unwrap();
        assert!(said(&sent).contains("loadfile") && h.st.lock().unwrap().play.subs.is_empty(), "the stream opens without them");
        add_subs(&h, 1, subs).join().unwrap();   // even if they got into the list
        assert!(!said(&sent).contains("sub-add"));
    }

    #[test]
    fn a_retry_is_checked_again() {
        let (h, sent, got) = hub(St { loaded: true, seen: true, dur: 6000.0, pos: 1234.5, play: Play { url: "http://192.168.1.10/a.mkv".into(), ..Default::default() }, ..Default::default() }, blocked);
        { let mut s = h.st.lock().unwrap(); assert!(!begin(&mut s, &h.tx), "never checked: refused"); assert!(s.broke()); }
        let no = h.st.lock().unwrap().no;
        check_and_begin(&h, no, vec![]).join().unwrap();
        assert!(!said(&sent).contains("loadfile"));
        assert_eq!(*got.lock().unwrap(), [Event::Ended { pos: 1234.5, dur: 0.0, eof: false, error: true }], "the next source, at the same second");
        // an address that passes is opened again at the same second
        let (h, sent, _) = hub(St { loaded: true, seen: true, dur: 6000.0, pos: 1234.5, play: Play { url: "x".into(), ..Default::default() }, ..Default::default() }, |_| None);
        let no = { let mut s = h.st.lock().unwrap(); assert!(s.broke()); s.no };
        check_and_begin(&h, no, vec![]).join().unwrap();
        assert!(said(&sent).contains("start=1234.5"));
        check_and_begin(&h, no - 1, vec![]).join().unwrap();
        assert_eq!(said(&sent).matches("loadfile").count(), 1, "an older play's check opens nothing");
    }

    #[test]
    fn the_arrows_seek_at_once_and_faster_while_held() {
        let mut s = St { loaded: true, seen: true, dur: 7200.0, pos: 100.0, ..Default::default() };
        assert_eq!(s.seek_by(1), Some(json!(["seek", 110.0, "absolute"])));
        for _ in 0..5 { assert_eq!(s.seek_by(1), None, "the rest waits for the hand to stop"); }
        assert_eq!(s.at(), 160.0);
        for _ in 0..20 { s.seek_by(1); }
        assert!(s.at() > 500.0, "held: faster ({})", s.at());
        for _ in 0..300 { s.seek_by(1); }
        assert_eq!(s.at(), 7197.0, "never past the end");
        assert_eq!(step(40, 300.0), 10.0, "short videos keep small steps");
    }

    #[test]
    fn chapters_name_the_opening_and_the_credits() {
        let ch: Vec<(f64, String)> = [(0.0, "Cold Open"), (90.0, "Opening"), (180.0, "Part A"), (1300.0, "Ending")].map(|(t, n)| (t, n.to_string())).to_vec();
        assert_eq!((chapter_span(&ch, 1400.0, false), chapter_span(&ch, 1400.0, true)), (Some((90.0, 180.0)), Some((1300.0, 1400.0))));
        assert_eq!(chapter_span(&[(0.0, "Introduction".into()), (30.0, "Chapter 2".into())], 1400.0, false), None);
        let mut s = St { loaded: true, dur: 1400.0, pos: 1303.0, chapters: ch, credits_at: Some(1301.0), play: Play { next: "S1".into(), ..Default::default() }, ..Default::default() };
        assert_eq!((s.credits(), s.upnext()), (Some(1300.0), Some(10)));
        s.sleep = 4; assert_eq!(s.upnext(), None, "asleep when this ends");
        assert_eq!(s.sub_aside(), 0); s.menu = Some(0); assert_eq!(s.sub_aside(), 2); s.menu = Some(1); assert_eq!(s.sub_aside(), 1);
    }

    #[test]
    fn a_shows_languages_come_back() {
        let f = std::env::temp_dir().join(format!("ltv-player-{}.json", std::process::id()));
        let t = json!([{"type": "audio", "id": 1, "lang": "eng", "selected": true}, {"type": "audio", "id": 2, "lang": "ja"}, {"type": "sub", "id": 1, "lang": "en"}]);
        let mut s = St { tracks: tracks(&t), menu: Some(0), speed: 1, play: Play { title: "Bebop".into(), ..Default::default() }, prefs: Prefs::read(f.clone()), ..Default::default() };
        s.menu_turn(1); s.menu = Some(1); s.menu_turn(1);
        let p = Prefs::read(f.clone()); let _ = std::fs::remove_file(&f);
        let mut s = St { tracks: tracks(&t), want: [p.lang("bebop", "audio"), p.lang("bebop", "subs")], ..Default::default() };
        assert_eq!(s.choose(), vec![json!(["set_property", "aid", 2]), json!(["set_property", "sid", 1])]);
        assert!(s.choose().is_empty(), "once: a later choice stays");
        let y = tracks(&json!([{"type": "audio", "id": 1, "title": "251-18 - audio only (English (US) original (default), medium)", "selected": true}, {"type": "audio", "id": 2, "title": "251-1 - audio only (Hindi, medium)"}, {"type": "audio", "id": 3, "title": "140-18 - audio only (English (US) original (default), medium)"}]));
        assert_eq!(y.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["English (US)", "Hindi"]);
    }

    #[test]
    fn art_never_reaches_a_local_address() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(art_agent().get(&format!("http://localhost:{port}/a.png")).call().is_err());
        assert!(l.accept().is_err(), "nothing connected to the local server");
    }

    #[test]
    fn only_public_web_addresses_reach_mpv() {
        for bad in [r"\\host\share\a.mkv", "//host/share/a.mkv", "file:///C:/x.mkv", "C:\\x.mkv", "smb://host/a", "http://192.168.1.1/a.m3u8",
                    "https://u@127.0.0.1:8080/x", "https://user:pw@example.com/a", "ftp://example.com/a", ""] {
            assert!(!net_ok(bad), "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_pipe_name_is_unguessable_and_a_squatter_is_refused() {
        let (a, b) = (pipe::name(), pipe::name());
        assert_ne!(a, b);
        assert_eq!(a.rsplit('-').next().unwrap().len(), 32, "128 random bits");
        // a server we did not start (this test process plays the squatter): connecting as if mpv were pid 4 must fail
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = std::ffi::OsStr::new(&a).encode_wide().chain([0]).collect();
        let h = unsafe { windows_sys::Win32::System::Pipes::CreateNamedPipeW(w.as_ptr(), 3, 0, 1, 4096, 4096, 0, std::ptr::null()) };
        assert!(h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE);
        assert!(connect(&a, 4).is_err(), "server pid is not mpv's");
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    }

    #[test]
    fn the_menu_names_and_switches_the_tracks() {
        let mut s = St { loaded: true, dur: 3000.0, pos: 5.0, speed: 1, w: 1920.0, h: 1080.0, menu: Some(0), ..Default::default() };
        s.tracks = tracks(&json!([{"type": "video", "id": 1}, {"type": "audio", "id": 1, "lang": "eng", "selected": true}, {"type": "audio", "id": 2, "lang": "ja"}, {"type": "sub", "id": 1, "lang": "en", "title": "en"}, {"type": "sub", "id": 2}]));
        let r = s.menu_rows();
        assert_eq!((r[0].1.join(","), r[0].2, r[1].1.join(","), r[1].2), ("English,Japanese".into(), 0, "Off,English,Track 2".into(), 0));
        assert_eq!(s.menu_turn(1), vec![json!(["set_property", "aid", 2])]);
        s.menu = Some(1);
        assert_eq!(s.menu_turn(1), vec![json!(["set_property", "sid", 1])]);
        assert_eq!(s.menu_turn(-1), vec![json!(["set_property", "sid", "no"])]);
        s.menu = Some(2);
        assert_eq!(s.menu_turn(1), vec![json!(["set_property", "speed", 1.25])]);
        s.menu = Some(5); assert!(s.menu_turn(-1).is_empty() && s.sleep == 4 && s.sleep_at.is_none(), "when this ends");
        assert!(s.menu_turn(-1).is_empty() && s.sleep == 3 && s.sleep_at.is_some());
        let n = s.menu_rows().len(); let (x0, top, _) = s.menu_box(n); (s.mx, s.my) = (x0 + 9.0, top + s.menu_h(n) + 9.0);
        s.settle();
        assert_eq!(s.hit(), Hit::Menu(1)); assert!(s.draw().contains("PLAYBACK"));
    }

    #[test]
    fn the_osd_draws_the_box_layout_and_hits_what_it_draws() {
        let mut s = St { play: Play { title: "Breaking {Bad}".into(), eyebrow: "S1 · E2".into(), next: "S1 · E3".into(), pills: true, ..Default::default() }, w: 1920.0, h: 1080.0, ..Default::default() };
        s.settle();
        assert!(s.draw().contains("Finding the best stream") && s.draw().contains("Back  cancels"), "the loader before the first frame");
        assert!(!s.draw().contains("{Bad}"), "titles cannot inject ASS tags");
        s.loaded = true; s.dur = 3000.0; s.pos = 1500.0; s.shown_at = Some(Instant::now());
        let (cx, cy, _) = s.disc(2);
        (s.mx, s.my) = (cx, cy);
        assert_eq!(s.hit(), Hit::Disc(2), "the pointer on Play");
        assert_eq!(cy, 930.0, "Play hangs at the box's y");
        (s.mx, s.my) = (960.0, 790.0);
        assert!(matches!(s.hit(), Hit::Seek(f) if (f - 0.5).abs() < 0.01), "the timeline seeks where it is clicked");
        let (px, py, _) = s.pill_box(0); (s.mx, s.my) = (px + 5.0, py + 5.0);
        assert_eq!(s.hit(), Hit::Pill(0));
        s.settle();
        assert!(s.draw().contains("My List"));
        s.shown_at = None; (s.mx, s.my) = (0.0, 0.0);
        assert!(!s.shown(), "hidden while it plays untouched");
        s.pos = 2995.0;
        assert_eq!(s.upnext(), Some(5)); s.settle(); assert!(s.draw().contains("UP NEXT"));
        let was = std::mem::replace(&mut s.play.next, "A very long title that would run right across the countdown ring".into());
        let drawn = s.draw();
        let line = drawn.lines().skip_while(|l| !l.contains("UP NEXT")).nth(1).unwrap();
        assert!(line.ends_with('\u{2026}') && !line.contains("countdown ring"), "the title stops short of the ring: {line}");
        s.play.next = was;
        s.error = Some("No stream found".into()); s.settle();
        assert!(!s.draw().contains("Another source"), "only offered when there is one"); s.another = true;
        assert!(s.draw().contains("Try again") && s.draw().contains("Another source"));
        assert!(wrap("one two three four five six seven", 10.0, 100.0, 2).len() == 2);
    }

    /// Real mpv on the real screen with generated videos, no sound (tools/pc/pc screen): `<test exe> on_screen --ignored --nocapture`.
    /// LTV_QA = a folder with mpv\, fonts\, vid\ and shots\. Only here the address check is another: `load` refuses local files, as it must.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        let (evs, data) = (Arc::new(Mutex::new(vec![])), q.join("pdata"));
        std::fs::create_dir_all(&data).unwrap(); let _ = std::fs::remove_file(data.join("player.json"));
        let wait = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
        let vid = |f: &str| q.join("vid").join(f).display().to_string();
        let play = |f: &str| Play { title: "The Long Way Home".into(), eyebrow: "S1 \u{b7} E2 \u{b7} Night Train".into(), detail: "1080p \u{b7} TEST".into(), meta: "2026".into(), plot: "A generated picture stands in for the episode, so nothing of anyone's is played and nothing makes a sound.".into(), url: vid(f), next: "S1 \u{b7} E3".into(), pills: true, accent: [0x7F, 0xB4, 0xFF], ..Default::default() };
        let open = |p: Play| { let e = evs.clone(); Player::open_with(|_| None, &q.join("mpv").join("mpv.exe"), None, &q.join("fonts"), &data, p, "Finding the best stream", true, move |x| { println!("event {x:?}"); e.lock().unwrap().push(x); }).unwrap() };
        let go = |pl: &Arc<Player>, p: Play| pl.load(p);
        let shot = |n: &str| {
            use std::os::windows::process::CommandExt;
            let _ = Command::new("powershell").creation_flags(0x0800_0000).args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(q.join("shot.ps1")).arg(q.join("shots").join(format!("{n}.png"))).status();
        };
        let t = Instant::now();
        let pl = open(play("")); send(&pl.tx, json!(["set_property", "ontop", true])); println!("open: {} ms", t.elapsed().as_millis()); wait(0.6); shot("1-loader");
        go(&pl, play("hevc10.mkv")); wait(2.0); shot("2-badge");
        let see = |k: &str| { let s = pl.st.lock().unwrap(); println!("{k}: pos {:.1} dur {:.1} loaded {} scrub {} subs at {} window {}x{} display {}x{} tracks {:?}", s.pos, s.dur, s.loaded, s.scrub.is_some(), s.sub_at, s.w, s.h, s.dw, s.dh, s.tracks.iter().filter(|t| t.on).map(|t| t.name.clone()).collect::<Vec<_>>()); };
        pl.key("cc"); wait(1.2); see("subtitles on"); shot("3-subs");
        pl.key("up"); wait(0.6); see("controls"); shot("4-osd");
        pl.key("back"); wait(0.5); pl.key("right"); wait(0.4); see("one press");
        for _ in 0..7 { pl.key("right"); wait(0.1); } see("held"); shot("5-scrub"); wait(1.6); see("landed");
        pl.key("menu"); wait(0.5); for _ in 0..2 { pl.key("down"); wait(0.1); } pl.key("right"); wait(0.4); shot("6-menu");
        for _ in 0..12 { pl.key("down"); wait(0.03); } pl.key("ok"); wait(1.5); shot("7-info"); println!("{:?}", pl.st.lock().unwrap().info_rows());
        pl.key("back"); wait(0.4);
        send(&pl.tx, json!(["seek", 201, "absolute"])); wait(4.5); see("credits"); println!("up next {:?}", pl.st.lock().unwrap().upnext()); shot("8-upnext"); pl.key("back"); wait(0.3);
        pl.key("playpause"); wait(1.8); shot("9-paused");
        // a file cut off in the middle: opened again at the same second, then given up with the place
        evs.lock().unwrap().clear(); go(&pl, play("cut.mkv")); wait(1.5); send(&pl.tx, json!(["seek", 8, "absolute"])); wait(9.0); see("cut");
        println!("cut events {:?}", evs.lock().unwrap().iter().filter(|e| matches!(e, Event::Ended { .. })).collect::<Vec<_>>());
        pl.error("Every stream of this stopped answering. Your place is kept.", false); wait(0.5); shot("10-error");
        for f in ["hdr.mkv", "av1_720.mkv", "vp9.webm"] {
            go(&pl, play(f)); wait(1.5); pl.key("info"); wait(2.0); shot(&format!("11-{f}")); println!("{f}: {:?}", pl.st.lock().unwrap().info_rows()); pl.key("back"); wait(0.3);
        }
        // the languages of the show are back in a new file
        go(&pl, play("hevc10.mkv")); wait(1.5); see("again");
        let mut end = play("av1_720.mkv"); end.next.clear(); end.start = 17.0; go(&pl, end); wait(5.0); println!("closed at the end: {}", pl.closed());
        drop(pl); wait(0.5);
    }

    /// Every check that asks the real YouTube comes through here: not by accident (LTV_YOUTUBE=1), and never more than `most`
    /// requests an hour, the yt-dlp stand-in's included. A pause YouTube asked for holds here too.
    #[cfg(windows)]
    fn youtube(q: &std::path::Path, most: i64) {
        assert_eq!(std::env::var("LTV_YOUTUBE").as_deref(), Ok("1"), "asks the real YouTube: set LTV_YOUTUBE=1 if that is meant");
        ltv_core::ytplay::setup(q.join("ytdlp").join("yt-dlp.exe"), PathBuf::from(std::env::var("LOONEYTV_DATA").expect("LOONEYTV_DATA")).join("yt"), screen);
        ltv_core::ytgate::limit(most);
        assert!(!ltv_core::ytgate::paused(), "YouTube asked for a pause");
    }

    /// Real YouTube videos in the real player, muted: how long to the picture, what decodes it, what a jump costs.
    /// LTV_QA holds mpv, fonts and the app's exe (mpv asks it in yt-dlp's place); LOONEYTV_DATA its answers.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen_youtube() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        // as the app does: a broadcast's card says so before mpv asks for it
        youtube(&q, 12);
        ltv_core::ytplay::is_live("rFZHOHl-L8A");
        let ids = std::env::var("LTV_IDS").unwrap_or_else(|_| "aqz-KE-bpKQ LXb3EKWsInQ dQw4w9WgXcQ rFZHOHl-L8A".into());
        for id in ids.split_whitespace() {
            let p = Play { title: id.into(), url: format!("https://www.youtube.com/watch?v={id}"), ytdl: true, live: id == "rFZHOHl-L8A", ..Default::default() };
            let t = Instant::now();
            let pl = Player::open(&q.join("mpv").join("mpv.exe"), Some(&q.join("LooneyTV.exe")), &q.join("fonts"), &q.join("pdata"), p.clone(), "", true, |e| if matches!(e, Event::Ended { .. }) { println!("event {e:?}") }).unwrap();
            pl.load(p.clone());
            let until = |f: &dyn Fn(&St) -> bool| { let t = Instant::now(); while t.elapsed() < Duration::from_secs(30) { if f(&pl.st.lock().unwrap()) { break; } std::thread::sleep(Duration::from_millis(20)); } };
            until(&|s| s.loaded);
            println!("{id}: first picture {:.2} s after OK", t.elapsed().as_secs_f64());
            pl.key("info"); std::thread::sleep(Duration::from_secs(5));
            println!("{id}: {:?}", pl.st.lock().unwrap().info_rows());
            if !p.live {
                let (to, t) = (pl.st.lock().unwrap().dur * 0.6, Instant::now());
                send(&pl.tx, json!(["seek", to, "absolute"]));
                until(&|s| s.pos > to + 0.3);
                println!("{id}: jump to 60% {:.2} s", t.elapsed().as_secs_f64());
            }
            { let s = pl.st.lock().unwrap(); println!("{id}: pos {:.1} tracks {:?} chapters {}", s.pos, s.tracks.iter().map(|t| (t.name.clone(), t.on)).collect::<Vec<_>>(), s.chapters.len()); }
            pl.quit(); std::thread::sleep(Duration::from_millis(800));
        }
    }

    /// Thirty jumps over four videos, muted. A play that breaks is taken up again as the app does it (`video_failed`):
    /// what was kept is dropped and the video is loaded at the same place. LTV_IDS and LTV_JUMPS (per video) narrow it.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen_jumps() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        youtube(&q, 20);
        let ids = std::env::var("LTV_IDS").unwrap_or_else(|_| "aqz-KE-bpKQ LXb3EKWsInQ 8mAITcNt710 dQw4w9WgXcQ".into());
        let each: usize = std::env::var("LTV_JUMPS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
        let (mut made, mut landed, mut again) = (0, 0, 0);
        for id in ids.split_whitespace() {
            let p = Play { title: id.into(), url: format!("https://www.youtube.com/watch?v={id}"), ytdl: true, ..Default::default() };
            let broke: Arc<Mutex<Option<f64>>> = Default::default();
            let taken_up = std::cell::Cell::new(0);
            let b = broke.clone();
            let pl = Player::open(&q.join("mpv").join("mpv.exe"), Some(&q.join("LooneyTV.exe")), &q.join("fonts"), &q.join("pdata"), p.clone(), "", true, move |e| if let Event::Ended { error: true, pos, .. } = e { *b.lock().unwrap() = Some(pos); }).unwrap();
            let t = Instant::now();
            // LTV_SET="video-sync=audio;...": mpv's settings for this run, to find what a fault hangs on
            for kv in std::env::var("LTV_SET").unwrap_or_default().split(';') { if let Some((k, v)) = kv.split_once('=') { send(&pl.tx, json!(["set_property", k, v])); } }
            pl.load(p.clone());
            let until = |f: &dyn Fn(&St) -> bool| -> bool {
                let t = Instant::now();
                while t.elapsed() < Duration::from_secs(20) {
                    let gone = broke.lock().unwrap().take();
                    if gone.is_some() && (taken_up.replace(taken_up.get() + 1) >= 2 || ltv_core::ytgate::paused()) { println!("{id}: broke again: left there"); return false; }
                    if let Some(pos) = gone { println!("{id}: broke at {pos:.0} s, the app takes it up"); ltv_core::ytplay::forget_url(&p.url); pl.load(Play { start: pos, ..p.clone() }); }
                    if f(&pl.st.lock().unwrap()) { return true; }
                    std::thread::sleep(Duration::from_millis(20));
                }
                false
            };
            until(&|s| s.loaded);
            println!("{id}: first picture {:.2} s", t.elapsed().as_secs_f64());
            for (n, at) in [0.6, 0.2, 0.85, 0.4, 0.93, 0.05, 0.7, 0.3].iter().cycle().take(each).enumerate() {
                let to = { pl.st.lock().unwrap().dur * at };
                let t = Instant::now();
                send(&pl.tx, json!(["seek", to, "absolute"]));
                pl.st.lock().unwrap().sought = Some((to, Instant::now()));
                // landed: the picture moves on from there, two seconds of it
                let ok = until(&|s| s.loaded && s.pos > to + 2.0 && s.pos < to + 60.0);
                let dt = (t.elapsed().as_secs_f64() - 2.0).max(0.0);
                made += 1; landed += ok as u32;
                if t.elapsed() > Duration::from_secs(6) { again += 1; }
                println!("{id}: jump {n} to {to:.0} s {} {dt:.2} s", if ok { "landed" } else { "FAILED" });
                if !ok { let s = pl.st.lock().unwrap(); println!("{id}: at {:.1}, loaded {}, paused {}, waiting {} {}%", s.pos, s.loaded, s.paused, s.waiting, s.waited); }
            }
            { let s = pl.st.lock().unwrap(); println!("{id}: {:?}", s.info_rows()); }
            pl.quit(); std::thread::sleep(Duration::from_millis(800));
        }
        println!("jumps {landed}/{made} landed, {again} took over 6 s");
    }

    /// What a viewer does with a video, with a picture of each: resume, chapters, captions, speed, the error card.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen_features() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        youtube(&q, 6);
        let _ = std::fs::remove_file(q.join("pdata").join("player.json"));
        let wait = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
        let shot = |n: &str| {
            use std::os::windows::process::CommandExt;
            let _ = Command::new("powershell").creation_flags(0x0800_0000).args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(q.join("shot.ps1")).arg(q.join("shots").join(format!("{n}.png"))).status();
        };
        let p = Play { title: "Me at the zoo".into(), eyebrow: "jawed".into(), url: "https://www.youtube.com/watch?v=jNQXAC9IVRw".into(), ytdl: true, start: 8.0, next: "The next video".into(), ..Default::default() };
        let pl = Player::open(&q.join("mpv").join("mpv.exe"), Some(&q.join("LooneyTV.exe")), &q.join("fonts"), &q.join("pdata"), p.clone(), "", true, |e| if !matches!(e, Event::Progress { .. }) { println!("event {e:?}") }).unwrap();
        send(&pl.tx, json!(["set_property", "ontop", true]));
        pl.load(p.clone());
        let loaded = || for _ in 0..1000 { if pl.st.lock().unwrap().loaded { break; } wait(0.02); };
        let see = |k: &str| { let s = pl.st.lock().unwrap(); println!("{k}: pos {:.1} of {:.1}, chapters {:?}, on {:?}", s.pos, s.dur, s.chapters.iter().map(|c| c.1.clone()).collect::<Vec<_>>(), s.tracks.iter().filter(|t| t.on).map(|t| t.name.clone()).collect::<Vec<_>>()); };
        loaded(); pl.key("playpause"); wait(0.8); see("resumed at 8 s, paused"); shot("1-resume-chapter");
        pl.key("back"); wait(0.3); pl.key("cc"); wait(0.3); pl.key("playpause"); wait(1.0); see("captions on"); shot("2-captions-on");
        pl.key("cc"); wait(0.8); see("captions off"); shot("3-captions-off");
        pl.key("menu"); wait(0.5);
        let on_speed = || { let s = pl.st.lock().unwrap(); s.menu.and_then(|m| s.menu_rows().get(m).map(|r| r.0)) == Some("Speed") };
        for _ in 0..12 { if on_speed() { break; } pl.key("down"); wait(0.15); }
        pl.key("right"); wait(0.2); pl.key("right"); wait(0.6);
        println!("speed {}", SPEEDS[pl.st.lock().unwrap().speed]); shot("4-speed");
        pl.key("back"); wait(0.3); pl.key("next"); wait(0.5);
        pl.error("This video broke off.", true); wait(0.8); shot("5-error-card");
        pl.quit(); wait(0.8);
    }

    /// An mpv that says nothing: a command that keeps its pipe's thread busy for a minute (the core and the window run on,
    /// nobody answers or reads us). Back from a remote still closes the player, at once; without any key it is put down.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen_silent_mpv() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        for press in [true, false] {
            let closed: Arc<Mutex<Option<Instant>>> = Default::default();
            let c = closed.clone();
            // never loaded: the test makes no request to anyone
            let p = Play { title: "Silent".into(), url: "https://example.invalid/never".into(), ..Default::default() };
            let pl = Player::open(&q.join("mpv").join("mpv.exe"), None, &q.join("fonts"), &q.join("pdata"), p, "Loading", true, move |e| if e == Event::Closed { *c.lock().unwrap() = Some(Instant::now()); }).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            send(&pl.tx, json!(["subprocess", "ping", "-n", "60", "127.0.0.1"]));
            // enough to fill any pipe: nothing may wait for it
            let t = Instant::now();
            for _ in 0..20000 { pl.toast("x"); send(&pl.tx, json!(["get_property", "pause"])); }
            assert!(t.elapsed() < Duration::from_secs(2), "a send waited: {:?}", t.elapsed());
            std::thread::sleep(Duration::from_secs(3));
            let t = Instant::now();
            if press { pl.key("back"); }
            while closed.lock().unwrap().is_none() && t.elapsed() < Duration::from_secs(20) { std::thread::sleep(Duration::from_millis(50)); }
            let took = closed.lock().unwrap().expect("the player did not close").duration_since(t);
            println!("silent mpv, {}: closed after {:.2} s", if press { "Back pressed" } else { "no key" }, took.as_secs_f64());
            assert!(took < if press { Duration::from_secs(5) } else { Duration::from_secs(12) });
        }
    }

    #[test]
    fn a_state_held_for_a_moment_is_not_a_silent_mpv() {
        let st = Mutex::new(St { heard: Some(Instant::now()), ..Default::default() });
        assert!(!gone_quiet(&st));
        { let _held = st.lock().unwrap(); assert!(!gone_quiet(&st), "Back would have closed the film"); }
        st.lock().unwrap().heard = Instant::now().checked_sub(DEAF + Duration::from_millis(1));
        assert!(gone_quiet(&st));
    }

    #[test]
    fn a_pipe_nobody_reads_holds_up_nobody() {
        struct Stuck; impl Write for Stuck { fn write(&mut self, _: &[u8]) -> std::io::Result<usize> { std::thread::sleep(Duration::from_secs(60)); Ok(0) } fn flush(&mut self) -> std::io::Result<()> { Ok(()) } }
        let tx: Tx = Arc::new(Mutex::new(Box::new(Queued::new(Stuck))));
        let t = Instant::now();
        for _ in 0..1000 { send(&tx, json!(["quit"])); }
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn watch_on_youtube_is_offered_only_in_a_pause() {
        let mut s = St { play: Play { ytdl: true, url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(), ..Default::default() }, ..Default::default() };
        assert!(!s.paused_youtube());
        ltv_core::ytgate::refused();
        s.watch = s.paused_youtube();
        s.play.url = "https://www.twitch.tv/x".into();
        let twitch = s.paused_youtube();
        ltv_core::ytgate::answered();
        assert!(s.watch && !twitch);
        assert_eq!(s.errs().into_iter().map(|i| s.err_label(i)).collect::<Vec<_>>(), ["Watch on YouTube", "Try again", "Back"]);
        s.play.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
        assert!(!s.paused_youtube(), "over: no offer");
    }

    #[test]
    fn the_loader_gives_way_to_the_card() {
        let tx: Tx = Arc::new(Mutex::new(Box::new(Vec::new())));
        let mut s = St { play: Play { ytdl: true, next: "Another".into(), ..Default::default() }, ..Default::default() };
        give_up(&mut s, &tx);
        s.settle();
        assert!(s.error.is_some() && s.another && s.asked.is_none() && s.draw().contains("Next video"));
    }

    /// The display changes its mode while a film runs (the script does that), then this process dies: nothing may be left.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn on_screen_mode_change() {
        let q = PathBuf::from(std::env::var("LTV_QA").expect("LTV_QA"));
        let p = Play { title: "Mode change".into(), url: q.join("vid").join("hevc10.mkv").display().to_string(), ..Default::default() };
        let pl = Player::open_with(|_| None, &q.join("mpv").join("mpv.exe"), None, &q.join("fonts"), &q.join("pdata"), p.clone(), "", true, |e| println!("event {e:?}")).unwrap();
        pl.load(p); send(&pl.tx, json!(["set_property", "ontop", true]));
        for _ in 0..28 { std::thread::sleep(Duration::from_millis(500)); let s = pl.st.lock().unwrap(); println!("pos {:.1} window {}x{} display {}x{} fs {}", s.pos, s.w, s.h, s.dw, s.dh, s.fs); }
        std::process::abort();
    }
}
