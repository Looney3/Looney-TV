//! One gate for everything that asks YouTube anything (lookups for playback and fetched ahead, searches, live checks,
//! feeds): a low shared count an hour, and when YouTube says "confirm you're not a bot" or "too many requests", hours of
//! silence that grow each time and outlive a restart. In the pause only the viewer's own "Try again" asks, once.
use serde_json::{json, Value};
use std::{cell::Cell, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, AtomicI64, Ordering::Relaxed}, Arc, Mutex, OnceLock, RwLock}, time::SystemTime};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// the viewer pressed a video
    Play,
    /// a page the viewer is looking at: a search, a channel, a row
    Page,
    /// the feeds and anything else nobody is waiting for
    Background,
    /// a lookup for the card that has the focus, or for the next video
    Ahead,
}
/// Requests in the last hour, of all kinds together, past which this kind waits. The viewer's own are the last to.
fn room(k: Kind) -> usize { match k { Kind::Play => 90, Kind::Page => 70, Kind::Background => 40, Kind::Ahead => 60 } }
/// And never more guesses than this in an hour, nor more of the background's own: an hour of searching and opening channels
/// (some fifty requests) must fit beside them (tests/yt_hour.rs).
const GUESSES: usize = 12;
const BEHIND_MOST: usize = 20;
const HOUR: i64 = 3600;
/// The first pause; each one after it is twice as long, up to a day. Two quiet days and it starts over.
const PAUSE: i64 = 3 * HOUR;

#[derive(Default)]
struct Gate { until: i64, strikes: i64, last: i64, pass: i64, cap: i64, /** when, and what for: 1 a guess, 2 the background, 0 the viewer */ log: Vec<(i64, i64)> }

impl Gate {
    fn read(s: &str) -> Gate {
        let v: Value = serde_json::from_str(s).unwrap_or(Value::Null);
        let n = |k: &str| v[k].as_i64().unwrap_or(0);
        Gate { until: n("until"), strikes: n("strikes"), last: n("last"), pass: n("pass"), cap: n("cap"),
            log: v["log"].as_array().into_iter().flatten().filter_map(|e| Some((e[0].as_i64()?, e[1].as_i64().unwrap_or((e[1] == true) as i64)))).collect() }
    }
    fn write(&self) -> String { json!({"until": self.until, "strikes": self.strikes, "last": self.last, "pass": self.pass, "cap": self.cap, "log": self.log}).to_string() }
    fn take(&mut self, k: Kind, now: i64, resting: bool) -> bool {
        self.log.retain(|e| now - e.0 < HOUR && e.0 <= now);
        let sort = match k { Kind::Ahead => 1, Kind::Background => 2, _ => 0 };
        let most = match k { Kind::Ahead => GUESSES, Kind::Background => BEHIND_MOST, _ => usize::MAX };
        // "Try again": one request, whatever the pause and the count say (a test's own limit still holds)
        let pass = k == Kind::Play && self.pass > now;
        if self.cap > 0 && self.log.len() as i64 >= self.cap { return false; }
        if pass { self.pass = 0; }
        else if now < self.until || self.log.len() >= room(k) || self.log.iter().filter(|e| e.1 == sort).count() >= most || (resting && k != Kind::Play) { return false; }
        self.log.push((now, sort));
        true
    }
    fn refused(&mut self, now: i64) {
        // several answers to requests sent together are one "no"
        if now < self.until && now - self.last < 60 { return; }
        if now - self.last > 48 * HOUR { self.strikes = 0; }
        self.strikes += 1;
        self.last = now;
        self.pass = 0;
        self.until = now + (PAUSE << (self.strikes - 1).min(3)).min(24 * HOUR);
    }
}

