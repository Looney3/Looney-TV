//! looney-tv launcher: Home from the migrated store, D-pad focus, title popup, sign-ins, deep links.
pub use ltv_core::{backfill, data, recs, rest, sources, svc, twitch, yt};
pub mod dl;
pub mod images;
mod places;
pub mod nav;
pub mod pages;
pub mod peer;
pub mod point;
pub mod signin;
mod tint;

use data::{Home, Item, Row, SERVICES};
use images::Images;
use nav::{Effect, Key, Nav, Zone, HEADER};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use sources::{Kind, Sources};
use std::{cell::{Cell, Ref, RefCell}, collections::{HashMap, HashSet}, path::PathBuf, rc::Rc, sync::{Arc, Mutex}, time::{Duration, Instant}};

slint::include_modules!();

/// Poster sizes in canvas units: 1:1 with the pixels of a 1080p display, so the GPU never rescales them.
const SMALL: (u32, u32) = (116, 174);
const BIG: (u32, u32) = (337, 505);
/// A My Sites tile's icon on the small card and on the big one (same 1:1 rule).
const ICON: (u32, u32) = (60, 60);
const BIG_ICON: (u32, u32) = (176, 176);
/// Home row cards drawn past the focused one (app.slint: `d <= 12`), and how many beyond them are fetched ahead.
const CARDS: usize = 13;
const AHEAD: usize = 10;

/// The size an item's art is asked for: (row card, focused card).
fn art(it: &Item) -> ((u32, u32), (u32, u32)) { if it.site { (ICON, BIG_ICON) } else { (small(), BIG) } }
/// A tall screen (portrait) draws row cards up to 160 units wide (title page, 4K, search; the home queue 140): there they
/// load at that size, not upscaled from 116. Set by every rebuild from the window's shape.
static TALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The PC too: its cards are 124 units wide and more, and it has the memory.
pub(crate) fn small() -> (u32, u32) { if TALL.load(std::sync::atomic::Ordering::Relaxed) || images::on_pc() { (160, 240) } else { SMALL } }

pub struct Config {
    pub db: PathBuf,
    pub cache: PathBuf,
    pub wallpaper: Option<PathBuf>,
    /// Load images inline (screenshots and tests) instead of on worker threads.
    pub sync: bool,
    /// Never touch the network (tests): only memory and disk cache.
    pub offline: bool,
    /// Show the key-to-frame latency overlay (gate G2 instrument).
    pub perf: bool,
    /// Build the window first with no rows; the caller loads the home on a thread and hands it to `Ui::home_loaded`
    /// (the box takes 5 s to read it: past Android's 5 s input limit, so a key right after boot raised "isn't responding").
    pub defer: bool,
}

/// Opens an official app: (android package, https url or "" for the app's own start screen).
pub type Launch = Box<dyn Fn(&str, &str) -> Result<(), String>>;

/// What the playback helper (helper/README.md) is told right before the launcher opens a title in an app.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arm { pub package: String, pub url: String, pub title: String, pub service: String, pub season: i64, pub episode: i64 }

pub struct Ui(Rc<Inner>);

struct Inner {
    app: App,
    home: RefCell<Home>,
    /// Settings > Sources state (persisted in the store as it changes).
    sources: RefCell<Sources>,
    sources_model: Rc<VecModel<SourceRow>>,
    /// package -> installed, asked once per visit to Settings
    installed: RefCell<HashMap<String, bool>>,
    is_installed: RefCell<Box<dyn Fn(&str) -> bool>>,
    /// Settings > Rotate screen: applies a rotation 0..3 (Android: user rotation); false = the system refused.
    rotate: RefCell<Box<dyn Fn(usize) -> bool>>,
    /// Settings.Global ints shared with our web app and SmartTube (looney_video_pos): Some(v) writes v, None reads.
    global: RefCell<Box<dyn Fn(&str, Option<i32>) -> i32>>,
    /// Arms the playback helper (Android: an explicit broadcast). The desktop does nothing.
    arm: RefCell<Box<dyn Fn(&Arm)>>,
    /// Sends a request (JSON) to the download engine in tv.looney.web; and its last status (dl.rs).
    dl_send: RefCell<Box<dyn Fn(&str)>>,
    dl: RefCell<dl::State>,
    dl_sig: RefCell<String>,
    db: PathBuf,
    nav: RefCell<Nav>,
    images: Arc<Images>,
    cards: Rc<VecModel<Card>>,
    point: point::State,
    /// the PC: a new row's art and the rest of its cards go in over the frames that follow (fill)
    fill: slint::Timer,
    asked: RefCell<HashSet<String>>,
    debounce: slint::Timer,
    sync_timer: slint::Timer,
    /// every 2 h: the services are read again (sync_later: only while in front and left alone); peer.rs swaps on the same beat
    refresh: slint::Timer,
    clock: slint::Timer,
    launch: Launch,
    sync: bool,
    error: RefCell<Option<String>>,
    /// Movies / Shows / Streaming: rows looked at (row id -> its first cards) and titles played since the launcher was last
    /// left; written to the store when it goes to the background (recs::Stats: ignored cards sink, used rows rise)
    looked: RefCell<HashMap<String, Vec<String>>>,
    played: RefCell<Vec<(String, String)>>,
    /// the home is still loading (deferred start): restore_place waits for it
    loading: Cell<bool>,
    restore_pending: Cell<bool>,
    /// the section whose random title art is the wallpaper (usize::MAX: none picked yet)
    wall_sec: Cell<usize>,
    key_at: Cell<Option<(Instant, u32)>>,
    /// When the launcher last came to the front (or started): a Play/Pause right after that is not the user's (media_key).
    front_at: Cell<Instant>,
    /// Another app is in front (paused .. resumed): no service sync then, it would load pages during a play.
    away: Cell<bool>,
    /// when hero() last ran: two runs under 150 ms apart mean a key is being held
    hero_at: Cell<Instant>,
    worst: Cell<u128>,
    /// --perf: ms the last key's own work took
    key_work: Cell<f32>,
    /// title -> backdrop found by the backfill since start (the store has it for the next start)
    found: Arc<Mutex<HashMap<String, String>>>,
    /// Browse-and-play pages and the idle states (pages.rs): take the remote first while open.
    pg: pages::Pages,
    /// Services whose app showed a sign-in screen (helper "signin"); Play tries them last. Cleared by a real play.
    signed_out: RefCell<HashSet<String>>,
    /// which service carries which season (places.rs `season`)
    seasons: RefCell<places::Known>,
    /// Ids whose sign-in we saw finish (our web app) or whose app played: Sign-ins says "Signed in" (signin.rs).
    signed_in: RefCell<HashSet<String>>,
    /// Title key -> the place picked for it last (places.rs).
    places: RefCell<HashMap<String, String>>,
    /// The PC: Play opens a signed-in service that carries the title (its full-quality stream, in Edge) before our player.
    services_first: Cell<bool>,
    /// The PC: YouTube is a page of ours (pages/youtube.rs), and a paid service always gets the whole play request (what to play,
    /// on which profile), because its page is driven to playback there (crates/desktop/src/service.rs).
    pc: Cell<bool>,
    /// The last Play: the title and every source it could go to, so a signed-out first source falls through.
    last_play: RefCell<Option<(Item, Vec<(&'static data::Service, String, bool)>)>>,
    /// The focused title's episodes, read off the UI thread while focus rested on it (pages::title::warm).
    ahead: pages::title::Ahead,
    /// Service sync (svc.rs): the request sender (Android: tv.looney.web.SYNC), what the services showed, the ids whose
    /// sign-in page was just used (synced first), and when we last asked.
    sync_send: RefCell<Box<dyn Fn(&str)>>,
    svc: RefCell<svc::State>,
    svc_force: RefCell<HashSet<String>>,
    svc_asked: Cell<Option<Instant>>,
}


/// What a source's line says about its picture. The X96's limits (data::box_quality) are not the Fire Stick's: that one is
/// Widevine L1 with a 720p screen mode, so it claims nothing.
fn quality_note(id: &str) -> String { if images::small_ram() { "Plays here".into() } else { format!("{} on this box", quality(id)) } }

fn quality(id: &str) -> &'static str { match data::box_quality(id) { q if q >= 2160 => "4K", q if q >= 720 => "HD", _ => "SD" } }

/// Sources list layout in canvas units, relative to the list top: a group label, then 68-unit rows.
const GROUP: i32 = 54;
const STEP: i32 = 68;

/// Run `f` with the app on the UI thread: inline in sync mode, queued through the event loop otherwise.
static WALL_EPOCH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn deliver(app: &slint::Weak<App>, sync: bool, f: impl FnOnce(App) + Send + 'static) {
    if sync { if let Some(a) = app.upgrade() { f(a) } } else { let _ = app.upgrade_in_event_loop(f); }
}

fn accent(hex: &str) -> slint::Color {
    let n = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0xCFE4FF);
    let (mut r, mut g, mut b) = ((n >> 16 & 255) as f32, (n >> 8 & 255) as f32, (n & 255) as f32);
    // "glowable": lift colours too dark to read as a glow on near-black
    let top = r.max(g).max(b).max(1.0);
    if top < 170.0 { let k = 170.0 / top; r *= k; g *= k; b *= k; }
    slint::Color::from_rgb_u8(r as u8, g as u8, b as u8)
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { return s.to_string(); }
    let cut: String = s.chars().take(max).collect();
    format!("{}…", cut.rsplit_once(' ').map_or(cut.as_str(), |x| x.0).trim_end_matches([',', '.', ';']))
}

fn qr(url: &str) -> Image {
    let Ok(code) = qrcode::QrCode::new(url.as_bytes()) else { return Image::default() };
    let w = code.width() as u32;
    let px: Vec<u8> = code.to_colors().iter().flat_map(|c| if *c == qrcode::Color::Dark { [8, 17, 31, 255] } else { [255; 4] }).collect();
    Image::from_rgba8(images::Buf::clone_from_slice(&px, w, w))
}

impl Ui {
    pub fn new(cfg: Config, launch: Launch) -> Result<Ui, slint::PlatformError> {
        // Sources first: it writes the sites state (new sites off, stale tombstones dropped) that data::load reads
        let t0 = Instant::now();
        let sites = std::fs::read_to_string(cfg.db.with_file_name("sites.json")).ok();
        let sources = Sources::open(&cfg.db, sites.as_deref());
        let t1 = t0.elapsed();
        let (home, error) = if cfg.defer { (Home::default(), Some("Loading your rows...".to_string())) }
            else { match data::load_rotated(&cfg.db) { Ok(h) => (h, None), Err(e) => (Home::default(), Some(format!("{e}"))) } };
        let t2 = t0.elapsed();
        let app = App::new()?;
        app.global::<Tint>().on_of(tint::of);
        eprintln!("LooneyBoot sources {t1:?} home {t2:?} app {:?}", t0.elapsed());
        let mut nav = Nav::new(home.shape(), signin::entries(&sources, &|_| true).len());
        nav.set_sources(sources.entries.len());
        let cards = Rc::new(VecModel::<Card>::default());
        app.set_cards(ModelRc::from(cards.clone()));
        app.set_scrim(Image::from_rgba8(images::scrim()));
        app.set_header_names(ModelRc::from(Rc::new(VecModel::from(HEADER.iter().map(|h| (*h).into()).collect::<Vec<slint::SharedString>>()))));
        let sources_model = Rc::new(VecModel::<SourceRow>::default());
        app.set_sources(ModelRc::from(sources_model.clone()));
        let images = Images::new(cfg.cache.clone(), cfg.db.with_file_name("sites-art"), cfg.sync, cfg.offline);
        let inner = Rc::new(Inner {
            images, nav: RefCell::new(nav), cards, point: Default::default(), fill: Default::default(), home: RefCell::new(home), launch,
            sources: RefCell::new(sources), sources_model, installed: Default::default(), is_installed: RefCell::new(Box::new(|_| true)), rotate: RefCell::new(Box::new(|_| false)), global: RefCell::new({
                let m = RefCell::new(HashMap::<String, i32>::new());   // the desktop: kept for the run
                Box::new(move |k: &str, v: Option<i32>| { if let Some(v) = v { m.borrow_mut().insert(k.into(), v); } m.borrow().get(k).copied().unwrap_or(0) })
            }),
            arm: RefCell::new(Box::new(|_| {})), dl_send: RefCell::new(Box::new(|_| {})), dl: Default::default(), dl_sig: Default::default(), db: cfg.db.clone(), error: RefCell::new(error), loading: Cell::new(cfg.defer), looked: Default::default(), played: Default::default(), restore_pending: Cell::new(false), wall_sec: Cell::new(usize::MAX), sync: cfg.sync, app,
            asked: Default::default(), debounce: Default::default(), sync_timer: Default::default(), refresh: Default::default(), clock: Default::default(), key_at: Cell::new(None), front_at: Cell::new(Instant::now()), away: Cell::new(false), hero_at: Cell::new(Instant::now()), worst: Cell::new(0), key_work: Cell::new(0.0),
            found: Default::default(), pg: Default::default(),
            signed_out: RefCell::new(load_signed_out(&cfg.db)), signed_in: RefCell::new(signin::load(&cfg.db)), places: RefCell::new(places::load(&cfg.db)), services_first: Cell::new(false), pc: Cell::new(false), last_play: Default::default(), seasons: Default::default(), ahead: Default::default(),
            sync_send: RefCell::new(Box::new(|_| {})), svc: RefCell::new(svc::State::load(&cfg.db)), svc_force: Default::default(), svc_asked: Cell::new(None),
        });
        if !cfg.sync && !cfg.offline && !cfg.defer { inner.spawn_background(); }

        let weak = Rc::downgrade(&inner);
        let done: Cell<Option<Instant>> = Cell::new(None);
        inner.app.on_key(move |k| {
            let Some(me) = weak.upgrade() else { return };
            #[cfg(target_os = "android")]   // on the PC it is just noise in a file
            eprintln!("LooneyKeys {}", k.split(':').next().unwrap_or(""));   // key-test: adb logcat -s RustStdoutStderr | grep LooneyKeys (never the letters typed)
            // a held key: repeats that queued up while the last one was still being handled or drawn arrive back to back;
            // drop those, so focus moves at most once per frame and stops the moment the key is let go (no overshoot)
            if me.app.get_key_repeat() && done.get().is_some_and(|t| t.elapsed() < Duration::from_millis(30)) { return; }
            if matches!(k.as_str(), "playpause" | "rew" | "ff" | "search" | "refresh") { me.media_key(&k); return; }
            ltv_core::ytgate::touched();
            me.key_at.set(Some((Instant::now(), BG_EPOCH.load(std::sync::atomic::Ordering::Relaxed))));
            me.press(match k.as_str() { "left" => Key::Left, "right" => Key::Right, "up" => Key::Up, "down" => Key::Down, "ok" => Key::Select, "hold" => Key::Hold,
                s if s.starts_with("char:") => match s[5..].chars().next() { Some(c) => Key::Char(c), None => return }, _ => Key::Back });
            if let Some((t, _)) = me.key_at.get() { me.key_work.set(t.elapsed().as_secs_f32() * 1000.0); }
            done.set(Some(Instant::now()));
        });
        let tick = { let app = inner.app.as_weak(); move || { if let Some(a) = app.upgrade() { let now = chrono::Local::now(); a.set_clock(now.format("%-I:%M %p").to_string().into()); a.set_date(now.format("%a, %b %-d").to_string().into()) } } };
        tick();
        inner.clock.start(slint::TimerMode::Repeated, Duration::from_secs(5), tick);

        if let Some(path) = cfg.wallpaper {
            let weak = inner.app.as_weak();
            let load = move || {
                // by content, not by name: the staged file is always called wallpaper.png, whatever was pushed
                let Some(img) = image::ImageReader::open(&path).ok().and_then(|r| r.with_guessed_format().ok()).and_then(|r| r.decode().ok()) else { return };
                let rgba = if img.width() > 1920 { img.thumbnail(1920, 1080) } else { img }.into_rgba8();
                let buf = images::Buf::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
                deliver(&weak, cfg.sync, move |a| a.set_wallpaper(Image::from_rgba8(buf)));
            };
            if cfg.sync { load() } else { std::thread::spawn(load); }
        }
        if cfg.perf {
            let weak = Rc::downgrade(&inner);
            // frame pacing: every 120 frames one line with the mean/worst gap between frames and how many missed 60 Hz (>20 ms)
            let (mut last, mut gaps, mut began): (Option<Instant>, Vec<u32>, Instant) = (None, Vec::new(), Instant::now());
            let _ = inner.app.window().set_rendering_notifier(move |state, _| {
                if matches!(state, slint::RenderingState::BeforeRendering) { began = Instant::now(); }
                let (slint::RenderingState::AfterRendering, Some(me)) = (state, weak.upgrade()) else { return };
                let now = Instant::now();
                if let Some(l) = last.replace(now) {
                    let g = now.duration_since(l).as_micros() as u32;
                    if (25_000..200_000).contains(&g) { eprintln!("perf slow frame {:.1} ms, drawing {:.1} ms, key work {:.1} ms", g as f32 / 1000.0, now.duration_since(began).as_secs_f32() * 1000.0, me.key_work.take()); }
                    // a gap over 200 ms is the screen going idle (nothing animating), not a slow frame
                    if g < 200_000 { gaps.push(g) }
                    if gaps.len() >= 120 {
                        let (n, sum, max, miss) = (gaps.len() as u32, gaps.iter().sum::<u32>(), *gaps.iter().max().unwrap_or(&0), gaps.iter().filter(|&&g| g > 20_000).count());
                        eprintln!("perf frames {n} mean {:.1} ms worst {:.1} ms over20 {miss}", sum as f32 / n as f32 / 1000.0, max as f32 / 1000.0);
                        gaps.clear();
                    }
                }
                let Some(ms) = key_to_frame_ms(me.key_at.take(), BG_EPOCH.load(std::sync::atomic::Ordering::Relaxed)) else { return };
                me.worst.set(me.worst.get().max(ms));
                eprintln!("perf key-to-frame {ms} ms");
                let (app, worst) = (me.app.as_weak(), me.worst.get());
                // a property write is not allowed while rendering, so hand it to the next loop turn
                slint::Timer::single_shot(Duration::ZERO, move || { if let Some(a) = app.upgrade() { a.set_perf(format!("key to frame {ms} ms  ·  worst {worst} ms").into()) } });
            });
        }
        inner.settings_changed();
        inner.apply(Effect::Row);
        pages::init(&inner);
        point::init(&inner);
        if let Some(n) = pages::cards::saved_rotation(&inner.db) { pages::cards::apply_rotation(&inner, n); }
        Ok(Ui(inner))
    }

