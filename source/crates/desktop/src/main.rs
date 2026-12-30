//! Looney TV for Windows (docs/DESKTOP.md): the X96 box's launcher, full screen on a PC.
//!
//! The launcher is crates/launcher as is (same Slint UI, rows, focus, motion, store). What the box hands to its other
//! apps lands here instead (`route`):
//!   our web app's play request (`<site search>#looney={title..}`) -> crates/resolve -> mpv under the box's Pendant OSD
//!   YouTube = a page of the launcher; its videos and Twitch -> mpv + yt-dlp (no ads); Live / Sports lineups (`looneylive://play/..`) -> mpv
//!   a free site's page -> our WebView2 window (uBlock Origin Lite, no popups, no off-site redirects: web.rs)
//!   a paid service -> our service window (embed.rs) where it is signed in there, else an Edge window (it has the saved
//!   sign-ins), driven to playback by service.rs
//! Voice search (voice.rs, local speech to text) and the mic remote's extra buttons (remote.rs) are the PC's own.
//! Player reports go back through `Ui::helper_event` exactly like tv.looney.web's broadcasts on the box (Continue
//! Watching, next source after a give-up).
//!
//!   LooneyTV.exe [--muted] [--windowed]      the app (data: %LOCALAPPDATA%\LooneyTV, first run seeded from <exe>\seed)
//!   LooneyTV.exe --web <url>                  the ad-blocked page window alone (web.rs)
//!   LooneyTV.exe --svc <id> <url>             a paid service's window alone (embed.rs)
#![cfg_attr(windows, windows_subsystem = "windows")]

mod boot;
#[cfg(windows)]
mod embed;
#[cfg(windows)]
mod fallback;
#[cfg(windows)]
mod overlay;
mod player;
#[cfg(windows)]
mod remote;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod svcsync;
#[cfg(windows)]
mod quiet;
mod voice;
mod ytup;
mod zap;
#[cfg(windows)]
mod web;

use launcher::{data::{self, Item, WEB_PKG}, nav::Key, twitch, yt, Config, Ui};
use ltv_core::{ytplay, ytweb};
use player::{Event, Play, Player};
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::{Rc, Weak}, sync::Arc, time::{Duration, Instant}};

thread_local! {
    static UI: RefCell<Weak<Ui>> = Default::default();
    static DESK: Desk = Desk::default();
}

#[derive(Default)]
struct Desk {
    player: RefCell<Option<Arc<Player>>>,
    playing: RefCell<Option<Playing>>,
    /// title|s|e -> when our resolver last found nothing for it: the next site source gives up at once (every movie / show
    /// site ends in the same resolver, so a second try only adds dead air before the services)
    failed: RefCell<HashMap<String, Instant>>,
    /// the YouTube video asked for a second time after it failed (once is enough)
    /// the video last asked for again, and where it broke
    asked_again: RefCell<(String, f64)>,


    voice: RefCell<Option<std::sync::mpsc::Sender<voice::Cmd>>>,
    /// the mic was pressed over a page: the words are typed there (its window)
    type_to: std::cell::Cell<Option<isize>>,
    /// the mic was pressed in the player: listen as soon as it has closed
    voice_next: std::cell::Cell<bool>,
    /// when the mic / the OK button went down
    mic_at: std::cell::Cell<Option<Instant>>,
    ok_down: std::cell::Cell<bool>,
    ok_hold: slint::Timer,
    /// the remote's held Back (long = home) and held arrow (repeats), the last button down
    back_hold: slint::Timer,
    repeat: Rc<slint::Timer>,
    bounced: std::cell::Cell<Option<(u16, Instant)>>,
}

/// Set once at start: (muted for QA, data dir, this exe).
static CONF: std::sync::OnceLock<(bool, PathBuf, PathBuf)> = std::sync::OnceLock::new();
fn conf() -> &'static (bool, PathBuf, PathBuf) { CONF.get().expect("conf") }

#[derive(Clone)]
enum Playing {
    /// a title from a site source: the request as the launcher built it
    Title { req: Value, se: Option<(i64, i64)>, next: Option<(i64, i64)> },
    /// YouTube: the video, then the queue that follows it
    Video { id: String, req: Value, queue: Vec<Value> },
    /// a Live / Sports lineup, playing channel `at`
    Lineup { lu: Value, at: usize },
    /// a Twitch stream (the box hands it to its ExoPlayer demo)
    Direct { url: String },
}

fn with_ui(f: impl FnOnce(&Ui)) { UI.with(|u| if let Some(ui) = u.borrow().upgrade() { f(&ui) }) }
/// Run on the UI thread (player and resolver threads report through here).
fn ui_later(f: impl FnOnce() + Send + 'static) { let _ = slint::invoke_from_event_loop(f); }
fn helper(v: Value) { with_ui(|ui| ui.helper_event(&v.to_string())) }

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(n) = u8::from_str_radix(&s[i + 1..i + 3], 16) { out.push(n); i += 3; continue; }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `page#looney=<json>` -> (page, request)
fn split_req(url: &str) -> (String, Option<Value>) {
    match url.split_once("#looney=") {
        Some((page, r)) => (page.to_string(), serde_json::from_str(&pct_decode(r)).ok()),
        None => (url.to_string(), None),
    }
}

/// The host of a plain http(s) URL (no user info), lower case; "" for anything else.
fn host_of(u: &str) -> String {
    url::Url::parse(u).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none())
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default()
}
fn is_twitch(u: &str) -> bool { let h = host_of(u); h == "twitch.tv" || h == "www.twitch.tv" }
use launcher::yt::is_youtube;
/// What a log may say of an address: its host alone. Sign-in addresses carry tokens in the path, query and fragment.
fn log_host(u: &str) -> String {
    url::Url::parse(u).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| "(no host)".into())
}

fn hex(s: &str) -> [u8; 3] {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0xCFE4FF);
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

// ------------------------------------------------------------------------------------------------------------ routing

/// What the box would hand to another app (`launch(package, url)`), done on the PC.
fn route(pkg: &str, url: &str) -> Result<(), String> {
    eprintln!("route: {pkg} {}", log_host(url));
    // whatever is asked for now: what an earlier page still reports is dropped
    ROUTE_NO.fetch_add(1, Relaxed);
    // the sleep timer: the launcher itself comes to the front, and what plays stops
    if pkg == "tv.looney.launcher" {
        quit_player();
        if let Some(s) = SERVICE.lock().unwrap_or_else(|e| e.into_inner()).take() { s.store(true, std::sync::atomic::Ordering::Relaxed); }
        return Ok(());
    }
    if pkg == twitch::PLAYER {
        play(Playing::Direct { url: url.into() }, Play { title: "Twitch".into(), url: url.into(), ytdl: is_twitch(url), live: true, ..Default::default() }, "Tuning in");
        return Ok(());
    }
    if let Some(b64) = url.strip_prefix("looneylive://play/") {
        let lu = decode_lineup(b64).ok_or("bad lineup")?;
        let at = lu["at"].as_u64().unwrap_or(0) as usize;
        play_lineup(lu, at);
        return Ok(());
    }
    let (page, req) = split_req(url);
    if is_youtube(&page) || (url.is_empty() && (pkg == yt::SMARTTUBE || pkg == yt::SMARTTUBE_OLD)) {
        // YouTube is a page of the launcher (pages/youtube.rs): a video plays, everything else opens there
        match yt::link(&page) {
            yt::Link::Video(id, at) => play_video(&id, at, req.unwrap_or(Value::Null)),
            l => { quit_player(); ui_later(move || with_ui(|ui| ui.youtube_link(l))); }
        }
        return Ok(());
    }
    if pkg == WEB_PKG {
        match req {
            // a title to play from a site source: our resolver (the box's web app does the same first)
            Some(r) if for_our_player(&r) => { play_title(r); return Ok(()); }
            _ => {}
        }
        quit_player();
        // a paid service's page (sign-in, its player page): Edge, which has the DRM; anything else: our ad-blocked window
        match data::service_for(&page) {
            Some(s) if s.subscription() => open_service(s.id, &page, req.unwrap_or(Value::Null)),
            _ => open_web(&page),
        }
        return Ok(());
    }
    // an official app: its https deep link, or its home page, in Edge
    let Some(s) = data::SERVICES.iter().find(|s| s.package == pkg) else { return Err("app is not installed".into()) };
    let page = if url.starts_with("https://") { url.to_string() } else { launcher::signin::web_fallback(s, "").ok_or("app is not installed")? };
    quit_player();
    if s.subscription() { open_service(s.id, &page, Value::Null) } else { open_web(&page) }
    Ok(())
}

/// A play request for our own player: a title from a site source. A paid service's request (svc::play_req) names a "site" too, but
/// says which service it is ("svc"): that one plays on the service.
fn for_our_player(r: &Value) -> bool { r["title"].is_string() && r["site"].is_string() && !r["svc"].is_string() }

fn decode_lineup(b64: &str) -> Option<Value> {
    use base64::Engine;
    use std::io::Read;
    let z = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64.trim_end_matches('=')).ok()?;
    let mut s = String::new();
    flate2::read::GzDecoder::new(&z[..]).read_to_string(&mut s).ok()?;
    serde_json::from_str(&s).ok()
}

/// The service page open now: setting this closes it.
static SERVICE: std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>> = std::sync::Mutex::new(None);

