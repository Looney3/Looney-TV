//! What a YouTube video plays from, asked for ahead (the PC). yt-dlp's answer takes 1.5 to 3 s, so it is fetched while the
//! card only has the focus and kept until its addresses run out. mpv's own yt-dlp hook starts *us* in place of yt-dlp
//! (`helper`, same exe): it gets the kept answer at once, or the real yt-dlp's. A refusal is kept in words for the player.
use crate::{yt::{is_youtube, link, valid_id, Link}, ytgate};
use serde_json::Value;
use std::{path::{Path, PathBuf}, process::{Command, Stdio}, sync::{Mutex, OnceLock}, time::{Duration, SystemTime}};

/// Up to 4K60, HDR where there is one; yt-dlp's own order prefers AV1, then VP9 (both decoded by the graphics card).
pub const FORMAT: &str = "bestvideo[height<=?2160]+bestaudio/best";
/// An extraction that takes longer than this has died.
const SLOW: Duration = Duration::from_secs(25);

static CONF: OnceLock<(PathBuf, PathBuf, fn() -> u32)> = OnceLock::new();
static WANT: Mutex<Want> = Mutex::new(Want { focus: None, busy: false });
/// A video that just gave no answer is not guessed at again. How often anything is asked at all is ytgate's business.
const SULK: Duration = Duration::from_secs(600);

/// Guessing ahead: the focused card (or the next video), one at a time.
struct Want { focus: Option<String>, busy: bool }

/// The tallest picture worth fetching for a screen whose shorter side is `h` pixels: one step above what it shows (YouTube's
/// next size up has more bits to scale down from), and 4K only for a screen that can show more than 1080.
pub fn cap(h: u32) -> u32 { if h == 0 || h > 1080 { 2160 } else if h > 720 { 1440 } else { 1080 } }
fn format(cap: u32) -> String { FORMAT.replace("2160", &cap.to_string()) }

/// Once at start: the yt-dlp program, the folder for its answers, and the screen's height as it is now. Without it `ahead`
/// does nothing (the TVs).
pub fn setup(ytdlp: PathBuf, dir: PathBuf, screen: fn() -> u32) {
    let _ = std::fs::create_dir_all(&dir);
    gate_in(&dir);
    for f in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if age(&f.path()).is_none_or(|a| a > Duration::from_secs(24 * 3600)) { let _ = std::fs::remove_file(f.path()); }
    }
    let _ = CONF.set((ytdlp, dir, screen));
}

/// Beside the answers' folder, which is swept of old files.
fn gate_in(dir: &Path) { ytgate::setup(&dir.with_file_name("yt-gate.json")); }

fn age(p: &Path) -> Option<Duration> { std::fs::metadata(p).ok()?.modified().ok().map(|t| SystemTime::now().duration_since(t).unwrap_or_default()) }
fn now() -> i64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) }
/// Windows file names ignore case and video ids do not: the name is the id in hex.
fn file(dir: &Path, id: &str, ext: &str) -> PathBuf { dir.join(id.bytes().map(|b| format!("{b:02x}")).collect::<String>() + "." + ext) }

/// Until when an answer can start playing (unix seconds): its addresses should outlive the whole video, or an hour of a longer
/// one (they run out after six: the player then asks again where it is).
fn good_until(j: &Value, now: i64) -> i64 {
    let urls = j["requested_formats"].as_array().map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_else(|| vec![j]);
    let ends = urls.iter().filter_map(|f| f["url"].as_str()).map(|u| {
        let at = u.find("expire=").or(u.find("/expire/")).map(|i| &u[i + 7..]).unwrap_or("").trim_start_matches('/');
        at.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(now + 300)
    }).min().unwrap_or(0);
    let end = ends - (j["duration"].as_f64().unwrap_or(0.0) as i64).min(3600) - 600;
    if j["is_live"] == true { end.min(now + 120) } else { end }
}