static FILE: OnceLock<PathBuf> = OnceLock::new();
static HELD: Mutex<String> = Mutex::new(String::new());
static RESTING: AtomicBool = AtomicBool::new(false);
/// The last key (0: this app does not say), and a test's shift of the clock.
static TOUCHED: AtomicI64 = AtomicI64::new(0);
static SHIFT: AtomicI64 = AtomicI64::new(0);
/// This long after the last key nobody is there, whatever is on screen (a film, a service's page).
const ALONE: i64 = 900;
pub(crate) fn now() -> i64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + SHIFT.load(Relaxed) }
/// Tests: the clock of all of YouTube's bookkeeping moves on.
pub fn pass_time(secs: i64) { SHIFT.fetch_add(secs, Relaxed); }
/// A key was pressed.
pub fn touched() { TOUCHED.store(now(), Relaxed) }
/// Whether anything may be asked that nobody asked for: the launcher is awake and somebody is there.
pub fn awake() -> bool { let t = TOUCHED.load(Relaxed); !RESTING.load(Relaxed) && (t == 0 || now() - t < ALONE) }

/// What answers in YouTube's place in a test: (address or API path, body) -> the answer, or the HTTP status.
pub type Net = dyn Fn(&str, &Value) -> Result<String, u16> + Send + Sync;
static NET: RwLock<Option<Arc<Net>>> = RwLock::new(None);
pub fn pretend(net: Arc<Net>) { *NET.write().unwrap() = Some(net) }
pub(crate) fn fake() -> Option<Arc<Net>> { NET.read().unwrap().clone() }
/// YouTube's picture servers are not asked either: offline, or while something else answers in its place.
pub fn no_pictures() -> bool { offline() || fake().is_some() }
/// LOONEYTV_YT_OFFLINE (every cargo run on the PC has it: tools/pc/build.ps1): nothing leaves for YouTube.
pub fn offline() -> bool { std::env::var_os("LOONEYTV_YT_OFFLINE").is_some_and(|v| !v.is_empty()) && fake().is_none() }

thread_local! { static BEHIND: Cell<bool> = const { Cell::new(false) }; }
/// What `f` asks on this thread is background work, not something the viewer waits for.
pub fn behind<T>(f: impl FnOnce() -> T) -> T { let was = BEHIND.replace(true); let r = f(); BEHIND.set(was); r }
/// On whose behalf this thread asks.
pub fn asker() -> Kind { if BEHIND.get() { Kind::Background } else { Kind::Page } }

/// Once at start: where it is remembered. Without it (the TVs) it lasts as long as the app does.
pub fn setup(file: &Path) { let _ = FILE.set(file.to_path_buf()); }

// ponytail: read and written whole each time, unlocked between the app and its yt-dlp stand-in: at this rate a lost count
// now and then does not matter
fn with<T>(f: impl FnOnce(&mut Gate) -> T) -> T {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    // (a file that does not read back whole must not end a pause)
    if let Some(s) = FILE.get().and_then(|p| std::fs::read_to_string(p).ok()).filter(|s| serde_json::from_str::<Value>(s).is_ok()) { *held = s; }
    let mut g = Gate::read(&held);
    let out = f(&mut g);
    let new = g.write();
    if new != *held {
        *held = new;
        if let Some(p) = FILE.get() {
            let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
            if std::fs::write(&tmp, held.as_bytes()).and_then(|_| std::fs::rename(&tmp, p)).is_err() { let _ = std::fs::write(p, held.as_bytes()); }
        }
    }
    out
}