/// A paid service's page, driven to playback (service.rs): in our own service window (embed.rs) where the service is
/// known to be signed in there, else in Edge, with what Edge has saved, on the user's profile.
#[cfg(windows)]
fn open_service(id: &'static str, page: &str, req: Value) {
    use service::Report;
    if !page.starts_with("https://") { return; }
    // a title still being looked for elsewhere is no longer wanted
    PLAY_NO.fetch_add(1, Relaxed);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(old) = SERVICE.lock().unwrap_or_else(|e| e.into_inner()).replace(stop.clone()) { old.store(true, Relaxed); }
    let job = service::Job::new(id, page, &req);
    let (there, again) = (embed::signed_in(id), (page.to_string(), req.clone()));
    let web = WEB_OPENED.load(Relaxed);
    let name = data::service(id).map_or("The service", |s| s.name);
    eprintln!("service: {id} {:?} {:?}", job.title, job.se);
    // a play has our loader in front of the page until its picture runs; a sign-in is the user's to see
    let s = |k: &str| req[k].as_str().unwrap_or_default().to_string();
    let cover = if job.title.is_empty() { 0 } else {
        let meta = job.se.map_or_else(|| s("year"), |(a, b)| format!("S{a} \u{b7} E{b}"));
        let meta = [fallback::take_note().unwrap_or_default(), meta].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
        overlay::cover(overlay::Cover { service: name.into(), title: job.title.clone(), meta, accent: hex(&s("accent")), poster: s("poster"), backdrop: s("backdrop") })
    };
    with_ui(|ui| ui.paused());
    if !there { off_the_taskbar(stop.clone()); }
    std::thread::spawn(move || {
        let (last, title, se) = (req["last"] == true, job.title.clone(), job.se.unwrap_or((0, 0)));
        let (movie, cached, year) = (req["kind"] == "movie", req["cached"] == true, req["year"].as_str().unwrap_or_default().to_string());
        // no internet: said at once, instead of a minute and a quarter of loader on every place in turn
        if !title.is_empty() && player::offline() {
            return ui_later(move || if current(&stop) { overlay::off(cover); come_home("This PC has no internet connection right now.".into()) });
        }
        let (mine, left) = (stop.clone(), stop.clone());
        let open = move |u: &str| if there { embed::open(id, u) } else { open_edge(u) };
        let run = std::panic::AssertUnwindSafe(|| fallback::in_turn(&left, || service::run(job, stop.clone(), cover, open, move |r, sent| {
            eprintln!("service {id}: {r:?}");
            let (title, mine, again, year) = (title.clone(), mine.clone(), again.clone(), year.clone());
            ui_later(move || {
                // an older page's last word says nothing once a newer one is open
                if !current(&mine) { return; }
                use fallback::Then;
                let then = fallback::then(&r, !title.is_empty(), last, there, mine.load(Relaxed));
                let forget = |url: &str| helper(json!({"kind": "svcurl", "package": WEB_PKG, "svc": id, "title": title, "year": year, "season": se.0, "episode": se.1, "url": url}));
                if there && matches!(r, Report::Playing(_) | Report::SignedIn) && then != Then::Drop { embed::set_signed_in(id, true); }
                if let Report::GaveUp(why) = r {
                    // a remembered player address that led nowhere is not tried again
                    if then != Then::Drop && !why.is_empty() && cached { forget(""); }
                }
                match then {
                    Then::Playing => {
                        helper(json!({"kind": "signed", "package": WEB_PKG, "service": id}));
                        // straight to its player next time
                        if let Report::Playing(url) = &r { if !url.is_empty() && (se.1 > 0 || movie) { forget(url); } }
                    }
                    Then::SignedIn => { helper(json!({"kind": "signed", "package": WEB_PKG, "service": id})); with_ui(|ui| ui.app().set_toast(format!("{name} is signed in").into())); }
                    // our window can't: the same page in Edge, and Edge from now on (until signed in here again)
                    Then::Edge => { embed::set_signed_in(id, false); let mut req = again.1; req["sent"] = sent.into(); open_service(id, &again.0, req) }
                    // a play goes on to the next source; a sign-in page stays up for the user
                    Then::Next(why) => {
                        mine.store(true, Relaxed);
                        fallback::note(format!("{name}: {why}"));
                        let why = if why == "signed out" { format!("signed out of {id}") } else { why.to_string() };
                        helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": name, "why": why}));
                    }
                    Then::Stop(why) => {
                        mine.store(true, Relaxed);
                        come_home(if why == "no window" { format!("{name} did not open. Press OK to try again.") } else { format!("{name}: {why}.") });
                    }
                    // the last source for the title: its session ended all the same
                    Then::SignedOut => helper(json!({"kind": "signed-out", "package": WEB_PKG, "service": id})),
                    Then::Closed => with_ui(|ui| {
                        // another source took over meanwhile: its window stays in front
                        if !no_page_since(web) || DESK.with(|d| d.player.borrow().is_some()) || service::WINDOW.load(Relaxed) != 0 { return; }
                        ui.resumed();
                        use slint::winit_030::WinitWindowAccessor;
                        ui.app().window().with_winit_window(|w| { w.focus_window(); });
                    }),
                    Then::Drop | Then::Stay => {}
                }
            });
        })));
        match std::panic::catch_unwind(run) {
            Ok(true) => {}
            // left before its turn came: nothing was opened
            Ok(false) => ui_later(move || if current(&stop) { overlay::off(cover); come_home(String::new()) }),
            Err(_) => { overlay::off(cover); ui_later(move || come_home(format!("{name} did not open. Press OK to try again."))) }
        }
    });
}

/// Is `job` still the service page asked for last?
#[cfg(windows)]
fn current(job: &Arc<std::sync::atomic::AtomicBool>) -> bool { !SERVICE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| !Arc::ptr_eq(s, job)) }

/// The launcher is in front again, saying `say` ("" = nothing to say).
#[cfg(windows)]
fn come_home(say: String) {
    with_ui(|ui| {
        ui.resumed();
        use slint::winit_030::WinitWindowAccessor;
        ui.app().window().with_winit_window(|w| { w.focus_window(); });
        if !say.is_empty() { ui.app().set_toast(say.into()); }
    });
}

/// Edge's service window is a part of Looney TV while it is up: no taskbar button of its own.
/// ponytail: looked for over the first two minutes (the page may move to a second window); it keeps its Alt-Tab entry
#[cfg(windows)]
fn off_the_taskbar(stop: Arc<std::sync::atomic::AtomicBool>) {
    use windows::Win32::{System::Com::*, UI::Shell::{ITaskbarList, TaskbarList}};
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(bar) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { return };
        if bar.HrInit().is_err() { return; }
        for _ in 0..240 {
            std::thread::sleep(Duration::from_millis(500));
            if stop.load(std::sync::atomic::Ordering::Relaxed) { return; }
            let h = service::WINDOW.load(std::sync::atomic::Ordering::Relaxed);
            if h != 0 { let _ = bar.DeleteTab(windows::Win32::Foundation::HWND(h as _)); }
        }
    });
}