/// The kept answer, if it still plays and was asked for this size of screen. The file is `<good until> <cap>\n<json>`.
fn kept(dir: &Path, id: &str, cap: u32) -> Option<String> {
    let s = std::fs::read_to_string(file(dir, id, "json")).ok()?;
    let (head, json) = s.split_once('\n')?;
    let (until, made) = head.split_once(' ')?;
    (until.parse::<i64>().ok()? > now() && made.parse() == Ok(cap)).then(|| json.to_string())
}

fn quiet(ytdlp: &Path) -> Command {
    let mut c = Command::new(ytdlp);
    c.stdin(Stdio::null());
    #[cfg(windows)] { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
    c
}

/// What yt-dlp is asked. `lean` leaves out the HLS lists (a second round trip, about half a second, and nothing a finished
/// video plays from) and the machine translations of the captions.
fn ask(ytdlp: &Path, id: &str, lean: bool, cap: u32) -> Command {
    let mut c = quiet(ytdlp);
    c.args(["--no-warnings", "-J", "--flat-playlist", "--no-playlist", "--write-subs", "--sub-langs", "en.*", "--sub-format", "ass/srt/vtt/best",
        "--extractor-args", if lean { "youtube:skip=hls,translated_subs" } else { "youtube:skip=translated_subs" },
        "--socket-timeout", "10", "-f"]).arg(format(cap)).arg("--").arg(format!("https://www.youtube.com/watch?v={id}"));
    c
}

/// A broadcast that is on only comes as HLS: without the lists there is nothing to play.
fn needs_hls(err: &str) -> bool { let e = err.to_lowercase(); e.contains("no video formats") || e.contains("requested format is not available") }

/// The captions YouTube writes by itself, where there are no written English ones: added under a name that says so.
/// (The full list of them is a megabyte nobody reads.)
fn auto_captions(j: &mut Value) {
    let Some(o) = j.as_object_mut() else { return };
    let auto = o.remove("automatic_captions").unwrap_or(Value::Null);
    if o.get("requested_subtitles").and_then(Value::as_object).is_some_and(|s| !s.is_empty()) { return; }
    let Some(tracks) = ["en-orig", "en"].iter().find_map(|k| auto[*k].as_array()) else { return };
    let Some(mut t) = ["srt", "vtt"].iter().find_map(|e| tracks.iter().find(|t| t["ext"] == *e)).cloned() else { return };
    t["name"] = "English (auto-generated)".into();
    o.insert("requested_subtitles".into(), serde_json::json!({ "en": t }));
}

/// Ask yt-dlp now and keep the answer (or its refusal). Blocking.
/// `hurried`: somebody is looking at the loader.
fn extract(ytdlp: &Path, dir: &Path, id: &str, cap: u32, hurried: bool) -> Result<String, String> {
    let kind = if hurried { ytgate::Kind::Play } else { ytgate::Kind::Ahead };
    if !ytgate::take(kind) {
        let e = if ytgate::paused() { PAUSED } else { BUSY }.to_string();
        // a guess that was not made says nothing about the video
        if hurried { let _ = std::fs::write(file(dir, id, "err"), &e); }
        return Err(e);
    }
    let lock = file(dir, id, "lock");
    let _ = std::fs::write(&lock, "");
    // a broadcast is known from last time, or from the card (`live`): no first try without its lists
    let mut lean = !file(dir, id, "live").exists();
    let mut tries = 0;
    let got = loop {
        match ask(ytdlp, id, lean, cap).output() {
            Ok(o) if lean && !o.status.success() && needs_hls(&String::from_utf8_lossy(&o.stderr)) && ytgate::take(kind) => lean = false,
            Ok(o) if tries < TRIES - 1 && serde_json::from_slice(&o.stdout).is_ok_and(|j| { ytgate::answered(); refused(&j, status) }) && ytgate::take(kind) => tries += 1,
            got => break got,
        }
    };
    let r = match got {
        Ok(o) => match serde_json::from_slice::<Value>(&o.stdout) {
            Ok(mut j) if o.status.success() && j.is_object() => {
                ytgate::answered();
                if j["is_live"] == true { live(dir, id); }
                auto_captions(&mut j);
                let s = j.to_string();
                let tmp = file(dir, id, &format!("{}.tmp", std::process::id()));
                if std::fs::write(&tmp, format!("{} {cap}\n{s}", good_until(&j, now()))).is_ok() { let _ = std::fs::rename(&tmp, file(dir, id, "json")); }
                let _ = std::fs::remove_file(file(dir, id, "err"));
                Ok(s)
            }
            _ => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        },
        Err(e) => Err(format!("yt-dlp did not start: {e}")),
    };
    if let Err(e) = &r { if ytgate::asks_for_pause(e) { ytgate::refused(); } let _ = std::fs::write(file(dir, id, "err"), e); }
    let _ = std::fs::remove_file(&lock);
    r
}