    pub fn app(&self) -> &App { &self.0.app }
    pub fn press(&self, k: Key) { self.0.press(k) }
    pub fn zone(&self) -> Zone { self.0.nav.borrow().zone }
    /// (section, row, column) of the focused card.
    pub fn at(&self) -> (usize, usize, usize) { let n = self.0.nav.borrow(); (n.section, n.row, n.col()) }
    pub fn home(&self) -> Ref<'_, Home> { self.0.home.borrow() }
    pub fn focused(&self) -> Option<Ref<'_, Item>> { self.0.item() }
    /// Row ids of every section (tests).
    pub fn row_ids(&self) -> Vec<Vec<String>> { self.0.home.borrow().sections.iter().map(|v| v.iter().map(|r| r.id.clone()).collect()).collect() }
    pub fn sources(&self) -> Ref<'_, Sources> { self.0.sources.borrow() }
    /// How the platform tells whether an app is installed (Android: PackageManager). The desktop says yes to all.
    pub fn set_installed(&self, f: Box<dyn Fn(&str) -> bool>) { *self.0.is_installed.borrow_mut() = f; self.0.installed.borrow_mut().clear(); }
    pub fn set_arm(&self, f: Box<dyn Fn(&Arm)>) { *self.0.arm.borrow_mut() = f; }
    /// How the system turns the display (Android 8+: Settings.System user rotation; true = done). The saved rotation is
    /// applied again now, so a reset of the system setting never undoes the choice; never changed here = left alone.
    /// How Settings.Global ints are read and written (Android: Settings.Global, WRITE_SECURE_SETTINGS).
    pub fn set_global(&self, f: Box<dyn Fn(&str, Option<i32>) -> i32>) { *self.0.global.borrow_mut() = f; }
    pub fn set_rotate(&self, f: Box<dyn Fn(usize) -> bool>) {
        *self.0.rotate.borrow_mut() = f;
        if let Some(n) = pages::cards::saved_rotation(&self.0.db) { pages::cards::apply_rotation(&self.0, n); }
    }
    /// The sender of download requests; asks once for the current status so the Downloads row is there after a restart.
    pub fn set_dl_send(&self, f: Box<dyn Fn(&str)>) { f(r#"{"cmd":"get"}"#); *self.0.dl_send.borrow_mut() = f; }
    /// The sender of service-sync requests (svc::jobs JSON, or {"stop":true}); a first sync is asked for at once.
    pub fn set_sync_send(&self, f: Box<dyn Fn(&str)>) {
        *self.0.sync_send.borrow_mut() = f;
        self.0.sync_later();
        let w = Rc::downgrade(&self.0);
        self.0.refresh.start(slint::TimerMode::Repeated, Duration::from_secs(2 * 3600), move || if let Some(me) = w.upgrade() { me.sync_later() });
    }
    /// The launcher went to the background: the next rows are built now (new titles on the rotating rows, no visible
    /// loading when it comes back).
    pub fn paused(&self) { self.0.away.set(true); self.0.save_snap(); pages::place::save(&self.0); pages::idle::stop_clocks(&self.0); pages::idle::prepare_rows(&self.0) }
    /// The picture folder back under its limit, on a thread (the PC, at its start; the TV does it in `paused`).
    /// The PC app ("so I can watch high res", 2026-12-23): your paid services before our player when they carry the title.
    pub fn services_first(&self) { self.0.services_first.set(true) }
    pub fn set_pc(&self) { images::set_pc(); { let i = self.0.images.clone(); std::thread::spawn(move || i.remake_wide()); } self.0.pc.set(true); self.0.hold_focus(|_| {}); self.0.settings_changed(); self.0.rebuild(); pages::prepare(&self.0); pages::youtube::keep_fresh(&self.0); }
    /// The PC app: swap with the box and the stick (peer.rs; peer.json beside the store), the way they swap with each other.
    pub fn start_peer(ui: &Rc<Ui>) { UI.with(|u| *u.borrow_mut() = Rc::downgrade(ui)); peer::start(&ui.0, None) }
    pub fn tidy(&self) { let i = self.0.images.clone(); std::thread::spawn(move || i.tidy()); }
    /// A cold start soon after the launcher went to the background (killed for memory meanwhile): back where it was.
    pub fn restore_place(&self) { if self.0.loading.get() { self.0.restore_pending.set(true) } else { pages::place::restore(&self.0) } }

    /// The deferred start's home arrived: the rows fill in where the window already is, then the place from last time comes back.
    pub fn home_loaded(&self, home: Result<Home, String>) {
        let me = &self.0;
        let shown = me.home.borrow().sections.iter().any(|s| !s.is_empty()); // the snapshot is up (home_snap)
        me.loading.set(false);
        match home {
            Ok(h) => { *me.error.borrow_mut() = None; me.hold_focus(|cur| *cur = h); }
            Err(e) => { *me.error.borrow_mut() = Some(e); }
        }
        me.settings_changed();
        // a page opened over the snapshot's rows stays; the home behind it is rebuilt when it closes
        if shown && me.pg.page.get() != pages::Page::None { me.pg.dirty.set(true) } else if shown { me.rebuild() } else { me.apply(Effect::Row) }
        me.save_snap();
        pages::prepare(me);
        if !me.sync { me.spawn_background(); }
        (me.sync_send.borrow())(r#"{"marks":1}"#);   // what was pressed in the player while the launcher was gone (helper_event "mark")
        if me.restore_pending.replace(false) { pages::place::restore(me) }
    }
    /// The last session's rows, up at once while the real ones are still being built (`loading` stays on until they land).
    pub fn home_snap(&self, home: Home) {
        let me = &self.0;
        if !me.loading.get() { return; }
        *me.error.borrow_mut() = None;
        me.hold_focus(|cur| *cur = home);
        me.apply(Effect::Row);
        if me.restore_pending.replace(false) { pages::place::restore(me) }
    }
    /// Back in front: the rows built meanwhile go in, and services due a sync are read in the background.
    /// Apps may have been added or removed while we were away: which ones are installed is asked again.
    pub fn resumed(&self) { self.hush(); self.0.away.set(false); self.0.front_at.set(Instant::now()); self.0.installed.borrow_mut().clear(); pages::idle::take_rows(&self.0); self.0.sync_later(); }
    /// Tells the screensaver what to show: "url\tTITLE" lines, movies and anime, least recently shown first; the
    /// focused title.
    pub fn set_art_send(&self, f: Box<dyn Fn(&str, &str)>) { *self.0.pg.idle.send.borrow_mut() = Some(f); }
    /// What was only true while something was opening goes: the viewer is back.
    fn hush(&self) {
        let t = self.0.app.get_toast();
        if t.starts_with("Opening ") || t.contains(" didn't start it. Trying ") { self.0.app.set_toast("".into()); }
    }
    /// A `tv.looney.helper.EVENT` JSON: progress feeds Continue Watching (store + the row on screen), gaveup says so.
    pub fn helper_event(&self, json: &str) { self.0.helper_event(json) }
    /// The player's [My List, Like, Not for me] for a title, and one of them pressed there ("mylist" | "like" | "dislike").
    pub fn marks(&self, title: &str) -> [bool; 3] { pages::title::marks(&self.0, title) }
    pub fn mark(&self, title: &str, what: &str, on: bool) { pages::title::mark(&self.0, title, what, on) }
    /// What the 30 s idle timer does. True when the UI stepped aside (it only does with art to show behind it).
    pub fn idle_peek(&self) -> bool { pages::idle::peek(&self.0) }
    /// What the 15 min clock does ("sleeping": movies and anime mixed).
    pub fn idle_sleep(&self) { pages::idle::set_level(&self.0, 2) }
    /// The idle level (0 awake, 1 peek, 2 clock, 3 asleep).
    pub fn idle_level(&self) -> u8 { self.0.pg.idle.level.get() }
    /// The focused title's sources in Play order (packages).
    /// Where `it` plays, in Play order: (service, address, rent or buy). For the audit (tests/play_audit.rs).
    pub fn sources_of(&self, it: &Item) -> Vec<(&'static data::Service, String, bool)> { self.0.sources_for(it) }
    pub fn signed_out(&self, id: &str) -> bool { self.0.signed_out.borrow().contains(id) }
    pub fn picks(&self) -> Vec<String> { self.0.picks().into_iter().map(|p| p.0.package.to_string()).collect() }
}

impl Inner {
    fn save_snap(&self) {
        if self.sync || self.loading.get() { return; }
        let (db, s) = (self.db.clone(), self.home.borrow().sections.clone());
        std::thread::spawn(move || data::save_snap(&db, &s));
    }
    fn row(&self) -> Option<Ref<'_, Row>> {
        let (s, r) = { let n = self.nav.borrow(); (n.section, n.row) };
        Ref::filter_map(self.home.borrow(), |h| h.sections[s].get(r)).ok()
    }
    fn item(&self) -> Option<Ref<'_, Item>> { let c = self.nav.borrow().col(); Ref::filter_map(self.row()?, |r| r.items.get(c)).ok() }

    /// The background workers that start from the home's titles: art lookups, summaries, IMDb facts, the playability probe.
    fn spawn_background(self: &Rc<Self>) {
            // titles without alternative art, Continue Watching and the first rows first
        let home = self.home.borrow();
        let mut want: Vec<_> = (0..home.sections.len()).flat_map(|i| home.sections[i].iter().enumerate().map(move |(r, row)| (r, i, row)))
            .collect::<Vec<_>>();
        want.sort_by_key(|(r, i, _)| (*r, *i));
        // then every other title, for more art each (the rest shuffle's variety); each is asked once (backfill.rs)
        let items: Vec<&Item> = want.into_iter().flat_map(|(_, _, row)| row.items.iter()).filter(|it| !it.site).collect();
        let want = items.iter().filter(|it| it.backdrop.is_empty()).chain(items.iter().filter(|it| !it.backdrop.is_empty()))
            .map(|it| backfill::Want { title: it.title.clone(), anime: it.anime, year: it.year.clone(), kind: it.kind.clone() }).collect();
        // titles the catalog has no summary for get one looked up (next start shows it; backfill.rs)
        let bare = items.iter().filter(|it| it.summary.trim().is_empty())
            .map(|it| backfill::Want { title: it.title.clone(), anime: it.anime, year: it.year.clone(), kind: it.kind.clone() }).collect();
        backfill::spawn_summaries(self.db.clone(), bare);
        // (the services' recommended rows: also what only has the service's own picture)
        let bare = items.iter().copied().filter(|it| it.poster.is_empty()).chain(&home.bare)
            .map(|it| backfill::Want { title: it.title.clone(), anime: it.anime, year: it.year.clone(), kind: it.kind.clone() }).collect();
        backfill::spawn_posters(self.db.clone(), bare, images::allowed);
        // IMDb scores, clean genres and similar titles for the Movies / Shows recommender (enrich.rs; your own titles first)
        ltv_core::enrich::spawn(self.db.clone(), home.catalog.iter().filter(|i| !i.anime && !i.site)
            .map(|i| ltv_core::enrich::Want { title: i.title.clone(), year: i.year.clone(), kind: i.kind.clone() }).collect());
        // does our player have a stream for each movie / show? (hidden from the rows when not; playable.rs) Rows first.
        // what the Movies and Shows tabs show first goes first: the first screen (8 cards) of each row, rows alternating between the
        // two tabs; then the rest of those rows, then the other tabs
        let mut seen: Vec<&Item> = Vec::new();
        let rows = |sec: usize| { let mut r: Vec<&data::Row> = home.sections[sec].iter().collect(); r.sort_by_key(|r| !recs::PINNED.contains(&r.id.as_str())); r };
        let (movies, shows) = (rows(2), rows(1));
        for (lo, hi) in [(0usize, 8usize), (8, usize::MAX)] {
            for n in 0..movies.len().max(shows.len()) {
                for r in [movies.get(n), shows.get(n)].into_iter().flatten() { seen.extend(r.items.iter().skip(lo).take(hi - lo)); }
            }
        }
        for sec in [3usize, 0] { for r in rows(sec) { seen.extend(r.items.iter()); } }
        ltv_core::playable::spawn(self.db.clone(), seen.into_iter().filter(|i| !i.anime && !i.site)
            // (a title that plays on a service you are signed in to is shown and starts there whatever the answer is)
            .filter(|i| !(self.services_first.get() && i.links.iter().any(|l| !l.search && !l.paid && data::service_for(&l.url).is_some_and(|s| self.signed_in.borrow().contains(s.id)))))
            .map(|i| ltv_core::playable::Want { title: i.title.clone(), year: i.year.clone(), kind: i.kind.clone() }).collect());
        // the PC: what each paid app carries now ("Movies on Netflix"); new lists go into the next rows (pages/idle.rs)
        if images::on_pc() {
            let (db, fresh) = (self.db.clone(), self.pg.idle.fresh.clone());
            std::thread::spawn(move || {
                if ltv_core::apps::refresh(&db, std::time::Duration::from_secs(2)) == 0 { return }
                if let Ok(h) = data::load_rotated(&db) { *fresh.lock().unwrap_or_else(|e| e.into_inner()) = Some(h) }
            });
        }
        let found = self.found.clone();
        drop(home);
        backfill::spawn(self.db.clone(), want, images::allowed, move |t, u| { found.lock().unwrap().insert(t, u); });
    }

    /// Rows change under the focus (a title moves to the front of Continue Watching, a row appears or goes): keep
    /// focus on the same title in the same row, wherever they went. The caller repaints (or marks the home dirty).
    pub(crate) fn hold_focus(&self, change: impl FnOnce(&mut Home)) {
        let col = self.nav.borrow().col();
        let at = { let key = self.item().map(|i| store::norm(&i.title)); self.row().map(|r| r.id.clone()).zip(key) };
        change(&mut self.home.borrow_mut());
        // the PC plays the services themselves: the rows of those you are signed in to come before the signed-out ones
        if self.pc.get() { for (n, rows) in self.home.borrow_mut().sections.iter_mut().enumerate() {
            if n == data::STREAMING { places::out_last(rows, &|id| self.row_state(id) == 2) } else { ready_first(rows, &|id| self.row_state(id) == 2) }
        } }
        let home = self.home.borrow();
        let mut n = self.nav.borrow_mut();
        n.set_shape(home.shape());
        let rows = home.sections.get(n.section).map_or(&[][..], |v| &v[..]);
        if let Some((r, (_, key))) = at.as_ref().and_then(|a| rows.iter().position(|r| r.id == a.0).map(|r| (r, a))) {
            let c = rows[r].items.iter().position(|i| store::norm(&i.title) == *key).unwrap_or(col);
            n.put(r, c);
        }
    }

    /// Where the focused title can play, best first (Play takes [0]; the popup's "Watch on" shows the rest).
    fn picks(&self) -> Vec<(&'static data::Service, String, bool)> {
        let src = self.sources.borrow();
        drop(src);
        self.item().map(|i| self.sources_for(&i)).unwrap_or_default()
    }

    /// Where `it` can play, best first. A source you are signed in to beats one that asked you to sign in (stable sort:
    /// the catalog order stays otherwise). Every Play path ranks through here.
    pub(crate) fn sources_for(&self, it: &Item) -> Vec<(&'static data::Service, String, bool)> { self.sources_at(it, self.want(it).as_deref()) }

    /// `sources_for` with the place that goes first (places.rs `want`).
    pub(crate) fn sources_at(&self, it: &Item, want: Option<&str>) -> Vec<(&'static data::Service, String, bool)> {
        // an alt-row YouTube documentary: SmartTube only (open() hands its link over), never a site search
        if it.route == "youtube" { return it.link.iter().filter_map(|u| Some((data::service_for(u)?, u.clone(), false))).collect(); }
        let src = self.sources.borrow();
        let (signed_in, signed_out) = (self.signed_in.borrow(), self.signed_out.borrow());
        let mut v = it.choices(&|id| src.service_on(id));
        // Play never sends you to the Play Store: an app that isn't on the box is not a source, unless you are signed in
        // to the service (Service sync saw the session): then its website plays in our web app (open() routes it)
        v.retain(|p| self.pc.get() && p.0.subscription() || data::playable_app(p.0.package) && self.installed(p.0.package) || signed_in.contains(p.0.id));
        // (a season that service does not have, free ones too: Tubi has the first of Criminal Minds' nineteen; its own Continue Watching card proves it has that one)
        let (on, ours) = self.season(it);
        if let Some(on) = on {
            let has = |p: &places::Pick| p.2 || on.iter().any(|x| x == p.0.id) || it.reason.strip_prefix("svc:") == Some(p.0.id);
            // never down to nothing: with our player out of it too, a doubtful place is better than none
            if ours && !src.sites_on().is_empty() || v.iter().any(|p| !p.2 && has(p)) { v.retain(has); }
        }
        let lapsed = signin::plans_ended(&self.db);
        v.sort_by_key(|p| signed_out.contains(p.0.id) || lapsed.contains(p.0.id));
        // Reliability order (2026-12-10, "make movies and shows just work like anime"): anime always played because it went to our own
        // player first (a title -> stream resolve in 2-5 s, no page, no profile picker). Movies and shows went to the signed-in service's
        // website first: a scripted profile / search / play click-through of 20-110 s that failed often. Now every kind starts in our
        // player, then the services you are signed in to (their app, else their website), then the other apps. "Watch on <service>"
        // still plays that service alone.
        let (mine, other): (Vec<_>, Vec<_>) = v.into_iter().partition(|p| signed_in.contains(p.0.id) && !signed_out.contains(p.0.id) && !lapsed.contains(p.0.id));
        // a signed-in service's in-app search is only a guess (the catalog knows no offer there): after the sure ones.
        // Searching a service that lacks the title cost ~60 s before the next source (Event Horizon on Hulu, 2026-12-06)
        let searches: HashSet<&str> = it.links.iter().filter(|l| l.search).map(|l| l.url.as_str()).collect();
        let (sure, guesses): (Vec<_>, Vec<_>) = mine.into_iter().partition(|p| !searches.contains(p.1.as_str()));
        let mut sites = src.sites_on();
        sites.sort_by_key(|s| !s.login);
        // ponytail: anime keeps its 8 sites (each resolves through a different engine). The movie / show sites all end in the same
        // resolver, which ignores which site was picked, and when it finds nothing our player gives up at once (WebActivity.nativeDone):
        // one is all there is to try before the services.
        // a title the playability probe found on no site: straight to the services that carry it (no 9 s detour), if there is one
        // (the PC: left half-way in our player is proof enough that it plays there)
        let left_here = self.pc.get() && it.pos > 0.0 && !it.reason.starts_with("svc:");
        let dead = !left_here && !it.anime && !it.site && !(sure.is_empty() && guesses.is_empty() && other.is_empty())
            && (!ours || ltv_core::playable::is_missing(&self.db, &store::norm(&it.title)));
        let mut out: Vec<_> = if dead { Vec::new() } else { data::site_sources(it, &sites).into_iter().take(if it.anime { 8 } else { 1 }).collect() };
        // except where the title IS a service's: its own Continue Watching card (the progress lives there) and the Streaming section
        // ("only the paid apps"): there Play opens that service first, as before
        if it.reason.starts_with("svc:") || self.nav.borrow().section == data::STREAMING || self.services_first.get() { out.splice(0..0, sure); } else { out.extend(sure); }
        out.extend(guesses);
        out.extend(other);
        // a shop page is never what Play means: after everything that is included
        out.sort_by_key(|p| p.2);
        places::lead(&mut out, want, &|id| signed_out.contains(id) || lapsed.contains(id));
        if self.pc.get() { places::few_guesses(&mut out, &|u| searches.contains(u)); }
        // the last one that will really be tried (fall_through) shows the error card
        if let Some(l) = out.iter().rposition(|p| !p.2 && !signed_out.contains(p.0.id) && !lapsed.contains(p.0.id)).map(|i| &mut out[i]) { l.1 = data::mark_last(&l.1); }
        out
    }

    /// Play `it` on `picks[i]`: arm the helper (titles only), remember the rest of the list for the sign-in
    /// fall-through, open the app.
    pub(crate) fn start(&self, it: &Item, picks: &[(&'static data::Service, String, bool)], i: usize, se: Option<(i64, i64)>) {
        let Some((s, url, _)) = picks.get(i) else { return };
        if !it.site {
            let (season, episode) = se.or(it.se).unwrap_or((0, 0));
            (self.arm.borrow())(&Arm { package: s.package.into(), url: url.clone(), title: it.title.clone(), service: s.name.into(), season, episode });
            *self.last_play.borrow_mut() = Some((Item { se: Some((season, episode)).filter(|x| x.1 > 0), ..it.clone() }, picks[i..].to_vec()));
            if !it.anime { self.played.borrow_mut().push((self.row().map(|r| r.id.clone()).unwrap_or_default(), it.title.clone())); }
        }
        let last = self.next_source(picks, i).is_none();
        let svc_title = !it.site && svc::spec(s.id).is_some();
        // its own app first, when it is on the box and plays: a launch that finds it gone (uninstalled since we last looked)
        // falls to the web path below WITH the play request. A bare page would sit on the service's home: no loader, no
        // watchdog, no next source (2026-12-06: Hulu's app removed, the cached "installed" kept sending Play there)
        if svc_title && !self.pc.get() && data::playable_app(s.package) && self.installed(s.package) && !(svc::WEB_FIRST.contains(&s.id) && self.signed_in.borrow().contains(s.id)) {
            match (self.launch)(s.package, url) {
                Ok(()) => return pages::cards::opened(&self.db, s.id),
                Err(e) if e.contains("not installed") => { self.installed.borrow_mut().insert(s.package.into(), false); }
                Err(e) => return self.app.set_toast(format!("{}: {e}", s.name).into()),
            }
        }
        // a signed-in service plays in our web app when its own app is missing, bounces to a store, or stops at the info page
        if svc_title {
            let (season, episode) = se.or(it.se).unwrap_or((0, 0));
            let se = Some((season, episode)).filter(|x| x.1 > 0);
            // the player page learned on an earlier play of this title / episode: straight there (the page falls back to the
            // search when it has gone stale)
            // (a show without an episode: its own page knows where it was left, a remembered address is always the same episode)
            let cached = if se.is_some() || it.kind == "movie" { svc::url_get(&self.db, &svc::url_key(s.id, &it.title, &it.year, se)) } else { None };
            let mut req = svc::play_req(s.id, it, se, last, cached.is_some());
            // its name, where we have the list: a second check on a service whose entries say no number
            if let Some(x) = se.and_then(|se| data::episodes(&self.db, it).into_iter().find(|x| (x.s, x.e) == se)) { req["name"] = x.name.into(); }
            return self.open_web_page(s, cached.as_deref().unwrap_or(url), Some(req));
        }
        // our player's My List / Like / Not for me start as they are here ("t": applied once, an Up Next keeps what was pressed since)
        let on = pages::title::marks(self, &it.title);
        self.open(s, &data::with_req(url, &format!("\"marks\":{{\"t\":{},\"on\":{}}}", ltv_core::now(), serde_json::json!(on))));
    }

    /// The helper saw `pkg` ask for a sign-in (`signed` false) or play (true): remember it, and after a sign-in
    /// screen play the same title on the next source that is not known to be signed out. True when it moved on.
    fn sign_state(self: &Rc<Self>, pkg: &str, signed: bool) -> bool {
        if pkg == data::WEB_PKG { return !signed && self.fall_through("That site"); }
        let Some(svc) = SERVICES.iter().find(|s| s.package == pkg) else { return false };
        self.mark_signed(svc.id, signed);
        if signed { return false; }
        self.fall_through(svc.name)
    }

    /// `id` is signed in (an app played, our web app saw a sign-in finish) or out (an app showed its sign-in screen).
    /// True when this ended a session we had.
    fn mark_signed(self: &Rc<Self>, id: &str, signed: bool) -> bool {
        if signed { signin::set_note(&self.db, id, None); }   // it is in: whatever was wrong is over
        let changed = if signed { self.signed_out.borrow_mut().remove(id) } else { self.signed_out.borrow_mut().insert(id.to_string()) };
        if changed {
            save_signed_out(&self.db, &self.signed_out.borrow());
            // its recommended rows come and go with it
            self.hold_focus(|home| ltv_core::svcrows::put(home, &self.svc.borrow(), &self.signed_out.borrow()));
            if self.pg.page.get() != pages::Page::None { self.pg.dirty.set(true); } else if self.nav.borrow().zone == Zone::Rows { self.rebuild(); }
        }
        let changed = if signed { self.signed_in.borrow_mut().insert(id.to_string()) } else { self.signed_in.borrow_mut().remove(id) };
        if changed { self.hold_focus(|_| {}); signin::save(&self.db, &self.signed_in.borrow()); if self.app.get_settings_open() { self.settings_changed(); } }
        changed && !signed
    }

    /// Said once: the next time `id` is already recorded as signed out.
    fn say_signed_out(&self, id: &str) {
        let name = data::service(id).map_or(id, |s| s.name);
        self.app.set_toast(format!("{name} signed you out. Sign in again in Settings, Sign-ins").into());
    }

    /// The source after `i` that may start by itself: not one known to be signed out, never a page that sells the title.
    fn next_source(&self, picks: &[(&'static data::Service, String, bool)], i: usize) -> Option<usize> {
        (i + 1..picks.len()).find(|&n| !picks[n].2 && !self.signed_out.borrow().contains(picks[n].0.id) && !signin::plans_ended(&self.db).contains(picks[n].0.id))
    }

    /// The source playing now (last_play's first) could not: play the same title on the next one that is not known to
    /// be signed out. `who` names the one that failed, for the toast.
    fn fall_through(self: &Rc<Self>, who: &str) -> bool {
        let Some((it, picks)) = self.last_play.borrow().clone() else { return false };
        match self.next_source(&picks, 0) {
            Some(i) => {
                self.start(&it, &picks, i, None);
                self.app.set_toast(format!("{who} didn't start it. Trying {} instead", picks[i].0.name).into());
                true
            }
            None => { *self.last_play.borrow_mut() = None; self.app.set_toast(format!("{who} couldn't play it, and no other source has this title").into()); false }
        }
    }

    /// Signs in on its own app's screen. On the PC there are no apps: every service signs in on its page.
    fn signs_in_app(&self, pkg: &str) -> bool { (!self.pc.get() || pkg == yt::SMARTTUBE) && self.installed(pkg) }

    fn installed(&self, pkg: &str) -> bool {
        if let Some(b) = self.installed.borrow().get(pkg) { return *b; }
        let b = (self.is_installed.borrow())(pkg);
        self.installed.borrow_mut().insert(pkg.into(), b);
        b
    }

    /// Something in Sources changed: My Sites row, the Sign-ins list and the Sources list follow.
    fn settings_changed(&self) {
        let src = self.sources.borrow();
        {
            let mut home = self.home.borrow_mut();
            let mut sites = src.sites_on();
            data::site_art(&mut sites, &self.db.with_file_name("sites-art"));
            data::set_sites(&mut home, sites);
            let mut n = self.nav.borrow_mut();
            n.set_shape(home.shape());
            n.set_sources(src.entries.len());
        }
        let signins = signin::entries(&src, &|p| self.signs_in_app(p));
        self.nav.borrow_mut().set_signins(signins.len());
        let (mut y, mut last, mut rows) = (GROUP, "", vec![]);
        for e in &signins {
            let st = signin::state(e, &self.signed_in.borrow(), &self.signed_out.borrow());
            let (mut status, title, mut lines, button) = signin::words(e, st, self.pc.get());
            // the PC: why it did not get in by itself the last time
            if let Some(why) = signin::note(&self.db, &e.id).filter(|_| self.pc.get()) { let w = why.words(&e.name); status = w.0; lines.push(format!("> {}", w.1)); }
            let list = |p: &str| ModelRc::from(Rc::new(VecModel::from(lines.iter().filter_map(|l| l.strip_prefix(p)).map(slint::SharedString::from).collect::<Vec<_>>())));
            let steps: Vec<slint::SharedString> = lines.iter().filter(|l| !l.starts_with("~ ") && !l.starts_with("> ")).map(|l| l.as_str().into()).collect();
            if e.group != last && !last.is_empty() { y += 24 + GROUP; }
            rows.push(SignIn { name: e.name.as_str().into(), status: status.into(), state: st as i32, label: if e.group != last { e.group.into() } else { "".into() },
                y, title: title.into(), steps: ModelRc::from(Rc::new(VecModel::from(steps))), intro: list("~ "), notes: list("> "),
                button: button.into(), page: e.code_page.trim_start_matches("https://").trim_start_matches("www.").into() });
            last = e.group;
            y += STEP;
        }
        self.app.set_signins_bottom(y);
        self.app.set_signins(ModelRc::from(Rc::new(VecModel::from(rows))));
        let mut y = GROUP;
        let mut rows = vec![];
        let mut last = "";
        for e in &src.entries {
            let (group, detail, action) = match &e.kind {
                Kind::Service(s) => ("Free services", if self.installed(s.package) { "App installed".into() } else { "Plays on its website in our player".to_string() },
                    if self.installed(s.package) { "Open app" } else { "Open website" }),
                Kind::Site(i) => ("Your sites", i.summary.clone(), "Remove"),
            };
            if group != last && !last.is_empty() { y += 24 + GROUP; }
            rows.push(SourceRow { name: e.name().into(), detail: detail.into(), signed: matches!(&e.kind, Kind::Site(i) if i.login), on: e.on, action: action.into(),
                                  label: if group != last { group.into() } else { "".into() }, y });
            last = group;
            y += STEP;
        }
        let sites = src.entries.iter().any(|e| matches!(e.kind, Kind::Site(_)));
        self.app.set_sites_hint_y(if sites { -1 } else { y + 24 + GROUP });
        self.app.set_sources_bottom(y + if sites { 0 } else { 24 + GROUP + STEP });
        self.app.set_source_count(format!("{} of {} on", src.count_on(), src.entries.len()).into());
        self.sources_model.set_vec(rows);
    }

    fn helper_event(self: &Rc<Self>, json: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return };
        let text = |k: &str| v[k].as_str().unwrap_or_default().chars().take(200).collect::<String>();
        let num = |k: &str| v[k].as_f64().unwrap_or(-1.0);
        let mut title = data::clean_title(&text("title")).unwrap_or_default();
        // the PC's "gaveup" reports name no title: it is the one asked for last
        if title.is_empty() && v["kind"] == "gaveup" && text("package") == data::WEB_PKG {
            title = self.last_play.borrow().as_ref().map(|p| p.0.title.clone()).unwrap_or_default();
        }
        match v["kind"].as_str() {
            Some("signin") => { self.sign_state(&text("package"), false); }
            // our web app saw a sign-in page finish (password asked, then gone) for a Sign-ins entry
            Some("signed") if text("package") == data::WEB_PKG => {
                let id = text("service");
                if signin::entries(&self.sources.borrow(), &|_| true).iter().any(|e| e.id == id) { self.mark_signed(&id, true); }
            }
            Some("dl") => self.dl_event(json),
            // tv.looney.web saw a service title play at this address (or find it stale: empty): remember it for the next Play
            Some("svcurl") if text("package") == data::WEB_PKG => {
                let id = v["svc"].as_str().unwrap_or_default();
                let se = Some((v["season"].as_i64().unwrap_or(0), v["episode"].as_i64().unwrap_or(0))).filter(|x| x.1 > 0);
                eprintln!("svc url: {id} {} {se:?} {}", text("title"), if v["url"].as_str().unwrap_or_default().is_empty() { "forgotten" } else { "learned" });
                svc::url_put(&self.db, &svc::url_key(id, &text("title"), &text("year"), se), v["url"].as_str().unwrap_or_default());
            }
            // a one-off message on screen from adb (e.g. "Wi-Fi connected"): {"kind":"notice","text":..,"secs":4}
            Some("notice") => {
                self.app.set_toast_time((v["secs"].as_i64().unwrap_or(3).clamp(1, 15) * 1000) as i64);
                self.app.set_toast(text("text").into());
            }
            // a service's sync result (tv.looney.web SyncService): Continue Watching and the session state
            Some("svc") if text("package") == data::WEB_PKG => self.svc_event(&v),
            // the viewer left a service's sign-in page: read that service again next time home is in front
            Some("signin-left") if text("package") == data::WEB_PKG => { self.svc_force.borrow_mut().insert(text("service")); }
            // QA / adb (root, or our signature): open a title's detail page by its title. Navigates only, never plays.
            Some("open") if !text("title").is_empty() => {
                let key = store::norm(&text("title"));
                let it = self.home.borrow().sections.iter().flatten().flat_map(|r| r.items.iter()).find(|i| store::norm(&i.title) == key).cloned();
                if let Some(it) = it {
                    // as focusing its card would: the playable check (title + newest seasons) runs before the page is opened
                    let (images, db, ahead, w) = (self.images.clone(), self.db.clone(), self.ahead.clone(), it.clone());
                    std::thread::spawn(move || pages::title::warm(&images, &db, &ahead, &w));
                    pages::title::open(self, it, pages::Page::None, false);
                }
            }
            // QA / adb root: the Search page with this query typed in
            Some("search") if !text("q").is_empty() => { pages::search::open(self); self.pg.search.borrow_mut().query = text("q"); pages::search::update(self); }
            // QA / adb root: what OK on the YouTube tab does
            Some("youtube") if self.pc.get() => pages::youtube::open(self),
            Some("youtube") => self.smarttube(""),
            // the player's sleep timer ended (its menu): it has closed; the screen goes dark until a key
            Some("sleep") if text("package") == data::WEB_PKG => pages::idle::set_level(self, 3),
            // My List / Like / Not for me pressed in our player. It keeps its last ones and sends them again when the launcher
            // starts (home_loaded), so each is taken once, by its time; before the home is here they wait for that.
            Some("mark") if text("package") == data::WEB_PKG && !self.loading.get() => {
                let (f, ts) = (self.db.with_file_name("marks-ts"), v["ts"].as_i64().unwrap_or(0));
                if ts <= std::fs::read_to_string(&f).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0) { return; }
                if let Err(e) = std::fs::write(&f, ts.to_string()) { eprintln!("marks-ts: {e}"); }
                pages::title::mark(self, &title, &text("what"), v["on"] == true);
            }
            // our player moved to another live channel (Up/Down there): the Live deck follows
            Some("live") if text("package") == data::WEB_PKG => pages::live::tuned(self, &text("id")),
            // the screensaver showed this art: one history for both (rest.rs)
            Some("rest_shown") => pages::idle::shown_elsewhere(self, v["url"].as_str().unwrap_or_default()),
            // OK on the screensaver: it brought us to the front; play the title it showed
            Some("rest_play") => pages::idle::play_elsewhere(self, v["url"].as_str().unwrap_or_default(), &text("title").to_uppercase()),
            Some("gaveup") if text("package") == data::WEB_PKG => {
                // a service's page showed its sign-in (svc.js: "signed out of <id>"): remember it, so the next Play skips it
                let why = text("why");
                let ended = why.strip_prefix("signed out of ").filter(|id| self.mark_signed(id, false));
                let site = Some(text("service")).filter(|s| !s.is_empty()).unwrap_or_else(|| "That site".into());
                // our player found no stream: the probe's "yes" for this title was stale (a provider answered once); ask again now
                if text("why") == "no stream" {
                    if let Some((it, _)) = self.last_play.borrow().as_ref().filter(|(it, _)| !it.anime && !it.site && store::norm(&it.title) == store::norm(&title)) {
                        let (db, w) = (self.db.clone(), ltv_core::playable::Want { title: it.title.clone(), year: it.year.clone(), kind: it.kind.clone() });
                        std::thread::spawn(move || ltv_core::playable::recheck(&db, &w));
                    }
                }
                if ended.is_none() { self.forget_place(&title); }
                self.fall_through(&site);
                if let Some(id) = ended { self.say_signed_out(id); }
            }
            Some("signed-out") if text("package") == data::WEB_PKG => { let id = text("service"); if self.mark_signed(&id, false) { self.say_signed_out(&id); } }
            Some("gaveup") => {
                let why = text("why");
                let svc = Some(text("service")).filter(|s| !s.is_empty()).unwrap_or_else(|| "The app".into());
                self.app.set_toast(format!("{svc} did not start playing{}. Press Play again or pick another service.",
                    if why.is_empty() { String::new() } else { format!(" ({why})") }).into());
            }
            // YouTube plays in SmartTube now; a YouTube play reported by our player never lands in the movie rows
            Some("progress" | "stopped") if text("service") == "YouTube" || !text("yt").is_empty() => {}
            Some("progress" | "stopped") if !title.is_empty() && num("pos") >= 0.0 => {
                self.sign_state(&text("package"), true);
                let (pos, dur) = (num("pos"), num("dur").max(0.0));
                let se = Some((v["season"].as_i64().unwrap_or(0), v["episode"].as_i64().unwrap_or(0))).filter(|x| x.0 > 0 && x.1 > 0);
                let key = store::norm(&title);
                let known = { let h = self.home.borrow(); data::title_near(h.sections.iter().flatten().flat_map(|r| &r.items).chain(&h.catalog).filter(|i| !i.site), &key).cloned() };
                let it = known.unwrap_or_else(|| Item { kind: if se.is_some() { "show".into() } else { "movie".into() }, title: title.clone(), ..Default::default() });
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let key = store::norm(&it.title);   // the catalog's own title when the player's was shortened
                let rec = serde_json::json!({"title": it.title, "image": it.poster, "ts": now, "s": se.map(|x| x.0), "e": se.map(|x| x.1),
                    "t": pos, "d": dur, "finished": (dur > 0.0 && pos / dur >= 0.92) as i64, "site": "helper",
                    "item": {"title": it.title, "poster": it.poster, "kind": it.kind, "anime": it.anime, "year": it.year}});
                if let Err(e) = store::open(&self.db).and_then(|c| store::upsert(&c, "watched", &format!("helper|{key}"), &rec)) { eprintln!("helper progress: {e}"); }
                let up_next = (dur > 0.0 && pos / dur >= 0.92).then(|| se.and_then(|cur| {
                    let eps = data::episodes(&self.db, &it);
                    let i = eps.iter().position(|e| (e.s, e.e) == cur)?;
                    eps.get(i + 1).filter(|e| e.s > 0).map(|e| (e.s, e.e))
                })).flatten();
                self.hold_focus(|home| data::bump_continue(home, it, se, pos, dur, up_next));
                // back from the player onto a page (the title page, Search...): it shows the new progress, and the
                // home rows repaint once, when that page closes
                if self.pg.page.get() != pages::Page::None { self.pg.dirty.set(true); pages::title::sync(self); }
                else if self.nav.borrow().zone == Zone::Rows { self.rebuild(); }
            }
            _ => {}
        }
    }

    /// The service read (a headless browser, ~250% CPU for minutes) waits until the box has been left alone: 2 min after the
    /// launcher came to the front, and then only once no key was pressed for the peek time (idle level 1+). Else it asks again in 30 s.
    fn sync_later(self: &Rc<Self>) {
        if self.sync { return self.sync_due(); }   // tests and screenshots
        // (LTV_SYNC_S: a QA build does not wait two minutes)
        let settle = std::env::var("LTV_SYNC_S").ok().filter(|_| cfg!(feature = "qa")).and_then(|s| s.parse().ok()).unwrap_or(120);
        self.sync_later_in(if self.svc_force.borrow().is_empty() { settle } else { 20 });   // a sign-in just changed: soon
    }
    fn sync_later_in(self: &Rc<Self>, secs: u64) {
        let w = Rc::downgrade(self);
        self.sync_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(secs), move || { let Some(me) = w.upgrade() else { return };
            if me.away.get() { return }   // resumed() asks again
            // The PC asks again every 5 minutes, resting screen or not (it only peeks after a key): its reader itself waits
            // until nobody has been there for 5 minutes (desktop/src/svcsync.rs)
            if me.pc.get() { me.sync_due(); me.sync_later_in(300) } else if me.pg.idle.level.get() >= 1 { me.sync_due() } else { me.sync_later_in(30) } });
    }

    /// The user is back while a service sync may still be loading pages (it starts only once the launcher is idle, and takes
    /// minutes: 240 % CPU on the X96, the rows dropped to ~40 fps): stop it; what it had not read yet is asked at the next idle.
    pub(crate) fn sync_pause(self: &Rc<Self>) {
        if self.sync || !self.svc_asked.get().is_some_and(|t| t.elapsed() < Duration::from_secs(15 * 60)) { return }
        self.svc_asked.set(None);
        (self.sync_send.borrow())(r#"{"stop":true}"#);
        self.sync_later();
    }

    /// Ask tv.looney.web to read the services that are due (svc::jobs), at most every two minutes. Only called while the
    /// launcher is in front (start, resume), so nothing plays; the web app stops the sync when anything opens.
    fn sync_due(&self) {
        if self.svc_asked.get().is_some_and(|t| t.elapsed() < Duration::from_secs(120)) && self.svc_force.borrow().is_empty() { return; }
        let req = svc::jobs(&self.svc.borrow(), ltv_core::now(), &self.svc_force.borrow());
        if req["jobs"].as_array().is_none_or(|j| j.is_empty()) { return; }
        self.svc_asked.set(Some(Instant::now()));
        self.svc_force.borrow_mut().clear();
        if !self.pc.get() { eprintln!("svc sync: {}", req["jobs"].as_array().into_iter().flatten().filter_map(|j| j["id"].as_str()).collect::<Vec<_>>().join(" ")); }
        (self.sync_send.borrow())(&req.to_string());
    }

    /// One service read: fold it in (svc::merge), remember the session (Sign-ins), and refresh Continue Watching.
    fn svc_event(self: &Rc<Self>, v: &serde_json::Value) {
        let next = svc::merge(&self.svc.borrow(), v, ltv_core::now());
        let id = v["service"].as_str().unwrap_or_default();
        let s = next.services.get(id).cloned().unwrap_or_default();
        eprintln!("svc {id}: {} signed {:?}, {} in Continue", s.state, s.signed, s.n);
        // a history read carries no session markers: it says nothing about the sign-in
        if v.get("hist").is_none() { if let Some(b) = svc::proven(v).or_else(|| svc::signed(svc::spec(id).map_or(&svc::SPECS[0], |x| x), v["state"].as_str().unwrap_or_default(), v["at"].as_str().unwrap_or_default(),
            &v["have"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect::<Vec<_>>())).filter(|_| svc::spec(id).is_some()) {
            self.mark_signed(id, b);
        } }
        if next == *self.svc.borrow() { return; }
        next.save(&self.db);
        *self.svc.borrow_mut() = next;
        let st = self.svc.borrow().clone();
        self.hold_focus(|home| data::apply_svc(home, &st, &self.signed_out.borrow()));
        if self.pg.page.get() != pages::Page::None { self.pg.dirty.set(true); } else if self.nav.borrow().zone == Zone::Rows { self.rebuild(); }
    }

    /// The download engine's status: remember it, repaint the Downloads row when what is in it changed, refresh the title page.
    fn dl_event(self: &Rc<Self>, json: &str) {
        let Some(st) = dl::State::parse(json) else { return };
        *self.dl.borrow_mut() = st.clone();
        let known = |t: &str| { let k = store::norm(t); self.home.borrow().sections.iter().flatten().flat_map(|r| &r.items).find(|i| !i.site && store::norm(&i.title) == k).cloned() };
        let items = dl::row_items(&st, known);
        let sig = items.iter().map(|i| format!("{}|{}", i.title, i.sub)).collect::<Vec<_>>().join(";");
        if *self.dl_sig.borrow() != sig {
            *self.dl_sig.borrow_mut() = sig;
            self.hold_focus(|home| for (n, rows) in home.sections.iter_mut().enumerate() {
                let mine: Vec<Item> = items.iter().filter(|i| i.section() == n).cloned().collect();
                rows.retain(|r| r.id != "downloads");
                if !mine.is_empty() {
                    rows.push(data::Row { id: "downloads".into(), title: "Downloads".into(), subtitle: "On the SSD, play instantly".into(), items: mine });
                    rows.sort_by_key(|r| recs::PINNED.iter().position(|p| *p == r.id).unwrap_or(recs::PINNED.len()));
                }
            });
            if self.pg.page.get() == pages::Page::None && self.nav.borrow().zone == Zone::Rows { self.rebuild(); }
        }
        if self.pg.page.get() == pages::Page::Title { pages::title::sync(self); }
    }

    /// Ask the engine (in tv.looney.web) for something: {"cmd":"enqueue","items":[..]} / keep / remove / retry.
    pub(crate) fn dl_request(&self, req: serde_json::Value) { (self.dl_send.borrow())(&req.to_string()) }

    /// A service whose app is not on the box: its website in our web app. Never the Play Store (the user asked never
    /// to see it again: apps are installed by the user, not by a button here).
    fn open_web(&self, s: &data::Service, url: &str) { self.open_web_page(s, url, None) }

    /// `req`: a title to play there (svc::play_req); none = just the page, with the profile pressed.
    fn open_web_page(&self, s: &data::Service, url: &str, req: Option<serde_json::Value>) {
        match signin::web_fallback(s, url).map(|u| (self.launch)(data::WEB_PKG, &req.map_or_else(|| svc_page(s.id, &u), |r| svc_page_req(&u, &r)))) {
            Some(Ok(())) if self.pc.get() => self.app.set_toast(format!("Opening {}", s.name).into()),
            Some(Ok(())) => self.app.set_toast(format!("Opening the {} website (its app can't play on this box)", s.name).into()),
            _ if self.pc.get() => self.app.set_toast(format!("{} did not open", s.name).into()),
            _ => self.app.set_toast(format!("{}'s app can't play on this box", s.name).into()),
        }
    }

    /// Settings > Sign-ins, OK on entry `i`: the service's own way in (signin.rs).
    fn sign_in(&self, i: usize) {
        let Some(e) = signin::entries(&self.sources.borrow(), &|p| self.signs_in_app(p)).into_iter().nth(i) else { return };
        let r = match &e.how {
            signin::How::App(pkg) => (self.launch)(pkg, ""),
            signin::How::Web(page) => (self.launch)(data::WEB_PKG, &signin::web_url(page, &e.id, &e.name)),
            signin::How::Free => { self.app.set_toast(format!("{} needs no sign-in: it's ready to watch", e.name).into()); return }
        };
        if let Err(err) = r { self.app.set_toast(format!("{}: {err}", e.name).into()); }
    }

    /// Remote media keys. Play/Pause plays the focused title (or the open title page's title), Rewind/Fast-forward page
    /// five titles along the focused row, Search opens search. Anywhere else they do nothing (never a stray select).
    fn media_key(self: &Rc<Self>, k: &str) {
        // a player that just closed (ours, SmartTube, a Bluetooth speaker going idle) can leave a Play/Pause behind: on the
        // Fire TV Stick one landed 4 s after Back and started the title again. Play only counts once we have been in front a while.
        if k == "playpause" && self.front_at.get().elapsed() < Duration::from_secs(8) { eprintln!("playpause ignored: just came to the front"); return; }
        if k == "playpause" && pages::idle::play_shown(self) { return; }
        if pages::idle::wake(self) { return; }
        let page = self.pg.page.get();
        match (k, page) {
            ("search", pages::Page::None | pages::Page::Title | pages::Page::Live | pages::Page::Sports | pages::Page::Uhd | pages::Page::Settings) => {
                if page != pages::Page::None { pages::back_to(self, pages::Page::None); }
                pages::search::open(self);
            }
            ("playpause", pages::Page::Title) => { let (it, se) = { let t = self.pg.title.borrow(); (t.item.clone(), t.play_se()) }; pages::title::play(self, &it, 0, se); }
            ("playpause", pages::Page::None) if self.nav.borrow().zone == Zone::Rows => {
                let picks = self.picks();
                if let Some(it) = self.item().map(|i| i.clone()).filter(|i| !i.site) { if !picks.is_empty() { self.start(&it, &picks, 0, None); } }
            }
            ("rew" | "ff", pages::Page::None) if self.nav.borrow().zone == Zone::Rows => {
                for _ in 0..5 { self.press(if k == "ff" { Key::Right } else { Key::Left }); }
            }
            _ => {}
        }
    }

    fn press(self: &Rc<Self>, k: Key) {
        if pages::key(self, k) { return; }
        point::off(self);
        // the PC has a keyboard: a letter on the home page starts a search with it
        if self.pc.get() && self.pg.page.get() == pages::Page::None && matches!(k, Key::Char(c) if c.is_alphabetic()) && matches!(self.nav.borrow().zone, Zone::Header | Zone::Rows) {
            pages::search::open(self); pages::search::key(self, k); return;
        }
        self.nav.borrow_mut().tall = self.app.get_portrait();
        let e = self.nav.borrow_mut().key(k);
        self.apply(e);
    }

    fn apply(self: &Rc<Self>, e: Effect) {
        match e {
            Effect::None => {}
            Effect::Focus => { let c = self.nav.borrow().col() as i32; self.app.set_focus_index(c); if !self.point.pointing.get() { self.app.set_anchor(c); } self.window(); self.hero(); }
            Effect::Row => self.rebuild(),
            Effect::Toast(t) => self.app.set_toast(t.into()),
            Effect::Play => {
                let c = self.nav.borrow().choice;
                let picks = self.picks();
                // bookmarks just open; titles arm the helper first, which takes the app on to playback
                match self.item().map(|i| i.clone()) {
                    Some(it) if c < picks.len() => self.start(&it, &picks, c, None),
                    _ => self.app.set_toast(self.app.get_play_label()),
                }
            }
            Effect::Launch(i) => self.sign_in(i),
            Effect::Toggle(i) => { self.sources.borrow_mut().toggle(i); self.settings_changed(); self.rebuild(); }
            Effect::All(on) => {
                self.sources.borrow_mut().set_all(on);
                self.settings_changed();
                self.app.set_toast(if on { "Every source is on" } else { "Every source is off" }.into());
                self.rebuild();
            }
            Effect::Action(i) => {
                let svc = match self.sources.borrow().entries.get(i).map(|e| &e.kind) { Some(Kind::Service(s)) => Some(*s), Some(Kind::Site(_)) => None, None => return };
                match svc {
                    Some(s) if self.installed(s.package) => self.open(s, ""),
                    Some(s) => self.open_web(s, ""),
                    None => { self.nav.borrow_mut().confirm = true; self.rebuild(); }
                }
            }
            Effect::Remove(i) => {
                let name = self.sources.borrow().entries.get(i).map(|e| e.name().to_string()).unwrap_or_default();
                if self.sources.borrow_mut().remove(i) { self.app.set_toast(format!("Removed {name}").into()); }
                self.settings_changed();
                self.rebuild();
            }
            Effect::YouTube => self.smarttube(""),
        }
    }

    fn open(&self, s: &data::Service, url: &str) {
        // YouTube (alt-row documentaries) goes to SmartTube, never the official app; the #looney= part was for our player
        if s.id == "youtube" { return self.smarttube(url.split('#').next().unwrap_or_default()); }
        // an installed app that only bounces to the Play Store here (Netflix, Disney+'s update wall): its website instead
        if !data::playable_app(s.package) { return self.open_web(s, url); }
        match (self.launch)(s.package, url) {
            // no "Opening <app>" toast: the viewer pressed Play, not a source
            Ok(()) => pages::cards::opened(&self.db, s.id),
            // not installed: its website in our web app (never the Play Store)
            Err(e) if e.contains("not installed") => self.open_web(s, url),
            Err(e) => self.app.set_toast(format!("{}: {e}", s.name).into()),
        }
    }

    /// YouTube: the header's YouTube, alt-row documentaries and trailers all open SmartTube Looney (its VIEW filter takes
    /// youtube.com URLs; "" = its home). The plain SmartTube while the fork is not on the box; never the ad-filled official app.
    pub(crate) fn smarttube(&self, url: &str) {
        let r = (self.launch)(yt::SMARTTUBE, url).or_else(|_| (self.launch)(yt::SMARTTUBE_OLD, url));
        TO_YT.store(r.is_ok(), std::sync::atomic::Ordering::Relaxed);
        if r.is_err() { self.app.set_toast("SmartTube is not installed. Install SmartTube to watch YouTube without ads.".into()); }
    }

    /// New row, section or zone: swap the card model, then fill what is on screen.
    fn rebuild(self: &Rc<Self>) {
        if self.nav.borrow().zone == Zone::Rows && self.nav.borrow().section != 0 {
            if let Some(r) = self.row().filter(|r| !recs::PINNED.contains(&r.id.as_str())) {
                self.looked.borrow_mut().entry(r.id.clone()).or_insert_with(|| r.items.iter().take(6).map(|i| i.title.clone()).collect());
            }
        }
        images::set_height(self.app.window().size().height);
        TALL.store(self.app.get_portrait(), std::sync::atomic::Ordering::Relaxed);
        let (zone, header, signin, col) = { let n = self.nav.borrow(); (n.zone, n.header, n.signin, n.col()) };
        let settings = matches!(zone, Zone::Signin | Zone::Sources);
        if settings && !self.app.get_settings_open() {
            // apps may have been installed since the last visit
            self.installed.borrow_mut().clear();
            self.settings_changed();
        }
        self.app.set_settings_open(settings);
        if zone == Zone::Detail {
            let picks = self.picks();
            self.nav.borrow_mut().choices = picks.len().saturating_sub(1).min(4);
            let searches: HashSet<String> = self.item().map(|i| i.links.iter().filter(|l| l.search).map(|l| l.url.clone()).collect()).unwrap_or_default();
            // ponytail: the first four alternatives only; more would push the chips off the popup
            self.app.set_choices(ModelRc::from(Rc::new(VecModel::from(picks.iter().skip(1).take(4).map(|(s, url, paid)| Choice {
                name: s.name.into(),
                note: if searches.contains(url) { "Search in the app".into() } else { format!("{}{}", if *paid { "Rent or buy  ·  " } else { "" }, quality_note(s.id)) }.into(),
            }).collect::<Vec<_>>()))));
        }
        {
            let n = self.nav.borrow();
            self.app.set_choice_index(n.choice as i32);
            self.app.set_tabs_focus(n.tabs);
            self.app.set_source_index(n.src as i32);
            self.app.set_source_col(n.src_col as i32);
            let src = self.sources.borrow();
            self.app.set_confirm_name(if n.confirm { src.entries.get(n.src.wrapping_sub(1)).map(|e| e.name().to_string()).unwrap_or_default() } else { String::new() }.into());
            // keep the focused entry about a third of the way down the viewport (700 units on 16:9, more on a taller screen)
            let y = if n.src == 0 { 0 } else { self.sources_model.row_data(n.src - 1).map_or(0, |r| r.y) };
            if !self.point.pointing.get() { self.app.set_source_scroll((y - 240).clamp(0, (self.app.get_sources_bottom() - self.app.get_source_win()).max(0))); }
        }
        let content = zone != Zone::Header || nav::section_of(header).is_some();
        // these two rows mix every place: their cards say which service they open (the other rows' names or the line above say it)
        let marks = self.row().is_some_and(|r| matches!(r.id.as_str(), "continue" | "mylist") || r.id.starts_with("list-"));
        let mut cards: Vec<Card> = self.row().filter(|_| content).map(|r| r.items.iter().map(|i| Card {
            title: i.title.as_str().into(), progress: i.progress, signed: i.site && i.login, site: i.site, mark: i.initial.as_str().into(),
            tint: accent(&i.accent), soon: false, on: if marks { self.mark_of(i) } else { "" }.into(),
            poster: self.images.cached(&i.poster, art(i).0.0, art(i).0.1).map(Image::from_rgba8).unwrap_or_default(),
        }).collect()).unwrap_or_default();
        self.asked.borrow_mut().clear();
        // card requests and prefetch for the row you left are dropped unrun: this row's posters go first
        self.images.new_screen();
        self.app.set_row_len(cards.len() as i32);
        // the PC: the frame that shows the new row builds only what is on screen, and without the pictures: a dozen textures and
        // two hundred cards made in one frame were a dropped frame at every Up / Down
        let paced = self.pc.get() && !self.sync;
        if paced {
            let rest = cards.split_off((col + CARDS + 4).min(cards.len()));
            let seen = col.saturating_sub(1).min(cards.len())..cards.len();   // a tab without rows has no cards, whatever the column
            let art = cards[seen.clone()].iter_mut().zip(seen).filter(|(c, _)| c.poster.size().width > 0).map(|(c, i)| { c.soon = true; (i, std::mem::take(&mut c.poster)) }).collect::<Vec<_>>();
            self.fill(art, rest);
        }
        self.cards.set_vec(cards);
        self.app.set_focus_index(col as i32);
        self.app.set_anchor(col as i32);
        self.app.set_header_index(header as i32);
        self.app.set_row_id({ let n = self.nav.borrow(); (n.section * 1000 + n.row) as i32 });
        self.app.set_next_row({ let n = self.nav.borrow(); if zone == Zone::Rows { self.home.borrow().sections[n.section].get(n.row + 1).map(|r| r.title.clone()).unwrap_or_default() } else { String::new() } }.into());
        self.app.set_signin_index(signin as i32);
        self.app.set_zone(match zone { Zone::Header => "header", Zone::Rows => "rows", Zone::Detail => "detail", Zone::Signin => "signin", Zone::Sources => "sources" }.into());
        if zone == Zone::Signin {
            // the QR is an app's code page; the focused row sits about a third of the way down the list
            if let Some(r) = self.app.get_signins().row_data(signin) {
                self.app.set_qr(if r.page.is_empty() { Image::default() } else { qr(&format!("https://{}", r.page)) });
                if !self.point.pointing.get() { self.app.set_signin_scroll((r.y - 240).clamp(0, (self.app.get_signins_bottom() - 660).max(0))); }
            }
        }
        if !paced { self.window(); }
        let t0 = Instant::now();
        self.hero();
        let t1 = t0.elapsed();
        self.pick_wall();
        if t0.elapsed().as_millis() > 8 { eprintln!("slow hero {t1:?} wall {:?}", t0.elapsed() - t1); }
        // warm the rows above and below so Up/Down paints with posters already in memory (after this row's own cards)
        let n = self.nav.borrow();
        if zone == Zone::Rows {
            for r in [n.row.wrapping_sub(1), n.row + 1] {
                for i in self.home.borrow().sections[n.section].get(r).into_iter().flat_map(|r| r.items.iter().take(CARDS)) {
                    self.images.prefetch(&i.poster, art(i).0.0, art(i).0.1);
                }
            }
        }
    }

    /// A few pictures a frame, then the cards past the screen, a few at a time.
    fn fill(self: &Rc<Self>, mut art: Vec<(usize, Image)>, mut rest: Vec<Card>) {
        art.reverse();
        rest.reverse();
        let (w, mut asked) = (Rc::downgrade(self), false);
        self.fill.start(slint::TimerMode::Repeated, Duration::from_millis(12), move || {
            let Some(me) = w.upgrade() else { return };
            if !art.is_empty() {
                for (i, poster) in art.split_off(art.len().saturating_sub(3)).into_iter().rev() {
                    if let Some(c) = me.cards.row_data(i).filter(|c| c.poster.size().width == 0) { me.cards.set_row_data(i, Card { poster, ..c }); }
                }
            } else if !asked { asked = true; me.window(); }
            else if rest.is_empty() { me.fill.stop(); me.window(); }
            else { let n = rest.len().saturating_sub(16); for c in rest.split_off(n).into_iter().rev() { me.cards.push(c); } }
        });
    }

    /// Request posters for the cards in view (Visible), and the next stretch of the row (Prefetch), so holding Right
    /// lands on cards that already have art. Never blocks a focus move.
    fn window(&self) {
        let Some(row) = self.row() else { return };
        let col = self.nav.borrow().col();
        let len = row.items.len().min(self.cards.row_count());
        // on screen (and the card just left of focus) at Visible; the next stretch at Prefetch. A card first asked for
        // ahead is asked again at Visible once it is on screen (the second request finds it in memory if it landed)
        let ranges = [(col.saturating_sub(1)..(col + CARDS).min(len), images::Pri::Visible), (col + CARDS..(col + CARDS + AHEAD).min(len), images::Pri::Prefetch)];
        for (range, pri) in ranges {
            for i in range {
                let url = &row.items[i].poster;
                if self.cards.row_data(i).is_some_and(|c| c.poster.size().width > 0) || !self.asked.borrow_mut().insert(format!("{pri:?}{url}")) { continue; }
                let (weak, sync, title, (w, h)) = (self.app.as_weak(), self.sync, row.items[i].title.clone(), art(&row.items[i]).0);
                self.images.request_home(url, w, h, pri, move |buf| deliver(&weak, sync, move |app| {
                    let m = app.get_cards();
                    // the row may have changed while this was loading; a card that has its art keeps it
                    if let Some(c) = m.row_data(i).filter(|c| c.title == title.as_str() && c.poster.size().width == 0) { m.set_row_data(i, Card { poster: Image::from_rgba8(buf), ..c }); }
                }));
            }
        }
    }

    /// Play button label and the "where" line: ranks every source for the title (a few ms), so it waits until focus rests.
    fn labels(&self, it: &Item) {
        let app = &self.app;
        let pick = self.sources_for(&it).into_iter().next().map(|p| p.0);
        // a title only a switched-off free source carries says where to switch it on
        let off = if pick.is_none() { it.choices(&|_| true).first().map(|p| p.0) } else { None };
        app.set_can_play(pick.is_some());
        app.set_play_label(match (pick, off) {
            (Some(_), _) if it.site => "Open".into(),
            (Some(_), _) if !it.sub.is_empty() => "Resume".into(),
            (Some(_), _) => "Play".into(),
            (None, Some(s)) => format!("Turn on {} in Settings, Sources", s.name),
            (None, None) => "Not on your apps yet".into(),
        }.into());
        app.set_detail_where(match pick {
            Some(s) if it.site => format!("Opens {} in {}", it.summary, s.name),
            Some(s) if s.package == data::WEB_PKG => "Plays here, full screen".into(),
            Some(_) => "Opens its app".into(),
            None => "None of your streaming apps carries this title right now".into(),
        }.into());
    }

    /// Cross-fade to the backdrop (or the ambient art made from the poster) when it is already in memory.
    fn show_backdrop(&self, backdrop: &str, poster: &str, tint: [u8; 3]) {
        let app = &self.app;
        match self.images.cached(&backdrop, images::backdrop().0, images::backdrop().1).or_else(|| self.images.cached_ambient(poster, tint)) {
            Some(buf) => {
                let img = Image::from_rgba8(buf);
                if app.get_show_b() { app.set_backdrop_a(img) } else { app.set_backdrop_b(img) }
                app.set_show_b(!app.get_show_b());
                app.set_has_backdrop(true);
            }
            None => app.set_has_backdrop(false),
        }
    }

    /// A service's own row ("On Max", id svc-max-3): 1 = signed in, plays now; 2 = signed out; 0 = not such a row, or not known.
    fn row_state(&self, id: &str) -> i32 {
        let Some(s) = places::row_service(id) else { return 0 };
        if self.signed_out.borrow().contains(s) { 2 } else if self.signed_in.borrow().contains(s) { 1 } else { 0 }
    }

    /// Text, accent, big poster and backdrop for whatever has focus.
    /// The wallpaper is the art of a random title from the section you are on, picked again when the section changes.
    fn pick_wall(&self) {
        let sec = self.nav.borrow().section;
        if self.wall_sec.get() == sec { return }
        let arts: Vec<String> = {
            let home = self.home.borrow();
            let items = || home.sections.get(sec).into_iter().flatten().flat_map(|r| r.items.iter()).filter(|i| !i.site);
            let wide: Vec<String> = items().map(|i| i.backdrop.clone()).filter(|u| !u.is_empty()).collect();
            if wide.is_empty() { items().map(|i| i.poster.clone()).filter(|u| !u.is_empty()).collect() } else { wide }
        };
        if arts.is_empty() { return } // still loading, or a tab without titles: keep the current wallpaper, try again later
        self.wall_sec.set(sec);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize);
        let url = arts[n % arts.len()].clone();
        let epoch = WALL_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let (images, weak, sync) = (self.images.clone(), self.app.as_weak(), self.sync);
        std::thread::spawn(move || {
            let Some(buf) = images.load_rest(&url) else { return };
            // a newer pick (you moved on to another section meanwhile) wins
            if WALL_EPOCH.load(std::sync::atomic::Ordering::Relaxed) == epoch { deliver(&weak, sync, move |a| a.set_wallpaper(Image::from_rgba8(buf))) }
        });
    }

    fn hero(self: &Rc<Self>) {
        let app = &self.app;
        let n = self.nav.borrow();
        // the big art of a title you were on a moment ago is still in memory: no soft frame on the way back
        // (holding a key: its small art grown, the big one when focus rests, one texture less in every step's frame)
        let hold = self.pc.get() && self.hero_at.get().elapsed() < Duration::from_millis(150);
        let big = self.item().filter(|_| !hold).and_then(|i| self.images.cached(&i.poster, art(&i).1.0, art(&i).1.1));
        app.set_hero_poster(big.map(Image::from_rgba8).unwrap_or_default());
        if n.zone == Zone::Header {
            let rows = self.home.borrow().sections[n.section].len();
            let (meta, sum) = match HEADER[n.header] {
                "Anime" | "Shows" | "Movies" | "Streaming" | "My List" if self.loading.get() && rows == 0 => ("Loading your rows".into(), ""),
                "Anime" | "Shows" | "Movies" => (format!("{rows} rows"), "Press down to browse"),
                "Streaming" if rows == 0 => ("Nothing from your apps yet".into(), "Sign in to Netflix, Max, Hulu and the rest in Settings"),
                "Streaming" if self.pc.get() => (match self.ready_names() { v if v.is_empty() => "No service is signed in yet".into(), v => format!("Signed in to {}", v.join(", ")) }, "Their rows come first. More sign-ins are in Settings. Press down to browse"),
                "Streaming" => (format!("{rows} rows"), "Only your streaming apps: Netflix, Max, Hulu and the rest. Press down to browse"),
                "YouTube" if self.pc.get() => ("Your subscriptions, history and search, no ads".into(), "Press OK to open"),
                "YouTube" => ("SmartTube: your subscriptions and history, no ads".into(), "Press OK to open"),
                "My List" if rows == 0 => ("Nothing saved yet".into(), "Press + My List on any title and it waits here"),
                "My List" => (format!("{} saved", self.home.borrow().listed()), "Press down to browse"),
                "4K" => ("Titles with a 4K master".into(), if images::small_ram() || self.pc.get() { "Press OK to browse them" } else { "Press OK to see which ones play in 4K on this box" }),
                "Live" => ("Live channels".into(), ""),
                "Sports" => ("Live games and scores".into(), ""),
                "Search" => ("Find anything on your apps and sites".into(), ""),
                "Settings" => ("Sign-ins and Sources".into(), "Connect your apps with your phone, and pick the free services and sites you use"),
                _ => ("Coming in a later phase".into(), ""),
            };
            app.set_eyebrow("".into());
            app.set_row_name("".into());
            app.set_hero_title(HEADER[n.header].into());
            app.set_hero_size(76);
            app.set_hero_meta(meta.into());
            app.set_hero_summary(sum.into());
            return;
        }
        let (Some(row), Some(it)) = (self.row(), self.item()) else {
            app.set_row_name("".into());
            app.set_hero_title("Nothing here yet".into());
            app.set_hero_meta(self.error.borrow().clone().unwrap_or_default().into());
            return;
        };
        // (a name all in capitals is wider: one of 43 ran over the summary)
        let len = it.title.chars().count() + it.title.chars().filter(|c| c.is_uppercase()).count() * 2 / 5;
        // the section in the hero's chip, the row's own name over its cards
        app.set_eyebrow(data::SECTIONS[n.section].to_uppercase().into());
        app.set_row_name(row.title.as_str().into());
        app.set_row_state(self.row_state(&row.id));
        app.set_hero_title(it.title.as_str().into());
        app.set_hero_size(if len <= 26 { 76 } else if len <= 44 { 58 } else { 44 });
        app.set_hero_meta(if it.site && it.login { format!("Signed in  ·  {}", it.summary) } else if it.site { it.summary.clone() } else {
            // For You says why: "... · Because you love Archer and Community"
            let why = Some(&it.reason).filter(|r| (r.starts_with("Because you love ") || r.starts_with(recs::NEW_GROUND)) && self.row().is_some_and(|r| r.id == "vr-top-picks"));
            let meta = if self.pc.get() { it.meta_at(&self.place(&it)) } else { it.meta() };
            why.map_or_else(|| meta.clone(), |r| format!("{meta}  ·  {}", if r.len() > 62 { r.split(" and ").next().unwrap_or(r) } else { r }))
        }.into());
        app.set_hero_summary(if it.site { String::new() } else { clip(&it.summary, 160) }.into());
        app.set_detail_meta(it.detail().into());
        app.set_detail_summary(clip(&it.summary, 520).into());
        app.set_accent(accent(&it.accent));
        // big art waits until focus rests (and runs on the hero lane, newest wins), so holding Left/Right never queues
        // work per card. The background is always there: the backdrop, or ambient art made from the poster.
        let backdrop = Some(it.backdrop.clone()).filter(|b| !b.is_empty())
            .or_else(|| self.found.lock().unwrap().get(&it.title).cloned()).unwrap_or_default();
        let tint = { let c = accent(&it.accent); [c.red(), c.green(), c.blue()] };
        app.set_hero_progress(it.progress);
        // holding a key: the backdrop (a full-screen cross-fade) waits for focus to rest, the cards keep moving at full speed
        // (the PC: always. Its pictures are in memory, but the upload would share the frame with the cards' first step)
        let held = self.hero_at.replace(Instant::now()).elapsed() < Duration::from_millis(150) || self.pc.get();
        if !held { self.show_backdrop(&backdrop, &it.poster, tint) }
        let (me, title, poster, big) = (Rc::downgrade(self), it.title.clone(), it.poster.clone(), art(&it).1);
        let page = Some(it.clone()).filter(|i| !i.site);
        // the PC: the big art of the titles next to this one is in memory before focus gets there
        let near: Vec<(String, (u32, u32))> = if !self.pc.get() { vec![] } else {
            let c = n.col();
            [c + 1, c.wrapping_sub(1), c + 2, c + 3].iter().rev().filter_map(|i| row.items.get(*i)).filter(|i| !i.site)
                .flat_map(|i| [(i.backdrop.clone(), images::backdrop()), (i.poster.clone(), BIG)]).collect()
        };
        let art = move || {
            let Some(me) = me.upgrade() else { return };
            // the Play label for a title that has rested (an OK before this fires plays by picks(), not by the label)
            let t0 = Instant::now();
            if let Some(it) = me.item() { if it.title == title.as_str() { me.labels(&it); if t0.elapsed().as_millis() > 8 { eprintln!("slow labels {:?}", t0.elapsed()); } if held { me.show_backdrop(&backdrop, &poster, tint) } } }
            let (weak, sync, images) = (me.app.as_weak(), me.sync, me.images.clone());
            let near = near.clone();
            let (title, poster, backdrop, page, ahead, db) = (title.clone(), poster.clone(), backdrop.clone(), page.clone(), me.ahead.clone(), me.db.clone());
            me.images.hero(move || {
                if let Some(buf) = images.load(&poster, big.0, big.1) {
                    let t = title.clone();
                    deliver(&weak, sync, move |app| { if app.get_hero_title() == t.as_str() { app.set_hero_poster(Image::from_rgba8(buf)); } });
                }
                // ambient art first (fast: made from the poster), then the real backdrop cross-fades over it
                let show = |buf: images::Buf| { let (weak, t) = (weak.clone(), title.clone()); deliver(&weak.clone(), sync, move |app| {
                    if app.get_hero_title() != t.as_str() { return; }
                    let img = Image::from_rgba8(buf);
                    if app.get_show_b() { app.set_backdrop_a(img) } else { app.set_backdrop_b(img) }
                    app.set_show_b(!app.get_show_b());
                    app.set_has_backdrop(true);
                }) };
                // whatever was already in memory went up synchronously in hero(); only new art is shown here
                let real = Some(&backdrop).filter(|b| !b.is_empty() && images.cached(b, images::backdrop().0, images::backdrop().1).is_none());
                if (real.is_some() || backdrop.is_empty()) && images.cached_ambient(&poster, tint).is_none() {
                    if let Some(b) = images.ambient(&poster, tint) { show(b) }
                }
                if let Some(b) = real.and_then(|b| images.load(b, images::backdrop().0, images::backdrop().1)) { show(b) }
                near.into_iter().for_each(|(p, (w, h))| images.prefetch(&p, w, h));
                // the title page is one OK away: read its episodes here, and warm its art and first stills
                if let Some(it) = page { pages::title::warm(&images, &db, &ahead, &it) }
            });
        };
        if self.sync { art() } else {
            // a small box (Fire TV Stick) can't decode and upload art while the cards slide: it waits until they have landed
            let rest = if images::small_ram() { 340 } else { 120 };
            self.debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(rest), art)
        }
    }
}

/// The services' own rows ("On Max") trade places among themselves: signed-out ones last, the order otherwise kept.
fn ready_first(rows: &mut Vec<Row>, out: &dyn Fn(&str) -> bool) {
    let at: Vec<usize> = (0..rows.len()).filter(|i| rows[*i].id.starts_with("svc-")).collect();
    let mut from = at.clone();
    from.sort_by_key(|i| out(&rows[*i].id));
    let mut old: Vec<Option<Row>> = rows.drain(..).map(Some).collect();
    let mut order: Vec<usize> = (0..old.len()).collect();
    for (to, i) in at.into_iter().zip(from) { order[to] = i; }
    rows.extend(order.into_iter().filter_map(|i| old[i].take()));
}

/// What a deep link looks like on Android. On the desktop this is only described, never opened.
pub fn describe(package: &str, url: &str) -> String {
    if url.is_empty() { format!("start {package}") } else { format!("VIEW {url} in {package}") }
}

#[cfg(target_os = "android")]
mod android {
    use jni::objects::{JObject, JValue};
    use slint::android::AndroidApp;

    /// startActivity(Intent(ACTION_VIEW, url).setPackage(pkg)), or the app's own launch intent when url is empty.
    pub fn open(app: &AndroidApp, pkg: &str, url: &str) -> Result<(), String> {
        let r = with_env(app, |env, activity| {
            let jpkg = env.new_string(pkg)?;
            let intent = if url.is_empty() {
                let pm = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
                let mut found = JObject::null();
                for m in ["getLeanbackLaunchIntentForPackage", "getLaunchIntentForPackage"] {
                    found = env.call_method(&pm, m, "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&jpkg)])?.l()?;
                    if !found.is_null() { break; }
                }
                if found.is_null() { return Ok(false); }
                found
            } else {
                let jurl = env.new_string(url)?;
                let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&jurl)])?.l()?;
                let action = env.new_string(if pkg == crate::twitch::PLAYER { crate::twitch::PLAYER_ACTION } else { "android.intent.action.VIEW" })?;
                let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
                env.call_method(&intent, "setPackage", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&jpkg)])?;
                if pkg == "com.netflix.ninja" {
                    // Netflix on Android TV only honours deep links that carry this extra
                    let (k, v) = (env.new_string("source")?, env.new_string("30")?);
                    env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Object(&v)])?;
                }
                intent
            };
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0000)])?; // FLAG_ACTIVITY_NEW_TASK
            let started = env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)]);
            if env.exception_check()? { env.exception_clear()?; return Ok(false); } // ActivityNotFoundException
            started.map(|_| true)
        });
        match r { Ok(true) => Ok(()), Ok(false) => Err("app is not installed".into()), Err(e) => Err(e.to_string()) }
    }

    fn with_env<T>(app: &AndroidApp, f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<T>) -> jni::errors::Result<T> {
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }?;
        let mut env = vm.attach_current_thread()?;
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        // the frame frees every Java reference f made. This thread never returns to Java, so without it they pile up for good, and
        // Android 7 aborts the app at 512 of them (the Fire TV Stick's launcher "restarted itself" after hours, 2026-12-17)
        let r = env.with_local_frame(32, |env| f(env, &activity));
        if env.exception_check().unwrap_or(false) { let _ = env.exception_clear(); }
        r
    }

    /// The app has a TV or phone launcher entry (the manifest's <queries> make those visible on Android 11).
    pub fn installed(app: &AndroidApp, pkg: &str) -> bool {
        with_env(app, |env, activity| {
            let pm = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
            let jpkg = env.new_string(pkg)?;
            for m in ["getLeanbackLaunchIntentForPackage", "getLaunchIntentForPackage"] {
                if !env.call_method(&pm, m, "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&jpkg)])?.l()?.is_null() { return Ok(true); }
            }
            Ok(false)
        }).unwrap_or(false)
    }

    /// helper/README.md "Launcher hook": an explicit broadcast to tv.looney.helper/.ArmReceiver; the launcher opens the app.
    pub fn arm(app: &AndroidApp, a: &crate::Arm) {
        let r = with_env(app, |env, activity| {
            let action = env.new_string("tv.looney.helper.PLAY")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let (p, c) = (env.new_string("tv.looney.helper")?, env.new_string("tv.looney.helper.ArmReceiver")?);
            env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&p), JValue::Object(&c)])?;
            for (k, v) in [("package", &a.package), ("url", &a.url), ("title", &a.title), ("service", &a.service)] {
                let (k, v) = (env.new_string(k)?, env.new_string(v)?);
                env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Object(&v)])?;
            }
            for (k, v) in [("season", a.season), ("episode", a.episode)] {
                let k = env.new_string(k)?;
                env.call_method(&intent, "putExtra", "(Ljava/lang/String;I)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Int(v as i32)])?;
            }
            let k = env.new_string("open")?;
            env.call_method(&intent, "putExtra", "(Ljava/lang/String;Z)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Bool(0)])?;
            // only a receiver holding our signature permission (the real helper) gets the title
            let perm = env.new_string("tv.looney.permission.HELPER")?;
            env.call_method(activity, "sendBroadcast", "(Landroid/content/Intent;Ljava/lang/String;)V", &[JValue::Object(&intent), JValue::Object(&perm)])?;
            Ok(())
        });
        if let Err(e) = r { eprintln!("helper arm: {e}"); }
    }

    /// Request to the download engine: explicit broadcast to tv.looney.web/.dl.DlReceiver (signature permission).
    pub fn dl_send(app: &AndroidApp, json: &str) {
        let r = with_env(app, |env, activity| {
            let action = env.new_string("tv.looney.web.DL")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let (p, c) = (env.new_string("tv.looney.web")?, env.new_string("tv.looney.web.dl.DlReceiver")?);
            env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&p), JValue::Object(&c)])?;
            let (k, v) = (env.new_string("json")?, env.new_string(json)?);
            env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Object(&v)])?;
            let perm = env.new_string("tv.looney.permission.HELPER")?;
            env.call_method(activity, "sendBroadcast", "(Landroid/content/Intent;Ljava/lang/String;)V", &[JValue::Object(&intent), JValue::Object(&perm)])?;
            Ok(())
        });
        if let Err(e) = r { eprintln!("dl request: {e}"); }
    }

    /// Service sync request (svc::jobs JSON or {"stop":true}): explicit broadcast to tv.looney.web/.SyncService$Receiver.
    pub fn sync_send(app: &AndroidApp, json: &str) {
        let r = with_env(app, |env, activity| {
            let action = env.new_string("tv.looney.web.SYNC")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let (p, c) = (env.new_string("tv.looney.web")?, env.new_string("tv.looney.web.SyncService$Receiver")?);
            env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&p), JValue::Object(&c)])?;
            let (k, v) = (env.new_string("json")?, env.new_string(json)?);
            env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Object(&v)])?;
            let perm = env.new_string("tv.looney.permission.HELPER")?;
            env.call_method(activity, "sendBroadcast", "(Landroid/content/Intent;Ljava/lang/String;)V", &[JValue::Object(&intent), JValue::Object(&perm)])?;
            Ok(())
        });
        if let Err(e) = r { eprintln!("sync request: {e}"); }
    }

    /// The screensaver's art (tv.looney.system/.Art, signature permission): `art` = "url\tTITLE" lines, `title`.
    pub fn art_send(app: &AndroidApp, art: &str, title: &str) {
        let r = with_env(app, |env, activity| {
            let action = env.new_string("tv.looney.system.ART")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let (p, c) = (env.new_string("tv.looney.system")?, env.new_string("tv.looney.system.Art")?);
            env.call_method(&intent, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&p), JValue::Object(&c)])?;
            for (k, v) in [("art", art), ("title", title)] {
                let (k, v) = (env.new_string(k)?, env.new_string(v)?);
                env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&k), JValue::Object(&v)])?;
            }
            let perm = env.new_string("tv.looney.permission.HELPER")?;
            env.call_method(activity, "sendBroadcast", "(Landroid/content/Intent;Ljava/lang/String;)V", &[JValue::Object(&intent), JValue::Object(&perm)])?;
            Ok(())
        });
        if let Err(e) = r { eprintln!("art send: {e}"); }
    }

    static DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));
    static SINK: std::sync::OnceLock<Box<dyn Fn(String) + Send + Sync>> = std::sync::OnceLock::new();

    extern "system" fn on_event(mut env: jni::JNIEnv, _: jni::objects::JClass, json: jni::objects::JString) {
        let Ok(s) = env.get_string(&json).map(String::from) else { return };
        if let Some(f) = SINK.get() { f(s) }
    }

    /// Settings.System ACCELEROMETER_ROTATION = 0, USER_ROTATION = n (needs the WRITE_SETTINGS app-op, granted by
    /// tools/deploy.sh / deploy-ftv.sh). false when the system refused.
    pub fn rotate(app: &AndroidApp, n: usize) -> bool {
        with_env(app, |env, activity| {
            let cr = env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
            for (k, v) in [("accelerometer_rotation", 0), ("user_rotation", n as i32)] {
                let k = env.new_string(k)?;
                let ok = env.call_static_method("android/provider/Settings$System", "putInt", "(Landroid/content/ContentResolver;Ljava/lang/String;I)Z",
                                                &[JValue::Object(&cr), JValue::Object(&k), JValue::Int(v)])?.z()?;
                if !ok { return Ok(false); }
            }
            Ok(true)
        }).unwrap_or(false)
    }

    /// Settings.Global.getInt(key, 0).
    pub fn get_global(app: &AndroidApp, key: &str) -> i32 {
        with_env(app, |env, activity| {
            let cr = env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
            let k = env.new_string(key)?;
            env.call_static_method("android/provider/Settings$Global", "getInt", "(Landroid/content/ContentResolver;Ljava/lang/String;I)I",
                                   &[JValue::Object(&cr), JValue::Object(&k), JValue::Int(0)])?.i()
        }).unwrap_or(0)
    }

    /// Settings.Global.putInt (needs WRITE_SECURE_SETTINGS, granted by tools/deploy*.sh with pm grant).
    pub fn put_global(app: &AndroidApp, key: &str, v: i32) -> bool {
        with_env(app, |env, activity| {
            let cr = env.call_method(activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
            let k = env.new_string(key)?;
            env.call_static_method("android/provider/Settings$Global", "putInt", "(Landroid/content/ContentResolver;Ljava/lang/String;I)Z",
                                   &[JValue::Object(&cr), JValue::Object(&k), JValue::Int(v)])?.z()
        }).unwrap_or(false)
    }

    /// Android API level (Build.VERSION.SDK_INT), or 0 if it can't be read.
    pub fn sdk_int(app: &AndroidApp) -> i32 {
        with_env(app, |env, _| env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()).unwrap_or(0)
    }

    /// Registers java/Events.java (loaded from memory) for tv.looney.helper.EVENT; `sink` runs on the Java main thread.
    pub fn listen(app: &AndroidApp, sink: Box<dyn Fn(String) + Send + Sync>) {
        let _ = SINK.set(sink);
        // InMemoryDexClassLoader is API 26+. The Fire TV Stick 4K is API 25 (docs/FIRESTICK.md): there the dex goes to a
        // private file and DexClassLoader loads it, so tv.looney.web's progress / gaveup reports reach the launcher too.
        let file = (sdk_int(app) < 26).then(|| app.internal_data_path().map(|d| d.join("events.dex"))).flatten();
        if let Some(f) = &file {
            if let Err(e) = std::fs::write(f, DEX) { eprintln!("helper events: {e}"); return; }
        }
        let r = with_env(app, |env, activity| {
            let parent = env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let loader = match &file {
                Some(f) => {
                    let path = env.new_string(f.to_string_lossy())?;
                    let odex = env.call_method(activity, "getCodeCacheDir", "()Ljava/io/File;", &[])?.l()?;
                    let odex = env.call_method(&odex, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?;
                    env.new_object("dalvik/system/DexClassLoader", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/ClassLoader;)V",
                                   &[JValue::Object(&path), JValue::Object(&odex), JValue::Object(&JObject::null()), JValue::Object(&parent)])?
                }
                None => {
                    // Safety: DEX is 'static and the class loader only reads it
                    let buf = unsafe { env.new_direct_byte_buffer(DEX.as_ptr() as *mut u8, DEX.len()) }?;
                    env.new_object("dalvik/system/InMemoryDexClassLoader", "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
                                   &[JValue::Object(&buf), JValue::Object(&parent)])?
                }
            };
            let name = env.new_string("tv.looney.launcher.Events")?;
            let class: jni::objects::JClass = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?.into();
            env.register_native_methods(&class, &[jni::NativeMethod { name: "onEvent".into(), sig: "(Ljava/lang/String;)V".into(), fn_ptr: on_event as *mut std::ffi::c_void }])?;
            let rx = env.new_object(&class, "()V", &[])?;
            let action = env.new_string("tv.looney.helper.EVENT")?;
            let filter = env.new_object("android/content/IntentFilter", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            // only senders holding our signature permission (the real helper) are heard
            let perm = env.new_string("tv.looney.permission.HELPER")?;
            env.call_method(activity, "registerReceiver",
                            "(Landroid/content/BroadcastReceiver;Landroid/content/IntentFilter;Ljava/lang/String;Landroid/os/Handler;)Landroid/content/Intent;",
                            &[JValue::Object(&rx), JValue::Object(&filter), JValue::Object(&perm), JValue::Object(&jni::objects::JObject::null())])?;
            // Settings > Bluetooth's shim lives in the same dex (pages/bt.rs)
            if let Err(e) = crate::pages::bt::sys::start(env, &loader, activity) { eprintln!("bt: {e}"); let _ = env.exception_clear(); }
            Ok(())
        });
        if let Err(e) = r { eprintln!("helper events: {e}"); }
    }
}

/// A service page for our web app, carrying the profile to press on its "Who's watching?" screen (svc::profile; the
/// fragment never reaches the site). Pages that already carry a request, and non-services, are left alone.
fn svc_page(id: &str, url: &str) -> String {
    if svc::spec(id).is_none() || url.contains('#') { return url.to_string(); }
    let req = serde_json::json!({"profile": svc::profile(id)}).to_string();
    format!("{url}#looney={}", req.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>())
}

fn svc_page_req(url: &str, req: &serde_json::Value) -> String {
    let url = url.split('#').next().unwrap_or_default();
    format!("{url}#looney={}", req.to_string().bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>())
}

/// signed-out.json beside the store: the service ids whose app asked for a sign-in. A missing or bad file = none.
fn load_signed_out(db: &std::path::Path) -> HashSet<String> {
    std::fs::read_to_string(db.with_file_name("signed-out.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}
pub(crate) fn save_signed_out(db: &std::path::Path, set: &HashSet<String>) {
    let mut v: Vec<&String> = set.iter().collect(); v.sort();
    if let Err(e) = ltv_core::write_whole(&db.with_file_name("signed-out.json"), &serde_json::to_string(&v).unwrap_or_default()) { eprintln!("signed-out.json: {e}"); }
}

/// Bumped on every pause/resume: a key that was waiting for its frame across one is not a slow frame, the launcher was in the background.
/// SmartTube was just opened: the pause that follows is for it (pages/idle.rs prepare_rows).
pub(crate) static TO_YT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) static BG_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn key_to_frame_ms(key: Option<(Instant, u32)>, epoch: u32) -> Option<u128> {
    key.filter(|k| k.1 == epoch).map(|k| k.0.elapsed().as_millis())
}

#[cfg(test)]
mod perf_tests {
    use super::*;
    #[test]
    fn signed_out_services_come_last_and_other_rows_stay() {
        let mut v: Vec<Row> = ["continue", "svc-peacock-3", "vr-x", "svc-max-3", "svc-hulu-3", "svc-netflix-3"].iter().map(|id| Row { id: (*id).into(), title: "".into(), subtitle: "".into(), items: vec![] }).collect();
        ready_first(&mut v, &|id| id.contains("peacock") || id.contains("hulu"));
        assert_eq!(v.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["continue", "svc-max-3", "vr-x", "svc-netflix-3", "svc-peacock-3", "svc-hulu-3"]);
    }

    #[test]
    fn service_pages_carry_their_profile() {
        assert_eq!(svc_page("hulu", "https://www.hulu.com/watch/1"), "https://www.hulu.com/watch/1#looney=%7B%22profile%22%3A%22Little%20Loon%22%7D");
        assert!(svc_page("max", "https://play.hbomax.com/x").ends_with("%22Alex%22%7D"));
        assert_eq!(svc_page("tubi", "https://tubitv.com/x"), "https://tubitv.com/x", "not a signed-in service");
    }

    #[test]
    fn a_key_that_spanned_the_background_is_not_counted() {
        assert!(key_to_frame_ms(Some((Instant::now(), 3)), 3).is_some());
        assert_eq!(key_to_frame_ms(Some((Instant::now(), 3)), 4), None);
        assert_eq!(key_to_frame_ms(None, 4), None);
    }
}

/// Skia's C code is built at NDK API 26, where `stdout`/`stderr` are libc symbols; Android 5.1 (API 22, Fire TV Stick 2nd
/// gen) has only the old `__sF` FILE array, so the library would not load. Defining them here wins the lookup on every
/// release; the constructor points them at the real streams (`__sF` + 84 / 168 on 32-bit before API 23, else libc's own).
#[cfg(all(target_os = "android", target_arch = "arm"))]
mod stdio_shim {
    use core::ffi::{c_char, c_int, c_void};
    extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    #[no_mangle]
    pub static mut stdout: *mut c_void = core::ptr::null_mut();
    #[no_mangle]
    pub static mut stderr: *mut c_void = core::ptr::null_mut();
    extern "C" fn init() {
        // SAFETY: runs once at load, before any other code in this library; dlsym results are checked for null.
        unsafe {
            let libc = dlopen(c"libc.so".as_ptr(), 2);
            let old = dlsym(libc, c"__sF".as_ptr()) as *mut u8;
            if !old.is_null() {
                stdout = old.add(84) as *mut c_void;
                stderr = old.add(168) as *mut c_void;
            } else {
                let o = dlsym(libc, c"stdout".as_ptr()) as *const *mut c_void;
                let e = dlsym(libc, c"stderr".as_ptr()) as *const *mut c_void;
                if !o.is_null() && !e.is_null() {
                    stdout = *o;
                    stderr = *e;
                }
            }
        }
    }
    #[used]
    #[link_section = ".init_array"]
    static INIT: extern "C" fn() = init;
}

#[cfg(target_os = "android")]
thread_local! {
    static WINDOW: RefCell<slint::Weak<App>> = Default::default();
}
thread_local! {
    static UI: RefCell<std::rc::Weak<Ui>> = Default::default();
}

/// Memory freed but still held by the allocator goes back to the system (about 130 MB after the rows were built).
/// mallopt's M_PURGE came with Android 9, so the Fire TV Sticks skip it.
pub(crate) fn give_back() {
    #[cfg(target_os = "android")]
    unsafe {
        use std::ffi::{c_char, c_int, c_void};
        extern "C" { fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void; }
        const DEFAULT: usize = if cfg!(target_pointer_width = "64") { 0 } else { 0xffff_ffff }; // RTLD_DEFAULT
        let f = dlsym(DEFAULT as *mut c_void, c"mallopt".as_ptr());
        if !f.is_null() { std::mem::transmute::<*mut c_void, extern "C" fn(c_int, c_int) -> c_int>(f)(-101, 0); } // M_PURGE
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    // The backend paints only when Android says "redraw needed" or a property changes after a first paint. A surface
    // that arrives with no such call (at boot, HDMI still down) stayed black for good: so every time the window comes,
    // changes or regains the screen, ask for a frame ourselves.
    slint::android::init_with_event_listener(app.clone(), |e| {
        use slint::android::android_activity::{MainEvent as M, PollEvent};
        let PollEvent::Main(m) = e else { return };
        if !matches!(m, M::InputAvailable) { eprintln!("window event: {m:?}"); }
        if matches!(m, M::Pause | M::Resume { .. }) { BG_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
        // background: the next rows get built; front again: they go in, and due services sync (svc.rs)
        if matches!(m, M::Pause | M::Resume { .. }) {
            let resume = matches!(m, M::Resume { .. });
            let _ = slint::invoke_from_event_loop(move || UI.with(|u| if let Some(ui) = u.borrow().upgrade() { if resume { ui.resumed() } else { ui.paused() } }));
        }
        if matches!(m, M::InitWindow { .. } | M::WindowResized { .. } | M::ContentRectChanged { .. } | M::ConfigChanged { .. } | M::GainedFocus | M::Resume { .. } | M::Start) {
            let paint = || WINDOW.with(|w| if let Some(a) = w.borrow().upgrade() { a.window().request_redraw() });
            paint();
            // and a few more as the display settles (boot: HDMI and SurfaceFlinger come up after us); four frames, no loop
            if matches!(m, M::InitWindow { .. }) { for ms in [400, 1500, 5000, 15000] { slint::Timer::single_shot(Duration::from_millis(ms), paint); } }
        }
    }).unwrap();
    // data lives in internal storage; tools/deploy.sh pushes into app-scoped external storage (no root needed),
    // and anything found there is moved in once and deleted from the world-readable-by-adb copy.
    let dir = app.internal_data_path().expect("no data dir");
    if let Some(ext) = app.external_data_path() {
        let _ = std::fs::create_dir_all(&dir);
        for name in ["looney.db", "wallpaper.png", "sites.json", "dubs.json", "taste.db", "svc.json", "signed-in.json", "signed-out.json", "sports-follow.json", "live-recent.json", "opened.json"] {
            let src = ext.join(name);
            if src.exists() && std::fs::copy(&src, dir.join(name)).is_ok() { let _ = std::fs::remove_file(&src); }
        }
        for sub in ["img", "sites-art"] {
            let (src, dst) = (ext.join(sub), dir.join(sub));
            if !src.is_dir() { continue; }
            let _ = std::fs::create_dir_all(&dst);
            for e in std::fs::read_dir(&src).into_iter().flatten().flatten() {
                if std::fs::copy(e.path(), dst.join(e.file_name())).is_ok() { let _ = std::fs::remove_file(e.path()); }
            }
            let _ = std::fs::remove_dir(&src);
        }
    }
    // Fire TV Stick (API 25, docs/FIRESTICK.md): Fire OS starts Amazon's screensaver after 5 idle minutes, over us. On
    // the X96 tv.looney.system keeps the screen on while we are in front; on the stick the window flag does it, so our
    // own peek / ambient clock / sleep timer rest the screen as on the box.
    if android::sdk_int(&app) < 26 {
        use slint::android::android_activity::WindowManagerFlags as W;
        app.set_window_flags(W::KEEP_SCREEN_ON, W::empty());
    }
    let _ = std::fs::remove_file(dir.join("wallpaper.png")); // the wallpaper is now a random title's art (pick_wall)
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper: None, sync: false, offline: false, perf: dir.join("perf").exists(), defer: true };
    let a = app.clone();
    // anything the launcher opens comes first: a running service sync stops (the web app also stops it for its own pages)
    let ui = std::rc::Rc::new(Ui::new(cfg, Box::new(move |pkg, url| { android::sync_send(&a, r#"{"stop":true}"#); android::open(&a, pkg, url) })).unwrap());
    WINDOW.with(|w| *w.borrow_mut() = ui.app().as_weak());
    ui.tidy(); // the picture cache back inside its room at every start (a background thread), not only on the daily wake
    let a = app.clone();
    ui.set_installed(Box::new(move |pkg| android::installed(&a, pkg)));
    let a = app.clone();
    ui.set_arm(Box::new(move |arm| android::arm(&a, arm)));
    let a = app.clone();
    // Fire OS (API 25) "rotates" by squashing a portrait viewport into the landscape panel: the launcher turns itself there
    let sys = android::sdk_int(&app) >= 26;
    // our player (tv.looney.web) and SmartTube Looney read the turn they draw themselves from Settings.Global looney_rotation
    ui.set_rotate(Box::new(move |n| {
        let done = sys && android::rotate(&a, n);
        if !android::put_global(&a, "looney_rotation", if done { 0 } else { n as i32 }) { eprintln!("looney_rotation: not written (WRITE_SECURE_SETTINGS?)"); }
        done
    }));
    let a = app.clone();
    ui.set_global(Box::new(move |k, v| match v {
        Some(v) => { if !android::put_global(&a, k, v) { eprintln!("{k}: not written (WRITE_SECURE_SETTINGS?)"); } v }
        None => android::get_global(&a, k),
    }));
    let a = app.clone();
    ui.set_dl_send(Box::new(move |j| android::dl_send(&a, j)));
    let a = app.clone();
    ui.set_art_send(Box::new(move |art, title| android::art_send(&a, art, title)));
    // helper events arrive on the Java main thread; the UI lives on this one
    UI.with(|u| *u.borrow_mut() = std::rc::Rc::downgrade(&ui));
    let a = app.clone();
    ui.set_sync_send(Box::new(move |j| android::sync_send(&a, j)));
    ui.restore_place();
    // the home (5 s of reading on this box) loads off the UI thread: the window is up and takes keys meanwhile
    let db = dir.join("looney.db");
    std::thread::spawn(move || {
        let t0 = std::time::Instant::now();
        if let Some(h) = data::load_snap(&db) {
            eprintln!("LooneyBoot snapshot {:?}", t0.elapsed());
            let _ = slint::invoke_from_event_loop(move || UI.with(|u| { if let Some(ui) = u.borrow().upgrade() { ui.home_snap(h) } }));
        }
        let home = data::load_rotated(&db).map_err(|e| format!("{e}"));
        eprintln!("LooneyBoot rows {:?}", t0.elapsed());
        let _ = slint::invoke_from_event_loop(move || UI.with(|u| { if let Some(ui) = u.borrow().upgrade() { ui.home_loaded(home) } }));
    });
    android::listen(&app, Box::new(|json| {
        let _ = slint::invoke_from_event_loop(move || UI.with(|u| { if let Some(ui) = u.borrow().upgrade() { ui.helper_event(&json) } }));
    }));
    peer::start(&ui.0, app.external_data_path()); // the stick and the box swap their data every 2 h (peer.rs)
    ui.app().run().unwrap();
}