fn open_edge(url: &str) { edge(url, "--start-fullscreen") }
/// The same, as an ordinary window (svcsync.rs puts it out of sight).
#[cfg(windows)]
fn open_edge_window(url: &str) { edge(url, "--window-size=1280,900") }
fn edge(url: &str, how: &str) {
    if !(url.starts_with("https://") || cfg!(any(test, feature = "qa")) && url.starts_with("file:")) { return; }
    let edge = [r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"]
        .into_iter().find(|p| std::path::Path::new(p).exists());
    eprintln!("edge: {}", log_host(url));
    // outside our job: the user's browser stays when the app ends
    let r = match edge {
        Some(e) => boot::spawn_free(std::process::Command::new(e).arg(how).arg(format!("--app={url}"))),
        None => boot::spawn_free(std::process::Command::new("explorer").arg(url)),
    };
    if let Err(e) = r { eprintln!("edge: {e}"); }
}

/// Our ad-blocked page window (web.rs), as its own process: a page can never take the launcher down with it.
fn open_web(url: &str) {
    // YouTube never opens as a web page, whatever led here
    if is_youtube(url) { let _ = route(yt::SMARTTUBE, url); return; }
    if !(url.starts_with("https://") || url.starts_with("http://")) { return; }
    web_window(url);
}
/// The pause card's "Watch on YouTube": the page opens once our player has gone.
static WATCH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn web_window(url: &str) {
    // (not PLAY_NO: our player closing for this very page counts that one up)
    let no = ROUTE_NO.load(Relaxed);
    let exe = conf().2.clone();
    eprintln!("web: {}", log_host(url));
    let mut c = std::process::Command::new(exe);
    embed::owned(&mut c);
    // (a YouTube video's page says where it was left)
    if is_youtube(url) { c.stdout(std::process::Stdio::piped()); }
    match c.arg("--web").arg(url).spawn() {
        Ok(child) => {
            WEB_OPENED.fetch_add(1, Relaxed);
            let sought = web::sought(url).map(|x| x.0);
            let watched = is_youtube(url);
            std::thread::spawn(move || {
                let end = child.wait_with_output().ok();
                let code = end.as_ref().and_then(|e| e.status.code());
                let at: Value = end.and_then(|e| serde_json::from_slice(&e.stdout).ok()).unwrap_or_default();
                ui_later(move || {
                    if let (Some(id), Some(pos), Some(dur)) = (at["id"].as_str(), at["pos"].as_f64(), at["dur"].as_f64()) {
                        with_ui(|ui| ui.youtube_progress(id, at["title"].as_str().unwrap_or_default(), at["channel"].as_str().unwrap_or_default(), pos, dur));
                    }
                    if ROUTE_NO.load(Relaxed) != no { return; }
                    // back in front (a service's page closing behind this one left that to us)
                    with_ui(|ui| ui.resumed());
                    // from the pause card: back to the card that was pressed, the keys ours again
                    if watched { with_ui(|ui| { use slint::winit_030::WinitWindowAccessor; ui.youtube_back(); ui.app().window().with_winit_window(|w| { w.focus_window(); }); }); }
                    // as any other place that cannot play: the next one, or the launcher says why
                    let Some(site) = sought.filter(|_| code == Some(web::NOT_THERE)) else { return };
                    eprintln!("web: {site} does not have it");
                    helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": site, "why": "not there"}));
                });
            });
        }
        Err(e) => { eprintln!("web: {e}"); with_ui(|ui| ui.app().set_toast("The page did not open. Press OK to try again.".into())); }
    }
}

// ------------------------------------------------------------------------------------------------------------ player

fn quit_player() { if let Some(p) = DESK.with(|d| d.player.borrow().clone()) { p.quit() } }

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
/// The player open now, and the play asked for last: what an older one still reports or finds is dropped.
static PLAYER_NO: AtomicU64 = AtomicU64::new(0);
static PLAY_NO: AtomicU64 = AtomicU64::new(0);
static ROUTE_NO: AtomicU64 = AtomicU64::new(0);
/// Web page windows opened so far: a service's page that closes afterwards does not take the front from one.
static WEB_OPENED: AtomicU64 = AtomicU64::new(0);
fn no_page_since(then: u64) -> bool { WEB_OPENED.load(Relaxed) == then }

/// The player window: the one open, or a new one (the loader names what is coming at once).
fn player(first: Play, stage: &str) -> Option<Arc<Player>> {
    // the player is what was asked for now: a service's page still open or opening goes
    #[cfg(windows)]
    service::back();
    if let Some(p) = DESK.with(|d| d.player.borrow().clone()).filter(|p| !p.closed()) { p.load_wait(first, stage); return Some(p); }
    let (exe_dir, muted) = (conf().2.parent().map(PathBuf::from).unwrap_or_default(), conf().0);
    // mpv starts this exe in yt-dlp's place (ytplay::helper): it has the answers fetched ahead
    let (mpv, ytdl) = (exe_dir.join("mpv").join("mpv.exe"), conf().2.clone());
    // an older player that is still closing has no say any more
    let no = PLAYER_NO.fetch_add(1, Relaxed) + 1;
    match Player::open(&mpv, Some(&ytdl).filter(|y| y.exists()).map(|y| y.as_path()), &exe_dir.join("fonts"), &conf().1, first, stage, muted, move |e| ui_later(move || if PLAYER_NO.load(Relaxed) == no { player_event(e) })) {
        Ok(p) => {
            DESK.with(|d| *d.player.borrow_mut() = Some(p.clone()));
            with_ui(|ui| ui.paused());
            Some(p)
        }
        Err(e) => { eprintln!("player: {e}"); with_ui(|ui| ui.app().set_toast(format!("The player did not start: {e}").into())); None }
    }
}

fn play(what: Playing, p: Play, stage: &str) {
    PLAY_NO.fetch_add(1, Relaxed); SPARE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    DESK.with(|d| *d.playing.borrow_mut() = Some(what));
    if let Some(pl) = player(p.clone(), stage) { pl.load(p); }
}

/// The title's other streams, tried in turn when the one playing fails.
static SPARE: std::sync::Mutex<Vec<Play>> = std::sync::Mutex::new(Vec::new());

fn find_item(title: &str) -> Option<Item> {
    let mut found = None;
    with_ui(|ui| {
        let h = ui.home();
        found = data::title_near(h.sections.iter().flatten().flat_map(|r| &r.items).chain(&h.catalog).filter(|i| !i.site), &store::norm(title)).cloned();
    });
    found
}

/// A title from a site source: the loader at once, our resolver behind it, the stream under the Pendant OSD.
fn play_title(req: Value) {
    let s = |k: &str| req[k].as_str().unwrap_or_default().to_string();
    let title = s("title");
    let (season, episode) = (req["season"].as_i64().unwrap_or(0), req["episode"].as_i64().unwrap_or(0));
    let anime = s("kind") == "anime";
    let movie = !anime && (s("type") == "movie" || (season == 0 && s("type") != "show"));
    let se = (!movie).then(|| (season.max(1), episode.max(1)));
    let key = format!("{}|{:?}", store::norm(&title), se);
    let last = req["last"].as_bool().unwrap_or(false);
    let site = s("site");
    // the same title just failed here: this site would end in the same resolver, so move on at once
    if !last && DESK.with(|d| d.failed.borrow().get(&key).is_some_and(|t| t.elapsed() < Duration::from_secs(90))) {
        eprintln!("play: {title} {se:?} failed a moment ago, {site} skipped");
        let no = PLAY_NO.load(Relaxed);
        ui_later(move || if PLAY_NO.load(Relaxed) == no { helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": site, "why": "no stream"})) });
        return;
    }
    let it = find_item(&title);
    let db = conf().1.join("looney.db");
    let eps = it.as_ref().filter(|_| se.is_some()).map(|i| data::episodes(&db, i)).unwrap_or_default();
    let ep = se.and_then(|x| eps.iter().find(|e| (e.s, e.e) == x));
    let next = se.and_then(|x| eps.iter().position(|e| (e.s, e.e) == x)).and_then(|i| eps.get(i + 1)).filter(|e| e.s > 0).map(|e| (e.s, e.e));
    let year = s("year");
    let eyebrow = match (se, ep) {
        (Some((a, b)), Some(x)) if !x.name.is_empty() => format!("S{a} \u{b7} E{b} \u{b7} {}", x.name),
        (Some((a, b)), _) => format!("S{a} \u{b7} E{b}"),
        _ => year.clone(),
    };
    let at = req["at"].as_f64().unwrap_or(0.0);
    let meta = [year.as_str(), if anime { "English dub" } else { "" }].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
    let plot = ep.map(|e| e.text.clone()).filter(|t| !t.is_empty()).or_else(|| it.as_ref().map(|i| i.summary.clone())).unwrap_or_default();
    let base = Play { title: title.clone(), eyebrow, meta, plot, accent: hex(&s("accent")), start: at, next: next.map(|(a, b)| format!("S{a} \u{b7} E{b}")).unwrap_or_default(),
        poster: s("poster"), backdrop: s("backdrop"), pills: true, ..Default::default() };
    let no = PLAY_NO.fetch_add(1, Relaxed) + 1; SPARE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    DESK.with(|d| *d.playing.borrow_mut() = Some(Playing::Title { req: req.clone(), se, next }));
    #[cfg(windows)]
    let stage = fallback::take_note().map_or_else(|| "Finding the best stream".to_string(), |w| format!("{w}. Finding a free stream"));
    #[cfg(not(windows))]
    let stage = "Finding the best stream".to_string();
    let Some(p) = player(base.clone(), &stage) else {
        // no player here: the services can still play it
        if !last { helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": site, "why": "no player"})); }
        return;
    };
    with_ui(|ui| p.set_pills(ui.marks(&title)));
    let want = resolve::Want { title: title.clone(), kind: if anime { resolve::Kind::Anime } else if movie { resolve::Kind::Movie } else { resolve::Kind::Show },
        year: year.parse().ok(), season: se.map_or(1, |x| x.0), episode: se.map_or(1, |x| x.1), dub: true, max_height: 0 };
    std::thread::spawn(move || {
        let t = Instant::now();
        let got = std::panic::catch_unwind(|| resolve::resolve(&want)).unwrap_or_else(|_| Err(anyhow::anyhow!("the resolver stopped")));
        if PLAY_NO.load(Relaxed) != no || p.closed() { eprintln!("resolve: {title} {se:?}: something else plays by now"); return; }
        let mut all = got.as_ref().map(|v| v.clone()).unwrap_or_default().into_iter();
        match all.next() {
            Some(st) => {
                eprintln!("resolve: {title} {se:?} -> {} {}p {:?} in {:.1} s", st.source, st.height, st.format, t.elapsed().as_secs_f32());
                p.stage("Checking the stream", 1);
                let play = |st: resolve::Stream, base: Play| {
                    let detail = [if st.height > 0 { format!("{}p", st.height) } else { String::new() }, if st.dub { "DUB".into() } else { String::new() }, st.source.split(' ').next().unwrap_or("").to_uppercase()]
                        .into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
                    Play { url: st.url, headers: st.headers, detail, subs: st.subs.into_iter().filter(|x| x.lang.starts_with("en")).map(|x| (x.lang, x.url)).collect(), intro: st.intro, outro: st.outro, ..base }
                };
                // the resolver's other streams, best first: the player moves on to these when one fails (the box does too)
                *SPARE.lock().unwrap_or_else(|e| e.into_inner()) = all.take(3).map(|s| play(s, base.clone())).collect();
                p.load(play(st, base));
            }
            None => {
                eprintln!("resolve: {title} {se:?} -> nothing in {:.1} s ({})", t.elapsed().as_secs_f32(), got.err().map(|e| e.to_string()).unwrap_or_default());
                ui_later(move || {
                    DESK.with(|d| d.failed.borrow_mut().insert(key, Instant::now()));
                    // Back, or another title, while this waited for the UI thread: it starts nothing
                    if PLAY_NO.load(Relaxed) != no || p.closed() { return; }
                    #[cfg(windows)]
                    if !last { fallback::note("No free stream found".into()); }
                    if last { lost(p, "None of your sources has a stream of this right now. It may be there later.", another(&req)); }
                    else { helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": site, "why": "no stream"})); }
                });
            }
        }
    });
}

fn next_title(queue: &[Value]) -> String { queue.first().and_then(|q| q["title"].as_str()).map(|t| t.chars().take(34).collect()).unwrap_or_default() }

fn video_play(req: &Value, id: &str, at: i64, next: String) -> Play {
    Play { title: req["title"].as_str().unwrap_or("YouTube").into(), eyebrow: req["channel"].as_str().unwrap_or_default().into(), url: format!("https://www.youtube.com/watch?v={id}"), ytdl: true,
        start: at as f64, live: req["live"] == true, next, ..Default::default() }
}

fn play_video(id: &str, at: i64, req: Value) {
    if req["live"] == true { ytplay::is_live(id); }
    let queue = req["queue"].as_array().cloned().unwrap_or_default();
    let p = video_play(&req, id, at, next_title(&queue));
    // a trailer (it comes without a name) is over when it is over
    let alone = queue.is_empty() && !p.live && req["title"].is_string();
    play(Playing::Video { id: id.into(), req, queue }, p, "Asking YouTube for the video");
    // one refused address (a 403 on the sound, say) leaves mpv standing on the first picture without a word
    let (it, from) = (id.to_string(), at as f64);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(6));
        ui_later(move || {
            let Some(Playing::Video { id, req, queue }) = DESK.with(|d| d.playing.borrow().clone()) else { return };
            if id == it && DESK.with(|d| d.player.borrow().as_ref().is_some_and(|p| p.stuck(from))) { eprintln!("youtube: {id} stands still"); video_failed(id, req, queue, from) }
        });
    });
    if !alone { return; }
    // nothing after it: what YouTube shows beside it comes next
    let id = id.to_string();
    std::thread::spawn(move || {
        let more = ytweb::related(&id).map_err(|e| eprintln!("youtube related: {e}")).unwrap_or_default();
        ui_later(move || DESK.with(|d| if let Some(Playing::Video { id: now, queue, .. }) = &mut *d.playing.borrow_mut() {
            if *now != id || !queue.is_empty() { return; }
            *queue = yt::queue(&more);
            if let Some(p) = &*d.player.borrow() { p.set_next(next_title(queue)); }
        }));
    });
}

fn play_queued(queue: &[Value]) {
    let Some(n) = queue.first() else { return };
    let mut req = n.clone();
    req["queue"] = Value::Array(queue[1..].to_vec());
    let id = n["id"].as_str().unwrap_or_default();
    // a video left part-way goes on from there in a queue too
    let at = yt::resume_points(&conf().1.join("looney.db")).get(id).copied().unwrap_or(0);
    play_video(id, at, req);
}

/// The video's page on youtube.com, at `pos`.
fn on_youtube(id: &str, pos: f64, live: bool) -> Option<String> {
    let page = ltv_core::ytgate::watch_page(id)?;
    Some(if pos >= 5.0 && !live { format!("{page}&t={}s", pos as i64) } else { page })
}

/// The video did not play, or broke off at `pos`. An answer kept from earlier may have gone stale: asked for once more. Else say
/// why, and go on with the queue when the fault is this video's own.
fn video_failed(id: String, req: Value, queue: Vec<Value>, pos: f64) {
    // once per place: it may run out again later (a long pause), but a video that breaks where it broke is not tried for ever
    let (was, at) = DESK.with(|d| d.asked_again.replace((id.clone(), pos)));
    ytplay::forget(&id);
    if !ytplay::no_answer(&id) && (was != id || pos > at + 60.0) {
        eprintln!("youtube: {id} asked for again");
        let mut req = req;
        req["queue"] = Value::Array(queue);
        return play_video(&id, pos as i64, req);
    }
    // YouTube wants a pause: our player gets nothing for hours, and its own page plays the video, at the same place
    if ltv_core::ytgate::paused() { if let Some(page) = on_youtube(&id, pos, req["live"] == true) {
        eprintln!("youtube: {id} plays on its own page");
        *WATCH.lock().unwrap() = Some(page);
        return quit_player();
    } }
    let Some(pl) = DESK.with(|d| d.player.borrow().clone()) else { return };
    let (msg, skip) = ytplay::why(&id);
    eprintln!("youtube: {id}: {msg}");
    if ytplay::unexplained(&msg) { update_ytdlp(true); }
    if !skip || queue.is_empty() { return pl.error(&msg, !queue.is_empty()); }
    let next = queue[0]["id"].as_str().unwrap_or_default();
    ytplay::ahead(next);
    pl.load_wait(video_play(&queue[0], next, 0, String::new()), &format!("{msg} Next one coming up"));
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2500));
        ui_later(move || {
            let same = DESK.with(|d| matches!(&*d.playing.borrow(), Some(Playing::Video { id: now, .. }) if *now == id) && d.player.borrow().as_ref().is_some_and(|p| !p.closed()));
            if same { play_queued(&queue) }
        });
    });
}