/// Some of YouTube's answers carry addresses that give the first megabyte and then "403" to everything after it (seen on one
/// answer in four on 2026-12-27, always with the same experiment number in them): the video would end at the first jump, or
/// a few seconds in. One byte from far inside each tells; a new answer is asked for, this many in all.
const TRIES: u32 = 3;

/// The byte asked for: the last one, or one a few megabytes in where the length is not known.
fn probe_at(f: &Value) -> u64 { f["filesize"].as_u64().filter(|n| *n > 1).map_or(5 << 20, |n| n - 1) }

/// Whether any of an answer's files is refused (`status`: what the address says to a request for that byte). Only YouTube's
/// whole files: a broadcast's lists have none. A request that does not get through says nothing.
fn refused(j: &Value, status: impl Fn(&str, &str, u64) -> Option<u16> + Sync) -> bool {
    let files = j["requested_formats"].as_array().map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_else(|| vec![j]);
    let status = &status;
    std::thread::scope(|s| {
        let asked: Vec<_> = files.into_iter().filter_map(|f| {
            let url = f["url"].as_str().filter(|_| f["protocol"] == "https")?;
            let host = url::Url::parse(url).ok()?.host_str()?.to_string();
            if !url.starts_with("https://") || !host.ends_with(".googlevideo.com") { return None; }
            let (ua, at) = (f["http_headers"]["User-Agent"].as_str().unwrap_or_default(), probe_at(f));
            Some(s.spawn(move || status(url, ua, at) == Some(403)))
        }).collect();
        asked.into_iter().fold(false, |any, t| t.join().unwrap_or(false) || any)
    })
}

fn status(url: &str, ua: &str, at: u64) -> Option<u16> {
    let a = ureq::AgentBuilder::new().timeout(Duration::from_secs(4)).redirects(3).build();
    match a.get(url).set("User-Agent", ua).set("Range", &format!("bytes={at}-{at}")).call() {
        Ok(r) => Some(r.status()),
        Err(ureq::Error::Status(c, _)) => Some(c),
        Err(_) => None,
    }
}

/// The video in this address stopped playing: its answer is not used again.
pub fn forget_url(url: &str) { if let Link::Video(id, _) = link(url) { forget(&id); } }

fn live(dir: &Path, id: &str) { let _ = std::fs::write(file(dir, id, "live"), ""); }
/// The card said it is live.
pub fn is_live(id: &str) { if let Some((_, dir, _)) = CONF.get() { live(dir, id); } }

fn known(id: &str) -> bool { id.len() == 11 && valid_id(id) }

/// This video has the focus or is next: have its answer ready.
pub fn ahead(id: &str) { wish(|w| w.focus = Some(id.into())) }