/// May one request of this kind go now? It is counted.
pub fn take(k: Kind) -> bool { !offline() && (k != Kind::Background || awake()) && with(|g| g.take(k, now(), RESTING.load(Relaxed))) }
/// YouTube asked for a pause.
pub fn refused() { eprintln!("youtube: it asks for a pause: nothing more is asked on its own"); with(|g| g.refused(now())) }
/// A lookup was answered: any pause is over.
pub fn answered() { with(|g| g.until = 0) }
/// Whether a pause is on.
pub fn paused() -> bool { with(|g| now() < g.until) }
/// When it ends (unix seconds), if one is on.
pub fn until() -> Option<i64> { with(|g| Some(g.until).filter(|u| now() < *u)) }
/// How many went in the last hour.
pub fn count() -> usize { let t = now(); with(|g| g.log.iter().filter(|e| t - e.0 < HOUR).count()) }
/// The viewer's "Try again".
pub fn allow_one() { with(|g| g.pass = now() + 30) }
/// The launcher went to rest, or woke.
pub fn resting(on: bool) { RESTING.store(on, Relaxed) }
/// A test's own ceiling on requests an hour, kept in the file so the yt-dlp stand-in holds to it too.
pub fn limit(n: i64) { with(|g| g.cap = n) }
/// The video's ordinary page on youtube.com, for the pause card's "Watch on YouTube": built from a checked id only.
pub fn watch_page(id: &str) -> Option<String> { (id.len() == 11 && crate::yt::valid_id(id)).then(|| format!("https://www.youtube.com/watch?v={id}")) }
/// What a refusal looks like, in yt-dlp's words.
pub fn asks_for_pause(err: &str) -> bool { let e = err.to_lowercase(); ["not a bot", "http error 429", "too many requests"].iter().any(|w| e.contains(w)) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_is_kept_and_grows_and_only_try_again_gets_past_it() {
        let mut g = Gate::default();
        let t = 1_000_000;
        assert!(g.take(Kind::Play, t, false));
        g.refused(t);
        g.refused(t + 1);
        assert_eq!((g.strikes, g.until), (1, t + PAUSE), "answers together count once");
        let mut g = Gate::read(&g.write());
        for k in [Kind::Play, Kind::Page, Kind::Background, Kind::Ahead] { assert!(!g.take(k, t + HOUR, false), "{k:?} stays quiet after a restart"); }
        g.pass = t + HOUR + 30;
        assert!(!g.take(Kind::Ahead, t + HOUR, false), "the press is the viewer's");
        assert!(g.take(Kind::Play, t + HOUR, false));
        assert!(!g.take(Kind::Play, t + HOUR, false), "one request");
        g.refused(t + HOUR);
        assert_eq!(g.until, t + HOUR + 2 * PAUSE);
        for i in 0..6 { g.refused(t + 2 * HOUR + i * 100 * 60); }
        assert!(g.until - g.last == 24 * HOUR);
        g.refused(g.last + 49 * HOUR);
        assert_eq!(g.strikes, 1, "long quiet starts over");
        assert!(asks_for_pause("ERROR: Sign in to confirm you\u{2019}re not a bot") && asks_for_pause("HTTP Error 429: Too Many Requests"));
        assert!(!asks_for_pause("ERROR: Private video 4290"));
    }

    #[test]
    fn only_a_real_id_becomes_an_address() {
        assert_eq!(watch_page("dQw4w9WgXcQ").as_deref(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        for bad in ["", "short", "dQw4w9WgXcQ&x=1", "../../a/bcde", "dQw4w9WgXc?", "dQw4w9WgXcQQ"] { assert_eq!(watch_page(bad), None, "{bad}"); }
    }

    #[test]
    fn one_low_count_an_hour_for_everything() {
        let mut g = Gate::default();
        let t = 1_000_000;
        assert_eq!((0..100).filter(|_| g.take(Kind::Ahead, t, false)).count(), GUESSES);
        assert_eq!((0..100).filter(|_| g.take(Kind::Background, t, false)).count(), BEHIND_MOST);
        assert_eq!((0..100).filter(|_| g.take(Kind::Page, t, false)).count(), 70 - GUESSES - BEHIND_MOST);
        assert_eq!((0..100).filter(|_| g.take(Kind::Play, t, false)).count(), 20);
        assert!(g.take(Kind::Play, t + HOUR, false), "an hour later");
        assert!(!g.take(Kind::Page, t + HOUR, true) && !g.take(Kind::Ahead, t + HOUR, true) && g.take(Kind::Play, t + HOUR, true), "a resting launcher asks nothing");
        g.cap = 2;
        g.pass = t + 2 * HOUR;
        assert!(!g.take(Kind::Play, t + HOUR, false), "a test's limit holds");
    }
}