fn play_lineup(lu: Value, at: usize) {
    let Some(c) = lu["ch"].get(at).cloned() else { return };
    let live = lu["live"].as_bool().unwrap_or(false);
    let now_on = c["e"].get(0).and_then(|e| e.get(1)).and_then(|t| t.as_str()).unwrap_or_default().to_string();
    let name = c["c"].as_str().unwrap_or_default().to_string();
    let eyebrow = match c["n"].as_i64() { Some(n) if n > 0 => format!("{n} · {name}"), _ => if live { name.clone() } else { c["s"].as_str().unwrap_or_default().into() } };
    let next = lu["ch"].get(at + 1).and_then(|n| n["c"].as_str()).map(|t| t.chars().take(34).collect()).unwrap_or_default();
    let url = c["u"].as_str().unwrap_or_default().to_string();
    let p = Play { title: if now_on.is_empty() { name } else { now_on }, eyebrow, detail: if live { c["s"].as_str().unwrap_or_default().into() } else { String::new() },
        url: if live { zap::ahead(&url) } else { url.clone() }, ytdl: is_youtube(&url) || is_twitch(&url), live, zap: live, next, ..Default::default() };
    if live { zap::prepare(&lu, at); }
    if let Some(id) = c["i"].as_str() { let id = id.to_string(); ui_later(move || helper(json!({"kind": "live", "package": WEB_PKG, "id": id}))); }
    play(Playing::Lineup { lu, at }, p, "Tuning in");
}

thread_local! {
    static RETRY: std::cell::RefCell<zap::Retry> = Default::default();
    /// the channel before this one, the digits typed, and the wait after the last digit
    static LAST: std::cell::RefCell<String> = Default::default();
    static ENTRY: std::cell::RefCell<zap::Entry> = Default::default();
    static ENTRY_WAIT: slint::Timer = Default::default();
}

/// A channel plays, or has given up: the guide puts the ones that do not answer last.
fn live_health(lu: &Value, at: usize, failed: bool) {
    if let Some(id) = lu["ch"][at]["i"].as_str() { ltv_core::live::set_dead(&conf().1, id, failed, ltv_core::now()); }
}

/// A live stream broke or stalled: ask again, then say so and stay (Up / Down still switch).
fn live_failed(lu: Value, at: usize) {
    let url = lu["ch"][at]["u"].as_str().unwrap_or_default().to_string();
    if RETRY.with_borrow_mut(|r| r.again(&url, Instant::now())) { return play_lineup(lu, at); }
    live_health(&lu, at, true);
    let name = lu["ch"][at]["c"].as_str().unwrap_or("This channel");
    if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { pl.error(&format!("{name} isn't answering. Up or Down for another channel."), false) }
}

/// Watch another channel of the lineup, remembering this one.
fn tune(lu: Value, from: usize, to: usize) {
    if from == to { return; }
    LAST.set(lu["ch"][from]["i"].as_str().unwrap_or_default().into());
    play_lineup(lu, to);
}

/// Up / Down (the list), channel up / down (the numbers), last, digits: the box's PlayerActivity rules.
fn zap_key(k: &str, lu: Value, at: usize) {
    let say = |t: &str| if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { pl.toast(t) };
    let digit = k.chars().next().filter(char::is_ascii_digit);
    if digit.is_none() { ENTRY.with_borrow_mut(|e| e.0.clear()); ENTRY_WAIT.with(|t| t.stop()); }
    match k {
        "up" | "chdn" => { let to = zap::step(&lu, at, -1); tune(lu, at, to) }
        "down" | "chup" => { let to = zap::step(&lu, at, 1); tune(lu, at, to) }
        "last" | "0" if ENTRY.with_borrow(|e| e.0.is_empty()) => match LAST.with_borrow(|id| zap::by_id(&lu, id)) { Some(to) => tune(lu, at, to), None => say("No last channel yet") },
        _ => if let Some(d) = digit {
            say(&ENTRY.with_borrow_mut(|e| e.push(d, &lu)));
            ENTRY_WAIT.with(|t| t.start(slint::TimerMode::SingleShot, Duration::from_millis(1600), || {
                let n = ENTRY.with_borrow_mut(|e| std::mem::take(&mut e.0)).parse().unwrap_or(0);
                let Some(Playing::Lineup { lu, at }) = DESK.with(|d| d.playing.borrow().clone()) else { return };
                if let Some(to) = zap::by_number(&lu, n) { tune(lu, at, to) }
            }));
        }
    }
}