fn wish(add: impl FnOnce(&mut Want)) {
    let Some((ytdlp, dir, screen)) = CONF.get() else { return };
    { let mut w = WANT.lock().unwrap(); add(&mut w); if w.busy || w.focus.is_none() { return; } w.busy = true; }
    std::thread::spawn(move || loop {
        let tall = cap(screen());
        let id = { let mut w = WANT.lock().unwrap(); match w.focus.take() { Some(i) => i, None => { w.busy = false; return; } } };
        if known(&id) && kept(dir, &id, tall).is_none() && let_in(dir, &id) && age(&file(dir, &id, "err")).is_none_or(|a| a > SULK) { let _ = extract(ytdlp, dir, &id, tall, false); }
    });
}
/// Nobody is asking for it right now.
fn let_in(dir: &Path, id: &str) -> bool { age(&file(dir, id, "lock")).is_none_or(|a| a > SLOW) }

/// The kept answer did not play: ask anew next time. Whether there was one.
pub fn forget(id: &str) -> bool { CONF.get().is_some_and(|(_, dir, _)| std::fs::remove_file(file(dir, id, "json")).is_ok()) }

/// The last time yt-dlp was asked, it gave no video (asking again is no use).
pub fn no_answer(id: &str) -> bool { CONF.get().is_some_and(|(_, dir, _)| file(dir, id, "err").exists()) }

/// Why the last try gave no video: the words for the screen, and whether the next video of a queue is worth a try.
pub fn why(id: &str) -> (String, bool) {
    let err = CONF.get().and_then(|(_, dir, _)| std::fs::read_to_string(file(dir, id, "err")).ok()).unwrap_or_default();
    let (msg, skip) = words(&err);
    match starts(&err) { Some(t) => (format!("{msg} It begins {t}."), skip), None => (msg.into(), skip) }
}

/// "in 19 hours", from yt-dlp's "This live event will begin in 19 hours." / "Premieres in 3 hours".
fn starts(err: &str) -> Option<&str> {
    let at = ["will begin in ", "premieres in ", "Premieres in "].iter().find_map(|w| err.find(w).map(|i| i + w.len() - 3))?;
    let t = err[at..].split(['.', '\n']).next()?.trim();
    (t.len() < 30).then_some(t)
}

/// Nothing in the words says what is wrong: an old yt-dlp is the usual reason.
pub fn unexplained(msg: &str) -> bool { msg == UNKNOWN }

const AWAY: &str = "YouTube is asking for a pause, so nothing more is asked on its own. Try again asks once.";
/// What the gate says in yt-dlp's place.
const PAUSED: &str = "looney: not a bot pause";
const BUSY: &str = "looney: hourly limit";
const UNKNOWN: &str = "YouTube didn't give us this video.";

fn words(err: &str) -> (&'static str, bool) {
    let e = err.to_lowercase().replace('\u{2019}', "'");
    let has = |w: &[&str]| w.iter().any(|w| e.contains(w));
    // the same answer for every video: the queue would only run through
    if has(&["not a bot", "429", "too many requests"]) { return (AWAY, false); }
    if has(&["looney: hourly limit"]) { return ("YouTube has been asked a lot in the last hour. Try again asks once more.", false); }
    if has(&["getaddrinfo", "timed out", "connection", "network is unreachable", "failed to resolve"]) { return ("YouTube can't be reached. Check the internet connection.", false); }
    if has(&["confirm your age", "age-restricted", "inappropriate for some users"]) { return ("This video is age-restricted: YouTube only plays it signed in.", true); }
    if has(&["private video", "video is private"]) { return ("This video is private.", true); }
    if has(&["members-only", "members only", "join this channel", "available to this channel's members"]) { return ("This video is only for the channel's paying members.", true); }
    if has(&["your country", "your location", "geo restrict", "geo-restrict"]) { return ("This video isn't available in your country.", true); }
    if has(&["premieres in", "will begin in", "live event will begin", "premiere will begin"]) { return ("This one hasn't started yet.", true); }
    if has(&["requires payment", "purchase", "rent this", "youtube premium"]) { return ("YouTube asks money for this video.", true); }
    if has(&["terminated", "removed", "no longer available", "copyright", "video unavailable", "video is unavailable", "is not available", "isn't available"]) { return ("This video was taken down or is not available any more.", true); }
    (UNKNOWN, false)
}