/// The box's player reports, from ours: Continue Watching and the hand-off to the next source.
fn report(kind: &str, pos: f64, dur: f64) {
    let Some(Playing::Title { req, se, .. }) = DESK.with(|d| d.playing.borrow().clone()) else { return };
    if pos <= 0.0 { return; }
    let (s, e) = se.unwrap_or((0, 0));
    helper(json!({"kind": kind, "package": WEB_PKG, "title": req["title"], "season": s, "episode": e, "pos": pos, "dur": dur, "service": req["site"]}));
}

/// The launcher may still have a source for this title: this play was not its last one (`last` is also set on our own retries).
fn another(req: &Value) -> bool { !SPARE.lock().unwrap_or_else(|e| e.into_inner()).is_empty() || req.get("only").unwrap_or(&req["last"]) != &Value::Bool(true) }

/// The error card. The look whether it is the internet that is away waits for the network, so not here.
fn lost(p: Arc<Player>, msg: &'static str, another: bool) {
    let no = PLAY_NO.load(Relaxed);
    std::thread::spawn(move || {
        let msg = if player::offline() { "This PC has no internet connection right now. Check it, then try again." } else { msg };
        if PLAY_NO.load(Relaxed) == no { p.error(msg, another); }
    });
}

fn player_event(e: Event) {
    // the place moves along with the picture, so a retry or another source goes on from it
    if let Event::Progress { pos, .. } | Event::Ended { pos, eof: false, .. } = &e {
        if *pos > 0.0 { DESK.with(|d| if let Some(Playing::Title { req, .. }) = &mut *d.playing.borrow_mut() { req["at"] = (*pos).into(); }); }
    }
    let playing = DESK.with(|d| d.playing.borrow().clone());
    if !matches!(e, Event::Progress { .. }) { eprintln!("player: {e:?}"); }
    match (e, playing) {
        (Event::Progress { pos, dur } | Event::Ended { pos, dur, error: false, .. }, Some(Playing::Video { id, req, queue })) => {
            // it plays: the next one's answer is fetched now
            if let Some(n) = queue.first() { ytplay::ahead(n["id"].as_str().unwrap_or_default()); }
            if req["live"] != true { with_ui(|ui| ui.youtube_progress(&id, req["title"].as_str().unwrap_or_default(), req["channel"].as_str().unwrap_or_default(), pos, dur)); }
        }
        (Event::Progress { .. }, Some(Playing::Lineup { lu, at })) => live_health(&lu, at, false),
        (Event::Progress { pos, dur }, _) => report("progress", pos, dur),
        (Event::Ended { pos, dur, error: false, .. }, _) => report("stopped", pos, dur),
        (Event::Ended { error: true, pos, .. }, Some(Playing::Title { mut req, .. })) => {
            let Some(pl) = DESK.with(|d| d.player.borrow().clone()) else { return };
            let spare = { let mut s = SPARE.lock().unwrap_or_else(|e| e.into_inner()); (!s.is_empty()).then(|| s.remove(0)) };
            if let Some(mut next) = spare {
                if pos > 0.0 { next.start = pos; }
                eprintln!("player: trying {} at {:.0} s", next.detail, next.start);
                pl.load(next);
            } else if pos > 60.0 && req["again"].as_f64().is_none_or(|a| pos > a + 60.0) {
                // it played for a while: the addresses have run out (a long pause does that), so ask the sources for new ones
                eprintln!("player: every stream is gone, looking again at {pos:.0} s");
                if req.get("only").is_none() { req["only"] = req["last"].as_bool().unwrap_or(false).into(); }
                req["again"] = pos.into(); req["last"] = true.into();
                play_title(req);
            } else { lost(pl, "Every stream of this stopped answering. Your place is kept.", another(&req)); }
        }
        (Event::Ended { error: true, .. }, Some(Playing::Lineup { lu, at })) if lu["live"] == true => live_failed(lu, at),
        (Event::Ended { error: true, .. }, Some(Playing::Direct { url })) => {
            if RETRY.with_borrow_mut(|r| r.again(&url, Instant::now())) { let _ = route(twitch::PLAYER, &url); }
            else if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { pl.error("This streamer is offline, or Twitch isn't answering.", false) }
        }
        (Event::Zap(k), Some(Playing::Lineup { lu, at })) => zap_key(&k, lu, at),
        (Event::Ended { error: true, pos, .. }, Some(Playing::Video { id, req, queue })) => video_failed(id, req, queue, pos),
        (Event::Ended { error: true, .. }, Some(p)) => {
            let msg = match p { Playing::Lineup { .. } => "This channel isn't answering. It may be off the air.", _ => "This stream isn't answering. It may be over." };
            if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { lost(pl, msg, false) }
        }
        (Event::Next, Some(Playing::Title { mut req, next: Some((s, e)), .. })) => {
            req["season"] = s.into(); req["episode"] = e.into(); req["at"] = 0.into(); req["last"] = true.into(); req["only"] = true.into(); req["again"] = Value::Null;
            play_title(req);
        }
        (Event::Next, Some(Playing::Video { queue, .. })) => play_queued(&queue),
        (Event::Next, Some(Playing::Lineup { lu, at })) if lu["live"] == true => zap_key("down", lu, at),
        (Event::Next, Some(Playing::Lineup { lu, at })) => play_lineup(lu, at + 1),
        (Event::Action(a), Some(_)) if a == "chup" => channel(1),
        (Event::Action(a), Some(_)) if a == "chdn" => channel(-1),
        (Event::Action(a), Some(_)) if a.len() == 1 => {}
        (Event::Action(a), Some(p)) => match (a.as_str(), p) {
            ("retry", Playing::Title { mut req, .. }) => { if req.get("only").is_none() { req["only"] = req["last"].as_bool().unwrap_or(false).into(); } req["last"] = true.into(); req["again"] = Value::Null; DESK.with(|d| d.failed.borrow_mut().clear()); play_title(req) }
            ("retry", Playing::Video { id, req, .. }) => { ltv_core::ytgate::allow_one(); ytplay::forget(&id); let at = yt::resume_points(&conf().1.join("looney.db")).get(&id).copied().unwrap_or(0); play_video(&id, at, req) }
            ("watch", Playing::Video { id, .. }) => if let Some(page) = on_youtube(&id, yt::resume_points(&conf().1.join("looney.db")).get(&id).copied().unwrap_or(0) as f64, false) { *WATCH.lock().unwrap() = Some(page); quit_player() }
            // "Another source" of a video: the next one
            ("another", Playing::Video { queue, .. }) if !queue.is_empty() => play_queued(&queue),
            ("retry", Playing::Lineup { lu, at }) => play_lineup(lu, at),
            ("retry", Playing::Direct { url }) => { let _ = route(twitch::PLAYER, &url); }
            ("another", Playing::Title { req, .. }) if !SPARE.lock().unwrap_or_else(|e| e.into_inner()).is_empty() => {
                let mut next = SPARE.lock().unwrap_or_else(|e| e.into_inner()).remove(0);
                next.start = req["at"].as_f64().unwrap_or(next.start);
                if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { pl.load(next) }
            }
            // "Another source": the launcher's next source for the title (Hud's error card on the box does the same)
            (_, Playing::Title { req, .. }) => {
                // what stays on screen if the launcher turns out to have none (its own word would be hidden behind us)
                if let Some(pl) = DESK.with(|d| d.player.borrow().clone()) { pl.error("No other source has this one.", false); }
                helper(json!({"kind": "gaveup", "package": WEB_PKG, "service": req["site"], "why": "another source"}));
            }
            _ => quit_player(),
        },
        (Event::Pill(id, on), Some(Playing::Title { req, .. })) => with_ui(|ui| ui.mark(req["title"].as_str().unwrap_or_default(), &id, on)),
        (Event::Slept, _) => helper(json!({"kind": "sleep", "package": WEB_PKG})),
        (Event::Closed, _) => {
            eprintln!("player: closed");
            PLAY_NO.fetch_add(1, Relaxed);
            DESK.with(|d| { *d.player.borrow_mut() = None; *d.playing.borrow_mut() = None; });
            if let Some(page) = WATCH.lock().unwrap().take() { return web_window(&page); }
            // closed because a service takes over: the launcher stays behind it
            #[cfg(windows)]
            if overlay::mode() == overlay::Mode::Cover || service::WINDOW.load(Relaxed) != 0 { return; }
            with_ui(|ui| {
                ui.resumed();
                ui.youtube_back();
                use slint::winit_030::WinitWindowAccessor;
                ui.app().window().with_winit_window(|w| { w.focus_window(); });
                if DESK.with(|d| d.voice_next.take()) { ui.voice_start(); }
            });
        }
        _ => {}
    }
}

// ------------------------------------------------------------------------------------------------------------ input

thread_local! { static POINTER: RefCell<remote_pointer::Pointer> = Default::default(); }
#[cfg(windows)]
use remote as remote_pointer;

/// Channel up / down in the player: the lineup's next / last channel; with no lineup, up is Next.
fn channel(d: i64) {
    match DESK.with(|x| x.playing.borrow().clone()) {
        Some(Playing::Lineup { lu, at }) if lu["live"] == true => zap_key(if d > 0 { "chup" } else { "chdn" }, lu, at),
        Some(Playing::Lineup { lu, at }) => if let Some(to) = at.checked_add_signed(d as isize).filter(|i| *i < lu["ch"].as_array().map_or(0, |c| c.len())) { play_lineup(lu, to) },
        _ if d > 0 => if let Some(p) = DESK.with(|x| x.player.borrow().clone()) { p.key("next") },
        _ => {}
    }
}

/// A channel number typed while live TV plays: tune 1.2 s after the last digit.

/// The mouse (the air mouse) on the launcher: movement, left click and wheel are the launcher's own (hover, click and
/// scroll, its TouchAreas); right click and the back button = Back. The pointer shows only while it is moved on purpose.
fn mouse(ui: &Rc<Ui>) {
    use slint::winit_030::{winit::{event::{ElementState, MouseButton, WindowEvent}, keyboard::{Key::Named, NamedKey}}, EventResult, WinitWindowAccessor};
    let w = Rc::downgrade(ui);
    let held = std::cell::Cell::new(0u32);
    // three seconds of rest: the pointer goes
    let rest = slint::Timer::default();
    let wr = Rc::downgrade(ui);
    rest.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        #[cfg(windows)]
        if POINTER.with(|p| p.borrow_mut().rest(Instant::now())) { if let Some(ui) = wr.upgrade() { ui.app().window().with_winit_window(|w| w.set_cursor_visible(false)); } }
    });
    ui.app().window().on_winit_window_event(move |win, ev| {
        let _keep = &rest;
        let Some(ui) = w.upgrade() else { return EventResult::Propagate };
        // the loader of a starting service is up: every key waits for it, Back takes it back
        #[cfg(windows)]
        if let (WindowEvent::KeyboardInput { event, .. }, overlay::Mode::Cover) = (ev, overlay::mode()) {
            if event.state == ElementState::Pressed && matches!(event.logical_key, Named(NamedKey::Escape | NamedKey::BrowserBack | NamedKey::Backspace)) { service::back(); }
            return EventResult::PreventDefault;
        }
        if std::env::var_os("LOONEYTV_DEBUG").is_some() && !matches!(ev, WindowEvent::RedrawRequested | WindowEvent::CursorMoved { .. }) { eprintln!("winit: {ev:?}"); }
        match ev {
            // the launcher sees the pointer only once it really moves (a shake while a button is pressed moves no focus)
            #[cfg(windows)]
            WindowEvent::CursorMoved { position, .. } => {
                let awake = POINTER.with(|p| p.borrow_mut().moved(position.x, position.y, Instant::now()));
                win.with_winit_window(|w| w.set_cursor_visible(awake));
                if awake { EventResult::Propagate } else { EventResult::PreventDefault }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Right | MouseButton::Back, .. } => {
                if *state == ElementState::Released { ui.press(Key::Back); }
                EventResult::PreventDefault
            }
            #[cfg(windows)]
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => { POINTER.with(|p| p.borrow_mut().press(Instant::now())); EventResult::Propagate }
            // a keyboard's key (the remote's arrows are one): the pointer goes; a held Left / Right speeds up along a row
            WindowEvent::KeyboardInput { event, .. } if event.logical_key != Named(NamedKey::BrowserBack) => {
                if event.state == ElementState::Pressed {
                    #[cfg(windows)]
                    { POINTER.with(|p| { let mut p = p.borrow_mut(); p.sleep(); p.press(Instant::now()); }); win.with_winit_window(|w| w.set_cursor_visible(false)); }
                    held.set(if event.repeat { held.get() + 1 } else { 0 });
                    if held.get() > 20 && ui.zone() == launcher::nav::Zone::Rows && ui.page() == launcher::pages::Page::None {
                        match event.logical_key { Named(NamedKey::ArrowLeft) => ui.press(Key::Left), Named(NamedKey::ArrowRight) => ui.press(Key::Right), _ => {} }
                    }
                    if event.logical_key == Named(NamedKey::Home) && !event.repeat { ui.go_home(); }
                }
                EventResult::Propagate
            }
            // the air-mouse remote's Back key is the browser-back key, which Slint does not read as Back
            WindowEvent::KeyboardInput { event, .. } if event.logical_key == Named(NamedKey::BrowserBack) => {
                if event.state == ElementState::Released { ui.press(Key::Back); }
                EventResult::PreventDefault
            }
            _ => EventResult::Propagate,
        }
    });
}

/// A gamepad (XInput / Windows.Gaming.Input): D-pad or left stick move, A = OK, B = Back, X = the hold menu,
/// Start = play / pause. While the player is up its keys go there.
#[cfg(windows)]
fn gamepad(ui: &Rc<Ui>) -> Option<slint::Timer> {
    use gilrs::{Axis, Button, EventType};
    let mut g = gilrs::Gilrs::new().map_err(|e| eprintln!("gamepad: {e}")).ok()?;
    let w = Rc::downgrade(ui);
    let (mut stick, mut held_at) = ((0i8, 0i8), Instant::now());
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = w.upgrade() else { return };
        let mut keys: Vec<&str> = vec![];
        while let Some(ev) = g.next_event() {
            match ev.event {
                EventType::ButtonPressed(b, _) => keys.push(match b {
                    Button::DPadUp => "up", Button::DPadDown => "down", Button::DPadLeft => "left", Button::DPadRight => "right",
                    Button::South => "ok", Button::East | Button::Select => "back", Button::West => "hold", Button::Start => "playpause", _ => continue,
                }),
                EventType::AxisChanged(a, v, _) if matches!(a, Axis::LeftStickX | Axis::LeftStickY) => {
                    let d = if v > 0.6 { 1 } else if v < -0.6 { -1 } else { 0 };
                    let (x, y) = if a == Axis::LeftStickX { (d, stick.1) } else { (stick.0, d) };
                    if (x, y) != stick && (x != 0 || y != 0) { keys.push(match (x, y) { (1, _) => "right", (-1, _) => "left", (_, 1) => "up", _ => "down" }); held_at = Instant::now(); }
                    stick = (x, y);
                }
                _ => {}
            }
        }
        // a stick held over: repeat every 140 ms after 400 ms, like a remote's held arrow
        if stick != (0, 0) && held_at.elapsed() > Duration::from_millis(400) {
            held_at = Instant::now() - Duration::from_millis(260);
            keys.push(match stick { (1, _) => "right", (-1, _) => "left", (_, 1) => "up", _ => "down" });
        }
        let pl = DESK.with(|d| d.player.borrow().clone()).filter(|p| !p.closed());
        pad_keys(&keys, pl.as_deref(), |k| ui.press(k));
    });
    Some(t)
}

/// A gamepad's keys: to the player while it is up, else to the launcher (`press`). Under the loader of a starting service
/// only Back counts, as for the keyboard: it used to reach the launcher behind, and OK could start the title again.
#[cfg(windows)]
fn pad_keys(keys: &[&str], pl: Option<&Player>, mut press: impl FnMut(Key)) {
    for &k in keys {
        if pl.is_none() && overlay::mode() == overlay::Mode::Cover { if k == "back" { service::back(); } continue; }
        match pl {
            Some(p) => p.key(if k == "hold" { "cc" } else { k }),
            None => press(match k { "up" => Key::Up, "down" => Key::Down, "left" => Key::Left, "right" => Key::Right, "ok" => Key::Select, "hold" => Key::Hold, "playpause" => Key::Select, _ => Key::Back }),
        }
    }
}

/// Speech: the engine's reports to the launcher's panel, or typed into the page the mic was pressed over.
fn voice_event(e: voice::Event) {
    use voice::Event::*;
    if let Some(_h) = DESK.with(|d| d.type_to.get()) {
        match e {
            #[cfg(windows)]
            Final(t) => { DESK.with(|d| d.type_to.set(None)); remote::type_into(_h, &spoken(&t)); }
            Error(m) => { eprintln!("voice: {m}"); DESK.with(|d| d.type_to.set(None)); }
            _ => {}
        }
        return;
    }
    with_ui(|ui| match e {
        Level(l) => ui.voice_level(l),
        Thinking => ui.voice_thinking(),
        Partial(t) => ui.voice_partial(&t),
        Final(t) => ui.voice_final(&t),
        Error(m) => ui.voice_error(m),
    });
}

/// What to type into a page's own search box: the name alone, without "search for".
fn spoken(raw: &str) -> String {
    use ltv_core::voice::{clean, intent, Intent};
    match intent(raw) { Intent::None => String::new(), Intent::Search(q) | Intent::Open(q) | Intent::YouTube(q) => q, Intent::Page(_) => clean(raw) }
}

fn say(c: voice::Cmd) { DESK.with(|d| if let Some(t) = &*d.voice.borrow() { let _ = t.send(c); }) }

fn voice_setup(ui: &Rc<Ui>, exe_dir: &std::path::Path) {
    let tx = voice::start(exe_dir.join("voice"), |e| ui_later(move || voice_event(e)));
    DESK.with(|d| *d.voice.borrow_mut() = Some(tx));
    use launcher::pages::voice::Cmd;
    let w = Rc::downgrade(ui);
    ui.set_voice(Box::new(move |c| {
        DESK.with(|d| d.type_to.set(None));
        say(match c { Cmd::Start => voice::Cmd::Start { hint: w.upgrade().map(|u| u.voice_hint()).unwrap_or_default() }, Cmd::Done => voice::Cmd::Done, Cmd::Cancel => voice::Cmd::Cancel })
    }));
}