/// Started by mpv in yt-dlp's place: the answer on stdout, a refusal on stderr; the exit code.
pub fn helper(ytdlp: &Path, dir: &Path, args: &[String], screen: u32) -> i32 {
    use std::io::Write;
    let id = match args.last().filter(|u| args.iter().any(|a| a == "-J") && is_youtube(u)).map(|u| link(u)) { Some(Link::Video(id, _)) => id, _ => {
        // Twitch, a channel's live page: yt-dlp itself, as asked
        return match quiet(ytdlp).args(args).status() { Ok(s) => s.code().unwrap_or(1), Err(e) => { eprintln!("ERROR: {e}"); 1 } };
    } };
    let _ = std::fs::create_dir_all(dir);
    gate_in(dir);
    let tall = cap(screen);
    let t = std::time::Instant::now();
    while !let_in(dir, &id) && t.elapsed() < SLOW { std::thread::sleep(Duration::from_millis(30)); }
    match kept(dir, &id, tall).map_or_else(|| extract(ytdlp, dir, &id, tall, true), Ok) {
        Ok(j) => { let mut o = std::io::stdout().lock(); if o.write_all(j.as_bytes()).and_then(|_| o.flush()).is_ok() { 0 } else { 1 } }
        Err(e) => { eprintln!("{e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answers_are_kept_while_their_addresses_outlive_the_video() {
        let j = |d: i64, live: bool| json!({"duration": d, "is_live": live, "requested_formats": [{"url": "https://r1.googlevideo.com/videoplayback?expire=30000&ei=x"}, {"url": "https://r1.googlevideo.com/x/expire/29000/ei"}]});
        assert_eq!(good_until(&j(3600, false), 10_000), 29000 - 3600 - 600);
        assert_eq!(good_until(&j(90_000, false), 10_000), 29000 - 3600 - 600, "a day-long video is kept too");
        assert_eq!(good_until(&j(0, true), 10_000), 10_120, "a live address is asked for again");
        assert_eq!(good_until(&json!({"url": "https://x/y"}), 10_000), 10_000 + 300 - 600, "no end known: not kept");
        let dir = std::env::temp_dir().join(format!("ytplay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(file(&dir, "AAAAAAAAAAa", "json"), format!("{} 1080\n{{}}", now() + 60)).unwrap();
        assert!(kept(&dir, "AAAAAAAAAAa", 2160).is_none(), "asked for a smaller screen");
        assert_eq!([cap(720), cap(1080), cap(1440), cap(2160), cap(0)], [1080, 1440, 2160, 2160, 2160]);
        assert_eq!(format(1080), "bestvideo[height<=?1080]+bestaudio/best");
        assert_eq!(kept(&dir, "AAAAAAAAAAa", 1080).as_deref(), Some("{}"));
        assert!(kept(&dir, "aaaaaaaaaaA", 1080).is_none(), "ids differ by case");
        std::fs::write(file(&dir, "AAAAAAAAAAa", "json"), "5 1080\n{}").unwrap();
        assert!(kept(&dir, "AAAAAAAAAAa", 1080).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stand-in for yt-dlp that says what a bot check says, and writes down each time it is run.
    #[cfg(windows)]
    #[test]
    fn after_a_no_yt_dlp_is_not_run_again_until_try_again() {
        // the program is a made-up one: nothing leaves, so the tests' "offline" need not hold it back
        crate::ytgate::pretend(std::sync::Arc::new(|_, _| Err(0)));
        let dir = std::env::temp_dir().join(format!("ytpause-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (fake, ran) = (dir.join("fake.cmd"), dir.join("ran.txt"));
        std::fs::write(&fake, "@echo off\r\necho run>>\"%~dp0ran.txt\"\r\necho ERROR: [youtube] x: Sign in to confirm you're not a bot 1>&2\r\nexit /b 1\r\n").unwrap();
        let runs = || std::fs::read_to_string(&ran).unwrap_or_default().lines().count();
        let ask = |hurried| words(&extract(&fake, &dir, "AAAAAAAAAAa", 1080, hurried).unwrap_err()).0;
        assert_eq!((ask(false), runs()), (AWAY, 1));
        assert_eq!((ask(false), ask(true), runs()), (AWAY, AWAY, 1), "nothing runs in the pause");
        ytgate::allow_one();
        assert_eq!((ask(true), runs()), (AWAY, 2));
        assert_eq!((ask(true), runs()), (AWAY, 2), "one try for one press");
        ytgate::answered();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_address_refused_past_its_start_is_seen() {
        let f = |host: &str, proto: &str| json!({"url": format!("https://{host}/videoplayback?x=1"), "protocol": proto, "filesize": 1000});
        let j = json!({"requested_formats": [f("r1.googlevideo.com", "https"), f("r2.googlevideo.com", "https")]});
        assert!(refused(&j, |u, _, at| Some(if u.contains("r2.") && at == 999 { 403 } else { 206 })));
        assert!(!refused(&j, |_, _, _| Some(206)));
        assert!(!refused(&j, |_, _, _| None), "no network is not a refusal");
        assert!(!refused(&f("example.com", "https"), |_, _, _| Some(403)), "only YouTube's own addresses are asked");
        assert!(!refused(&f("r1.googlevideo.com", "m3u8_native"), |_, _, _| Some(403)));
        assert_eq!(probe_at(&json!({"filesize_approx": 7})), 5 << 20);
    }

    #[test]
    fn auto_captions_only_without_written_ones() {
        let auto = json!({"en": [{"ext": "json3", "url": "j"}, {"ext": "vtt", "url": "v"}], "de": []});
        let mut j = json!({"automatic_captions": auto, "requested_subtitles": null});
        auto_captions(&mut j);
        assert_eq!(j["requested_subtitles"]["en"]["url"], "v");
        assert!(j["requested_subtitles"]["en"]["name"].as_str().unwrap().contains("auto"));
        assert!(j.get("automatic_captions").is_none());
        let mut j = json!({"automatic_captions": auto, "requested_subtitles": {"en": {"url": "written"}}});
        auto_captions(&mut j);
        assert_eq!(j["requested_subtitles"]["en"]["url"], "written");
    }

    #[test]
    fn refusals_in_plain_words() {
        assert_eq!(starts("ERROR: [youtube] x: This live event will begin in 19 hours."), Some("in 19 hours"));
        assert_eq!(starts("ERROR: [youtube] x: Premieres in 3 minutes"), Some("in 3 minutes"));
        assert!(needs_hls("ERROR: [youtube] x: No video formats found!") && !needs_hls("ERROR: Private video"));
        for (e, w, skip) in [
            ("ERROR: [youtube] x: Private video. Sign in if you've been granted access to this video", "private", true),
            ("ERROR: [youtube] x: Join this channel to get access to members-only content like this video", "members", true),
            ("ERROR: [youtube] x: The uploader has not made this video available in your country", "country", true),
            ("ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate for some users.", "age-restricted", true),
            ("ERROR: [youtube] x: Sign in to confirm you\u{2019}re not a bot.", "pause", false),
            (PAUSED, "pause", false), (BUSY, "last hour", false),
            ("ERROR: [youtube] x: Premieres in 3 hours", "started", true),
            ("ERROR: [youtube] aaaaaaaaaaa: This video is unavailable", "not available", true),
            ("ERROR: Unable to download API page: [Errno 11001] getaddrinfo failed", "internet", false),
            ("", "didn't give", false),
        ] { let (got, s) = words(e); assert!(got.contains(w) && s == skip, "{e} -> {got}"); }
    }
}