/// A button of the remote that Windows has no key for, or that needs more than its key (remote.rs: `job` is the table).
#[cfg(windows)]
fn remote_press(p: remote::Press) {
    use remote::{Act, Button as B, Front};
    let window = service::WINDOW.load(std::sync::atomic::Ordering::Relaxed);
    // our service window (embed.rs) is a service's page like Edge's; another Edge window is the user's
    let front = match remote::front() { Front::Edge(h) if h != window => Front::Other, Front::Web(h) if h == window => Front::Edge(h), f => f };
    let playing = remote::playing();
    // letting go: OK was a short press, the mic held is push-to-talk
    if !p.down {
        DESK.with(|d| { d.repeat.stop(); d.back_hold.stop(); });
        match p.button {
            B::Ok if DESK.with(|d| d.ok_down.take()) => { DESK.with(|d| d.ok_hold.stop()); act(remote::job(B::Ok, front, playing, p.keyed, false), front); }
            B::Voice if DESK.with(|d| d.mic_at.take()).is_some_and(|t| t.elapsed() > Duration::from_millis(700)) => {
                if DESK.with(|d| d.type_to.get()).is_some() { say(voice::Cmd::Done) } else { with_ui(|ui| ui.voice_release()) }
            }
            _ => {}
        }
        return;
    }
    POINTER.with(|x| { let mut x = x.borrow_mut(); x.sleep(); x.press(Instant::now()); });
    DESK.with(|d| { d.repeat.stop(); });
    // Settings > Remote is open: the button is shown there and does nothing else (arrows, OK and Back still work it)
    let mut shown = false;
    if front == Front::Launcher && !matches!(p.button, B::Ok | B::Up | B::Down | B::Left | B::Right | B::Back) {
        with_ui(|ui| if ui.page() == launcher::pages::Page::Remote { ui.remote_seen(p.usage); shown = true; });
    }
    if shown || front == Front::Other { return; }
    let now = Instant::now();
    if DESK.with(|d| remote::bounce(p.button, d.bounced.get().and_then(|(u, t)| (u == p.usage).then_some((p.button, t))), now)) { return; }
    DESK.with(|d| d.bounced.set(Some((p.usage, now))));
    // a service is starting under the loader, its window in front or not: Back and Home take it back, the rest waits
    if waits(front, overlay::mode()) && p.button != B::Power { if matches!(p.button, B::Back | B::Home) { service::back(); } return; }
    eprintln!("remote: {:?} in {front:?}", p.button);
    if p.button == B::Voice {
        if DESK.with(|d| d.voice.borrow().is_none()) { return; }
        DESK.with(|d| d.mic_at.set(Some(Instant::now())));
        match front {
            // a second press while it listens: that was all
            Front::Launcher => with_ui(|ui| if ui.voice_on() { ui.voice_release() } else { ui.voice_start() }),
            Front::Player => { DESK.with(|d| d.voice_next.set(true)); quit_player(); }
            Front::Web(h) | Front::Edge(h) => {
                if DESK.with(|d| d.type_to.get()).is_some() { say(voice::Cmd::Done); return; }
                DESK.with(|d| d.type_to.set(Some(h)));
                with_ui(|ui| say(voice::Cmd::Start { hint: ui.voice_hint() }));
            }
            Front::Other => {}
        }
        return;
    }
    // OK waits for its release: held, it is Options
    if p.button == B::Ok {
        DESK.with(|d| {
            d.ok_down.set(true);
            d.ok_hold.start(slint::TimerMode::SingleShot, Duration::from_millis(500), move || if DESK.with(|d| d.ok_down.take()) { act(remote::job(B::Ok, front, playing, false, true), front) });
        });
        return;
    }
    act(remote::job(p.button, front, playing, p.keyed, false), front);
    // held Back: home. (Back itself has acted already: nothing waits for the release.)
    if p.button == B::Back {
        DESK.with(|d| d.back_hold.start(slint::TimerMode::SingleShot, Duration::from_millis(700), || act(Act::Go(remote::Dest::Home), remote::front())));
    }
    // a held arrow or channel button repeats, faster as it goes (Windows repeats a keyboard's arrows itself, not these)
    if matches!(p.button, B::Up | B::Down | B::Left | B::Right | B::ChannelUp | B::ChannelDown) && !p.keyed && !(matches!(front, Front::Edge(_)) && p.button == B::Up && playing) {
        repeat(p.button, 0);
    }
}

#[cfg(windows)]
fn repeat(b: remote::Button, n: u32) {
    DESK.with(|d| d.repeat.start(slint::TimerMode::SingleShot, remote::repeat_gap(n), move || {
        let front = remote::front();
        // ponytail: at most 100 repeats: a lost "let go" cannot scroll for ever
        if n < 100 && front != remote::Front::Other { act(remote::job(b, front, remote::playing(), false, false), front); repeat(b, n + 1); }
    }));
}

/// Nobody sees the page under the loader, so nothing the viewer presses goes to it.
#[cfg(windows)]
fn waits(front: remote::Front, mode: overlay::Mode) -> bool { mode == overlay::Mode::Cover && matches!(front, remote::Front::Launcher | remote::Front::Edge(_)) }

#[cfg(windows)]
fn act(a: remote::Act, front: remote::Front) {
    use remote::{Act, Dest, Front};
    // (an OK released, or a held button's repeat, after the loader came up)
    if waits(front, overlay::mode()) && matches!(a, Act::Tap(_) | Act::Space | Act::Controls) { return; }
    let player = || DESK.with(|d| d.player.borrow().clone());
    // leave whatever is in front for the launcher
    let leave = || match front {
        Front::Player => quit_player(),
        Front::Web(h) => remote::close(h),
        Front::Edge(_) => service::back(),
        _ => {}
    };
    match a {
        Act::Nothing | Act::Pass => {}
        Act::Key(k) => with_ui(|ui| ui.app().invoke_key(k.into())),
        Act::Player(k) => if let Some(p) = player() { p.key(k) },
        Act::Tap(b) => remote::tap(b),
        Act::Space => remote::space(),
        Act::Controls => overlay::toggle_shield(),
        Act::Leave => service::back(),
        Act::Channel(d) => channel(d as i64),
        Act::Go(to) => {
            leave();
            with_ui(|ui| match to {
                Dest::Home => ui.go_home(),
                Dest::Live => ui.open_page(launcher::pages::Page::Live),
                Dest::Sports => ui.open_page(launcher::pages::Page::Sports),
                Dest::Search => { ui.go_home(); ui.app().invoke_key("search".into()) }
                Dest::YouTube => ui.youtube(),
            });
        }
        Act::App(id) => {
            let Some(s) = data::service(id) else { return };
            leave();
            if let Err(e) = route(s.package, "") { eprintln!("remote: {id}: {e}"); }
        }
        // a second press wakes it
        Act::Sleep => {
            leave();
            with_ui(|ui| if ui.idle_level() == 2 { ui.press(Key::Back) } else { ui.go_home(); ui.idle_sleep() });
        }
    }
}

// ------------------------------------------------------------------------------------------------------------ setup

fn update_ytdlp(failed: bool) { if let Some((_, dir, _)) = CONF.get() { ytup::check(dir.clone(), ytdlp(), failed); } }

/// yt-dlp: a newer one fetched since (ytup), else its unpacked build when it is there (the one-file exe unpacks itself on every start: 2 s), else the one beside mpv.
fn ytdlp() -> PathBuf {
    if let Some(p) = ytup::current(&data_dir()) { return p; }
    let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)).unwrap_or_default();
    [dir.join("ytdlp").join("yt-dlp.exe"), dir.join("mpv").join("yt-dlp.exe")].into_iter().find(|p| p.exists()).unwrap_or_else(|| "yt-dlp".into())
}

fn data_dir() -> PathBuf {
    // QA copies run on their own data, never on the user's
    if let Some(d) = std::env::var_os("LOONEYTV_DATA") { return d.into(); }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    base.join("LooneyTV")
}

/// First run: the store, site list and site art shipped in <exe>\seed (a copy of the box's data) become this user's.
fn seed(dir: &std::path::Path, exe_dir: &std::path::Path) {
    let src = exe_dir.join("seed");
    let _ = std::fs::create_dir_all(dir);
    if dir.join("looney.db").exists() { return; }
    for f in ["looney.db", "sites.json", "dubs.json", "wallpaper.png"] {
        if src.join(f).exists() { if let Err(e) = std::fs::copy(src.join(f), dir.join(f)) { eprintln!("seed {f}: {e}"); } }
    }
    let art = src.join("sites-art");
    if art.is_dir() {
        let _ = std::fs::create_dir_all(dir.join("sites-art"));
        for e in std::fs::read_dir(&art).into_iter().flatten().flatten() { let _ = std::fs::copy(e.path(), dir.join("sites-art").join(e.file_name())); }
    }
}

/// `--owner <hwnd>`: the launcher window a page window belongs to (embed::owned).
#[cfg(windows)]
fn owner_arg(args: &[String]) -> isize { args.iter().position(|a| a == "--owner").and_then(|i| args.get(i + 1)?.parse().ok()).unwrap_or(0) }

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().collect();
    // mpv's yt-dlp hook starts us as yt-dlp
    if args.iter().skip(1).any(|a| a == "-J" || a == "--version") {
        std::process::exit(ytplay::helper(&ytdlp(), &data_dir().join("yt"), &args[1..], player::screen()));
    }
    #[cfg(windows)]
    if let Some(i) = args.iter().position(|a| a == "--web") {
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        boot::log_to(&dir);
        boot::panic_hook(false);
        return web::run(args.get(i + 1).cloned().unwrap_or_default(), &dir, args.iter().any(|a| a == "--muted") || std::env::var_os("LOONEYTV_MUTE").is_some(), owner_arg(&args));
    }
    #[cfg(windows)]
    // the service sync's second process (quiet.rs)
    #[cfg(windows)]
    if let Some(i) = args.iter().position(|a| a == "--unmute-after") {
        if let (Some(pid), Some(mark)) = (args.get(i + 1).and_then(|p| p.parse().ok()), args.get(i + 2)) { quiet::guard(pid, std::path::Path::new(mark)); }
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--svc") {
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        boot::log_to(&dir);
        boot::panic_hook(false);
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        return embed::run(arg(i + 1), arg(i + 2), owner_arg(&args), args.iter().any(|a| a == "--muted") || std::env::var_os("LOONEYTV_MUTE").is_some());
    }
    if args.iter().any(|a| a == "--import-sessions" || a == "--check-sessions") {
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        boot::log_to(&dir);
        return session::run(&args, &dir);
    }
    #[cfg(windows)]
    if !boot::single_instance() { return Ok(()); }
    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    boot::log_to(&dir);
    boot::panic_hook(true);
    #[cfg(windows)]
    boot::contain();
    eprintln!("---- Looney TV {} ({})", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), dir.display());
    let muted = args.iter().any(|a| a == "--muted") || std::env::var_os("LOONEYTV_MUTE").is_some();
    let _ = CONF.set((muted, dir.clone(), exe.clone()));
    boot::recover(&dir, &exe_dir);
    seed(&dir, &exe_dir);

    ytplay::setup(ytdlp(), dir.join("yt"), player::screen);
    // a QA copy (its own data) can be told what to open: how playing, the queue and resuming are tried on screen
    if let (true, Ok(url)) = (std::env::var_os("LOONEYTV_DATA").is_some(), std::env::var("LOONEYTV_OPEN")) {
        slint::Timer::single_shot(Duration::from_secs(3), move || { let _ = route(WEB_PKG, &url); });
    }
    // once the app is up and quiet
    slint::Timer::single_shot(Duration::from_secs(90), || update_ytdlp(false));
    let wallpaper = Some(dir.join("wallpaper.png")).filter(|p| p.exists());
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper, sync: false, offline: false, perf: args.iter().any(|a| a == "--perf"), defer: true };
    // the rows as last on screen, read while the window is made: they are in its first picture
    let snap = { let db = cfg.db.clone(); std::thread::spawn(move || data::load_snap(&db)) };
    let db = cfg.db.clone();
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, url| route(pkg, url)))?);
    ui.tidy();
    UI.with(|u| *u.borrow_mut() = Rc::downgrade(&ui));
    // official apps "are installed": their links open in Edge; SmartTube = our YouTube; nothing else (the playback helper)
    ui.set_installed(Box::new(|pkg| pkg == yt::SMARTTUBE || data::SERVICES.iter().any(|s| s.package == pkg)));
    // before the last place comes back: its page lists where Play goes
    ui.services_first();
    #[cfg(windows)]
    service::note_unsaved();
    // the services' Continue rows, read by this PC while it rests
    #[cfg(windows)]
    { svcsync::unmute_left(&dir); let dir = dir.clone(); ui.set_sync_send(Box::new(move |r| svcsync::send(&dir, r))); }
    ui.set_pc();
    let _ = ltv_core::live::PROBER.set(zap::agent());
    ui.restore_place();
    if let Ok(Some(h)) = snap.join() { ui.home_snap(h); }
    if !args.iter().any(|a| a == "--perf") { first_picture(&ui, started); }   // it would take the place of --perf's notifier
    boot::load_home(db, move |h| ui_later(move || with_ui(|ui| { ui.home_loaded(h); eprintln!("boot: home complete at {} ms", started.elapsed().as_millis()); })));
    // the log stays small however long the app is up
    #[cfg(windows)]
    let _tidy_log = { let t = slint::Timer::default(); let dir = dir.clone(); t.start(slint::TimerMode::Repeated, Duration::from_secs(60), move || boot::keep_log_small(&dir)); t };
    qa_panic();
    Ui::start_peer(&ui);
    mouse(&ui);
    #[cfg(windows)]
    let _pad = gamepad(&ui);
    voice_setup(&ui, &exe_dir);
    #[cfg(windows)]
    overlay::start(exe_dir.join("fonts"));
    #[cfg(windows)]
    remote::start(dir.clone(), |p| ui_later(move || remote_press(p)));
    if !args.iter().any(|a| a == "--windowed") { ui.app().window().set_fullscreen(true); }
    ui.app().run()?;
    ui.paused();   // the place is saved for the next start
    quit_player();
    // dropped here, not as the process ends: Windows starts no thread then, and that panic made the app start again (2026-12-27)
    let player = DESK.with(|d| d.player.borrow_mut().take());
    drop(player);
    // a service's page is part of the app: it does not stay behind in Edge
    #[cfg(windows)]
    service::back();
    eprintln!("closed after {} s", started.elapsed().as_secs());
    Ok(())
}

/// When the first picture with rows on it was drawn, in the log.
fn first_picture(ui: &Rc<Ui>, started: Instant) {
    let w = Rc::downgrade(ui);
    let mut said = false;
    let _ = ui.app().window().set_rendering_notifier(move |state, _| {
        if said || !matches!(state, slint::RenderingState::AfterRendering) { return; }
        let Some(ui) = w.upgrade() else { return };
        if ui.home().sections.iter().all(|s| s.is_empty()) { return; }
        said = true;
        eprintln!("boot: first picture with rows at {} ms", started.elapsed().as_millis());
    });
}

/// QA: LOONEYTV_PANIC=main|worker panics there 8 s after the start, to see that the app comes through it.
fn qa_panic() {
    match std::env::var("LOONEYTV_PANIC").as_deref() {
        Ok("worker") => { std::thread::spawn(|| { std::thread::sleep(Duration::from_secs(8)); panic!("asked for on a worker"); }); }
        Ok("main") => slint::Timer::single_shot(Duration::from_secs(8), || panic!("asked for on the UI thread")),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn the_remote_waits_under_the_loader_in_front_of_the_page_too() {
        use {overlay::Mode::*, remote::Front::*};
        assert!(waits(Edge(1), Cover) && waits(Launcher, Cover), "the page in front, or not yet");
        assert!(!waits(Edge(1), Shield) && !waits(Edge(1), Off) && !waits(Player, Cover));
    }
    #[test]
    fn a_gamepad_under_the_loader_can_only_go_back() {
        let _screen = overlay::TEST_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *SERVICE.lock().unwrap() = Some(stop.clone());
        overlay::cover(overlay::Cover { service: "Netflix".into(), ..Default::default() });
        pad_keys(&["ok", "down", "hold"], None, |k| panic!("{k:?} reached the launcher behind the loader"));
        assert!(!stop.load(Relaxed));
        pad_keys(&["back"], None, |_| panic!("Back is the loader's"));
        assert!(stop.load(Relaxed) && overlay::mode() == overlay::Mode::Off);
        let mut got = vec![];
        pad_keys(&["ok"], None, |k| got.push(k));
        assert_eq!(got.len(), 1, "with the loader gone the launcher hears the pad again");
    }

    #[test]
    fn a_web_page_opened_since_keeps_the_front() {
        let then = WEB_OPENED.load(Relaxed);
        assert!(no_page_since(then));
        WEB_OPENED.fetch_add(1, Relaxed);
        assert!(!no_page_since(then), "the old service page's Closed would pull the launcher over it");
    }

    #[test]
    fn a_log_names_the_host_alone() {
        assert_eq!(log_host("https://user:pw@auth.hulu.com:8443/web/token/abc?code=secret#id_token=x"), "auth.hulu.com");
        for u in ["file:///C:/secret", "data:text/html,secret", "not a url secret"] { assert_eq!(log_host(u), "(no host)", "{u}"); }
    }
    #[test]
    fn requests_round_trip_from_the_launchers_urls() {
        let it = Item { title: "Spirited Away".into(), kind: "movie".into(), year: "2001".into(), accent: "#AABBCC".into(), ..Default::default() };
        let site = Item { title: "Filmex".into(), site_kind: "video".into(), site_search: "https://filmex.to/search?q={q}".into(), ..Default::default() };
        let (_, url, _) = data::site_sources(&it, &[site]).pop().unwrap();
        let (page, req) = split_req(&url);
        assert_eq!(page, "https://filmex.to/search?q=Spirited%20Away");
        let req = req.unwrap();
        assert_eq!((req["title"].as_str(), req["site"].as_str(), req["type"].as_str()), (Some("Spirited Away"), Some("Filmex"), Some("movie")));
        assert_eq!(split_req(&data::mark_last(&url)).1.unwrap()["last"], true);
        // Play on a paid service goes to the service, never to a site
        assert!(for_our_player(&req));
        for id in ["netflix", "max", "paramount", "hulu", "prime", "disney", "peacock", "appletv"] { assert!(!for_our_player(&launcher::svc::play_req(id, &it, Some((1, 2)), false, false)), "{id}"); }
        assert_eq!(hex("#AABBCC"), [0xAA, 0xBB, 0xCC]);
        assert_eq!(on_youtube("dQw4w9WgXcQ", 72.9, false).as_deref(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=72s"));
        assert_eq!(on_youtube("dQw4w9WgXcQ", 72.9, true), ltv_core::ytgate::watch_page("dQw4w9WgXcQ"));
        assert!(on_youtube("x&y=1", 0.0, false).is_none());
        assert!(is_youtube("https://www.youtube.com/watch?v=x") && !is_youtube("https://notyoutube.com/x"));
        let (_, lu) = launcher::pages::live::handoff(&json!({"v": 1, "at": 1, "ch": [{"c": "A"}, {"c": "B"}]}));
        assert_eq!(decode_lineup(lu.strip_prefix("looneylive://play/").unwrap()).unwrap()["ch"][1]["c"], "B");
    }
}
