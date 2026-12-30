//! Idle states (old Home peek, ambient mode and sleep timer, docs/inventory-ui.md 1.2 and 1.11): after 30 s without a
//! key the UI fades and the wallpaper shows alone; after 15 min a big clock and date; the sleep timer (Off/30/60/90)
//! brings the launcher to the front (which stops the playing app) and blanks the screen. Never powers anything off.
//! The first key after any of these only wakes the UI.
//! While the UI rests, random backdrops cross-fade every `SHUFFLE_EVERY`: the selected section's at the peek, movies
//! and anime mixed once the clock is up ("sleeping"). The title on screen is captioned with "OK to play": OK or Play
//! plays it (resume, else the start), every other key only wakes.
use crate::{images, rest::{self, Art}, IdlePg, Inner};
use slint::{ComponentHandle, Image};
use std::{cell::{Cell, RefCell}, rc::Rc, sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex}, time::Duration};

pub const PEEK: Duration = Duration::from_secs(30);
pub const AMBIENT: Duration = Duration::from_secs(15 * 60);
pub const SLEEP: [u32; 4] = [0, 30, 60, 90];
const OWN: &str = "tv.looney.launcher";
/// How long each piece of art rests on screen during the shuffle (the cross-fade itself is 2.4 s, ambient.slint).
pub const SHUFFLE_EVERY: Duration = Duration::from_secs(11);
/// After a cross-fade has finished: drop the image that faded out, then decode the next one (at most two in memory).
const FADED: Duration = Duration::from_millis(2600);

#[derive(Default)]
pub struct Idle {
    pub level: Cell<u8>, pub sleep: Cell<usize>, peek: slint::Timer, ambient: slint::Timer, timer: slint::Timer,
    /// the shuffle: its clock, the after-fade cleanup, pool + history (shared with the decoding thread), the url on
    /// screen, the next image once decoded, and a generation that turns stale decodes away after a wake
    shuffle: slint::Timer, faded: slint::Timer, rest: Arc<Mutex<Rest>>, shown: RefCell<Art>,
    next: Arc<Mutex<Option<(Art, images::Buf)>>>, gen: Arc<AtomicU64>,
    /// tells the screensaver the same art (Android: tv.looney.system.ART); None on the desktop and in tests
    pub send: RefCell<Option<Box<dyn Fn(&str, &str)>>>,
    /// rows for a new day: built off the UI thread while the screen rests, swapped in on the wake
    pub(crate) fresh: Fresh, building: Arc<std::sync::atomic::AtomicBool>,
}

/// Home rows built again for a new day, waiting for the next wake (`fresh_rows`).
type Fresh = Arc<Mutex<Option<crate::data::Home>>>;

#[derive(Default)]
struct Rest { pool: Vec<Art>, hist: Option<rest::History>, rng: u64 }

impl Rest {
    fn hist(&mut self, db: &std::path::Path) -> &mut rest::History { self.hist.get_or_insert_with(|| rest::History::load(&history_file(db))) }
}

/// One history for the launcher and the screensaver, beside the store: survives restarts and reboots.
pub fn history_file(db: &std::path::Path) -> std::path::PathBuf { db.with_file_name("rest-history.txt") }

/// Record art shown somewhere else (the screensaver), off the UI thread.
pub(crate) fn shown_elsewhere(me: &Rc<Inner>, url: &str) { record(me, url) }

fn record(me: &Rc<Inner>, url: &str) {
    let (st, db, url) = (me.pg.idle.rest.clone(), me.db.clone(), url.to_string());
    let save = move || st.lock().unwrap_or_else(|e| e.into_inner()).hist(&db).shown(&url);
    if me.sync { save() } else { std::thread::spawn(save); }
}

pub use ltv_core::rest::{has_known_source, rest_ok, site_found};

/// (an anime site is on, a video site is on), by data::site_sources' own test.
fn site_kinds(sites: &[crate::data::Item]) -> (bool, bool) {
    let on = |k: &str| sites.iter().any(|s| s.site_kind == k && s.site_search.starts_with("https://") && s.site_search.contains("{q}"));
    (on("anime"), on("video"))
}

/// Captions (upper case) of the titles that pass `rest_ok`.
fn playable(me: &Rc<Inner>) -> std::collections::HashSet<String> {
    let kinds = site_kinds(&me.sources.borrow().sites_on());
    let found = site_found(&me.db);
    let home = me.home.borrow();
    let ok = |s: &crate::data::Service| me.sources.borrow().service_on(s.id) && crate::data::playable_app(s.package) && me.installed(s.package);
    let names: std::collections::HashSet<String> = home.catalog.iter().chain(home.sections.iter().flatten().flat_map(|r| &r.items)).filter(|i| rest_ok(i, &ok, &found, kinds)).map(|i| i.title.to_uppercase()).collect();
    // what OK would play is one copy of the title (`find`): it must have a source of its own, also when it was watched before
    let mut copy: std::collections::HashMap<String, &crate::data::Item> = Default::default();
    for i in home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog).filter(|i| !i.site) {
        let c = i.title.to_uppercase();
        if !names.contains(&c) { continue; }
        let seen = |i: &crate::data::Item| i.pos > 0.0 || i.se.is_some();
        match copy.entry(c) {
            std::collections::hash_map::Entry::Vacant(e) => { e.insert(i); }
            std::collections::hash_map::Entry::Occupied(mut e) => if seen(i) && !seen(e.get()) { e.insert(i); },
        }
    }
    copy.into_iter().filter(|(_, i)| !me.sources_at(&ltv_core::title::for_episode(i, i.se), me.want(i).as_deref()).is_empty()).map(|x| x.0).collect()
}

/// "Sleeping" art (the clock and the screensaver): movies and anime mixed, by the same rules as the rows.
fn mixed(me: &Rc<Inner>) -> Vec<Art> {
    let ok = playable(me);
    let home = me.home.borrow();
    rest::pool(home.art[0].iter().chain(&home.art[2]).filter(|a| ok.contains(&a.1)).cloned())
}

/// The title behind a caption: a row's copy first (it carries where you left off), else the catalog's.
pub(crate) fn find(me: &Rc<Inner>, cap: &str) -> Option<crate::data::Item> {
    if cap.is_empty() { return None }
    let home = me.home.borrow();
    let same = |i: &&crate::data::Item| !i.site && i.title.to_uppercase() == cap;
    let rows: Vec<&crate::data::Item> = home.sections.iter().flatten().flat_map(|r| &r.items).filter(same).collect();
    rows.iter().find(|i| i.pos > 0.0 || i.se.is_some()).or(rows.first()).map(|i| (*i).clone())
        .or_else(|| home.catalog.iter().find(same).cloned())
}

/// OK / Play while resting: play the title on screen (as Play on its title page: resume, else the start). False when
/// nothing playable is shown; then the key only wakes, as any other.
pub(crate) fn play_shown(me: &Rc<Inner>) -> bool {
    let lvl = me.pg.idle.level.get();
    if lvl != 1 && lvl != 2 { return false }
    let cap = me.pg.idle.shown.borrow().1.clone();
    let Some(it) = find(me, &cap) else { return false };
    wake(me);
    if me.pg.page.get() != super::Page::None { super::back_to(me, super::Page::None); }
    super::title::play(me, &it, 0, it.se);
    true
}

/// The screensaver's OK (helper event "rest_play", tv.looney.system/.Dream): it brought us to the front, now play.
pub(crate) fn play_elsewhere(me: &Rc<Inner>, url: &str, cap: &str) {
    record(me, url);
    let Some(it) = find(me, cap) else { return };
    wake(me);
    if me.pg.page.get() != super::Page::None { super::back_to(me, super::Page::None); }
    super::title::play(me, &it, 0, it.se);
}

/// The UI went to rest: shuffle the selected section's art (every title of the catalog, several backdrops each), or
/// `sleep`: movies and anime mixed. No art = no shuffle (the peek stays as it was).
fn start_shuffle(me: &Rc<Inner>, sleep: bool) {
    let (items, focused, title) = {
        let found = me.found.lock().unwrap_or_else(|e| e.into_inner());
        let art = |i: &crate::data::Item| if i.backdrop.is_empty() { found.get(&i.title).cloned().unwrap_or_default() } else { i.backdrop.clone() };
        let home = me.home.borrow();
        let section = me.nav.borrow().section;
        // backdrops the backfill found since start, then the catalog's
        let live: Vec<Art> = home.sections[section].iter().flat_map(|r| &r.items).filter(|i| !i.site && i.backdrop.is_empty())
            .filter_map(|i| found.get(&i.title).map(|u| (u.clone(), i.title.to_uppercase()))).collect();
        let items: Vec<Art> = home.art[section].iter().cloned().chain(live).collect();
        let f = me.item().filter(|i| !i.site);
        (items, f.as_ref().map(|i| art(&**i)).unwrap_or_default(), f.map(|i| i.title.to_uppercase()).unwrap_or_default())
    };
    let pool = if sleep { mixed(me) } else { let ok = playable(me); rest::pool(items.into_iter().filter(|a| ok.contains(&a.1))) };
    let titles = |p: &[Art]| p.iter().map(|a| &a.1).collect::<std::collections::HashSet<_>>().len();
    eprintln!("rest: {} pool {} art, {} titles", if sleep { "sleeping" } else { "section" }, pool.len(), titles(&pool));
    if pool.is_empty() { return }
    let i = &me.pg.idle;
    // the focused title's art is on screen already: it goes in the front slot unchanged, captioned
    if me.app.get_has_backdrop() && pool.iter().any(|a| a.0 == focused) {
        let g = me.app.global::<IdlePg>();
        let img = if me.app.get_show_b() { me.app.get_backdrop_b() } else { me.app.get_backdrop_a() };
        if g.get_show_b() { g.set_art_b(img); g.set_cap_b(title.clone().into()) } else { g.set_art_a(img); g.set_cap_a(title.clone().into()) }
        *i.shown.borrow_mut() = (focused.clone(), title.clone());
        record(me, &focused);
    }
    {
        let mut st = i.rest.lock().unwrap_or_else(|e| e.into_inner());
        st.rng = rest::seed();
        st.pool = pool;
        // the screensaver gets the sleeping pool (movies + anime), least recently shown first ("url\tTITLE" lines,
        // it shows from the top)
        if let Some(send) = i.send.borrow().as_ref() {
            let all = if sleep { st.pool.clone() } else { mixed(me) };
            eprintln!("rest: screensaver pool {} art, {} titles", all.len(), titles(&all));
            let mut rng = st.rng;
            let order = { let h = st.hist(&me.db); h.order(&all, &mut rng) };
            let mut lines = String::new();
            for n in order { let (u, c) = &all[n]; if lines.len() + u.len() + c.len() + 2 > 19_000 { break } lines.push_str(&format!("{u}\t{c}\n")); }
            send(&lines, &title);
        }
    }
    preload(me);
    let w = Rc::downgrade(me);
    i.shuffle.start(slint::TimerMode::Repeated, SHUFFLE_EVERY, move || { if let Some(me) = w.upgrade() { flip(&me) } });
}

/// Decode the next art (rest.rs picks it: least recently shown, never what is on screen) at screen size, off the UI
/// thread, outside the poster cache; art that does not load is dropped from this session's pool. Nothing is shown
/// here: `flip` does that on the next beat.
fn preload(me: &Rc<Inner>) {
    let i = &me.pg.idle;
    let (st, next, gen, images, db, now) = (i.rest.clone(), i.next.clone(), i.gen.clone(), me.images.clone(), me.db.clone(), i.shown.borrow().0.clone());
    let g0 = gen.load(Ordering::Relaxed);
    me.images.hero(move || {
        for _ in 0..8 {
            if gen.load(Ordering::Relaxed) != g0 { return }
            let a = {
                let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                let mut rng = s.rng;
                s.hist(&db);
                let Rest { pool, hist, .. } = &*s;
                let a = hist.as_ref().and_then(|h| h.pick(pool, &now, &mut rng)).cloned();
                s.rng = rng;
                a
            };
            let Some(a) = a else { return };
            if let Some(b) = images.load_rest(&a.0) {
                if gen.load(Ordering::Relaxed) == g0 { *next.lock().unwrap_or_else(|e| e.into_inner()) = Some((a, b)); }
                return;
            }
            st.lock().unwrap_or_else(|e| e.into_inner()).pool.retain(|x| x.0 != a.0);
        }
    });
}

/// One beat: cross-fade to the decoded art (none ready = the current one stays another beat).
fn flip(me: &Rc<Inner>) {
    let i = &me.pg.idle;
    // nothing decoded (art kept failing to load): the current one stays, try again for the next beat
    let Some((art, buf)) = i.next.lock().unwrap_or_else(|e| e.into_inner()).take() else { preload(me); return };
    let g = me.app.global::<IdlePg>();
    let (img, cap) = (Image::from_rgba8(buf), art.1.as_str().into());
    if g.get_show_b() { g.set_art_a(img); g.set_cap_a(cap) } else { g.set_art_b(img); g.set_cap_b(cap) }
    g.set_show_b(!g.get_show_b());
    record(me, &art.0);
    *i.shown.borrow_mut() = art;
    let w = Rc::downgrade(me);
    i.faded.start(slint::TimerMode::SingleShot, FADED, move || {
        let Some(me) = w.upgrade() else { return };
        let g = me.app.global::<IdlePg>();
        if g.get_show_b() { g.set_art_a(Image::default()) } else { g.set_art_b(Image::default()) }
        preload(&me);
    });
}

/// Swap the shuffle to the sleeping pool; a decoded next image from the old pool is dropped for a new pick.
fn sleep_pool(me: &Rc<Inner>, p: Vec<Art>) {
    me.pg.idle.rest.lock().unwrap_or_else(|e| e.into_inner()).pool = p;
    if me.pg.idle.next.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() { preload(me) }
}

/// Awake (or asleep): the shuffle stops; its images go once the overlay has faded out.
fn stop_shuffle(me: &Rc<Inner>) {
    let i = &me.pg.idle;
    i.shuffle.stop();
    i.gen.fetch_add(1, Ordering::Relaxed);
    i.rest.lock().unwrap_or_else(|e| e.into_inner()).pool.clear();
    *i.next.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *i.shown.borrow_mut() = Art::default();
    let w = Rc::downgrade(me);
    i.faded.start(slint::TimerMode::SingleShot, Duration::from_secs(1), move || {
        let Some(me) = w.upgrade() else { return };
        let g = me.app.global::<IdlePg>();
        g.set_art_a(Image::default());
        g.set_art_b(Image::default());
    });
}

/// The launcher is the home app and runs for days, but the rows rotate daily (data::load_on: themes, order, "New this
/// season"): once the screen rests on a later day than the rows were built for, build them again off the UI thread.
fn build_fresh(me: &Rc<Inner>) {
    let i = &me.pg.idle;
    if me.home.borrow().built.is_none_or(|d| d >= chrono::Local::now().date_naive()) || i.building.swap(true, Ordering::Relaxed) { return }
    let (db, fresh, building) = (me.db.clone(), i.fresh.clone(), i.building.clone());
    let job = move || {
        if let Ok(h) = crate::data::load_rotated(&db) { *fresh.lock().unwrap_or_else(|e| e.into_inner()) = Some(h) }
        building.store(false, Ordering::Relaxed);
    };
    if me.sync { job() } else { std::thread::spawn(job); }
}

/// The launcher went to the background: build the next rows now (data::load_rotated: new titles in front on the rotating
/// rows), and warm the first posters of each section, so coming back shows them at once with no loading.
/// Another app is in front: its keys never reach us, so the idle clocks would run out under it and Back would land on the
/// peek or the sleep clock. They start again on the resume.
pub(crate) fn stop_clocks(me: &Rc<Inner>) { me.pg.idle.peek.stop(); me.pg.idle.ambient.stop(); }

/// SmartTube plays on a stick: the launcher held 350 MB behind it, swap was full and videos stuttered. It ends itself (the
/// place and the rows are saved: Back starts it again in about a second). Not for our own player: that one reports progress to us.
fn make_room(epoch: u32) {
    std::thread::sleep(std::time::Duration::from_secs(5));   // the snapshot is on disk; a quick Back keeps the launcher
    if crate::BG_EPOCH.load(Ordering::Relaxed) != epoch { return }
    eprintln!("launcher ends: its memory goes to SmartTube");
    #[cfg(target_os = "android")]
    unsafe { extern "C" { fn _exit(code: i32) -> !; } _exit(0) }
}

pub(crate) fn prepare_rows(me: &Rc<Inner>) {
    let i = &me.pg.idle;
    if i.building.swap(true, Ordering::Relaxed) { return }
    let (db, fresh, building, images) = (me.db.clone(), i.fresh.clone(), i.building.clone(), me.images.clone());
    let (looked, played) = (std::mem::take(&mut *me.looked.borrow_mut()), std::mem::take(&mut *me.played.borrow_mut()));
    let (quit, epoch) = (crate::TO_YT.swap(false, Ordering::Relaxed), crate::BG_EPOCH.load(Ordering::Relaxed));
    let small = !me.sync && crate::images::small_ram();
    let job = move || {
        images.drop_big();   // first: the posters warmed below stay
        if !looked.is_empty() || !played.is_empty() {
            let r = store::open(&db).and_then(|c| { c.busy_timeout(std::time::Duration::from_secs(5))?; ltv_core::recs::Stats::record(&c, &looked, &played, ltv_core::now()).map_err(Into::into) });
            if let Err(e) = r { eprintln!("what was looked at: {e}"); }
        }
        // a stick (1.3 GB): a second home beside the first is ~100 MB the player needs; the next start builds new rows
        if small {} else if let Ok(h) = crate::data::load_rotated(&db) {
            for sec in &h.sections { for it in sec.iter().take(6).flat_map(|r| r.items.iter().take(8)).filter(|i| !i.site && !i.poster.is_empty()) { images.load(&it.poster, 116, 174); } }
            *fresh.lock().unwrap_or_else(|e| e.into_inner()) = Some(h)
        }
        images.tidy();
        building.store(false, Ordering::Relaxed);
        crate::give_back();
        if small && quit { make_room(epoch) }
    };
    if me.sync { job() } else { std::thread::spawn(job); }
}

/// Back in front: the rows built in the background go in (focus kept).
pub(crate) fn take_rows(me: &Rc<Inner>) {
    // back from a show or a video: awake home rows, never the peek or the sleep clock (level 3, the player's sleep
    // timer going dark, stays)
    if matches!(me.pg.idle.level.get(), 1 | 2) { set_level(me, 0) }
    fresh_rows(me);
    touch(me);
}

/// On the wake: the new day's rows replace the old ones under the focus (My Sites and Downloads carried over, as
/// settings_changed and the download poll add them after the load).
fn fresh_rows(me: &Rc<Inner>) {
    let Some(mut h) = me.pg.idle.fresh.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let mut sites = me.sources.borrow().sites_on();
    crate::data::site_art(&mut sites, &me.db.with_file_name("sites-art"));
    crate::data::set_sites(&mut h, sites);
    me.hold_focus(|home| {
        for (n, rows) in home.sections.iter().enumerate() {
            if let Some(d) = rows.iter().find(|r| r.id == "downloads") {
                h.sections[n].push(d.clone());
                h.sections[n].sort_by_key(crate::data::rank);
            }
        }
        *home = h;
    });
    eprintln!("rows rebuilt (rotated)");
    if me.pg.page.get() != super::Page::None { me.pg.dirty.set(true) } else { me.rebuild() }
}

pub(crate) fn set_level(me: &Rc<Inner>, l: u8) {
    let was = me.pg.idle.level.get();
    me.pg.idle.level.set(l);
    ltv_core::ytgate::resting(l > 0);
    if l > 0 { build_fresh(me) } else if was > 0 { fresh_rows(me) }
    if l == 1 && was == 0 { start_shuffle(me, false) }
    // asleep (the clock): movies and anime mixed from here on; what is on screen stays until the next beat
    if l == 2 && was == 1 { let p = mixed(me); if !p.is_empty() { sleep_pool(me, p) } }
    if l == 2 && was == 0 { start_shuffle(me, true) }
    if (l == 0 || l == 3) && (was == 1 || was == 2) { stop_shuffle(me) }
    let g = me.app.global::<IdlePg>();
    if l == 2 { g.set_date(chrono::Local::now().format("%A, %B %-d").to_string().into()); }
    g.set_level(l as i32);
}

/// A key arrived: restart the idle clocks.
pub(crate) fn touch(me: &Rc<Inner>) {
    if me.sync { return; } // tests and screenshots never drift into idle
    let i = &me.pg.idle;
    let w = Rc::downgrade(me);
    i.peek.start(slint::TimerMode::SingleShot, PEEK, move || { if let Some(me) = w.upgrade() { peek(&me); } });
    let w = Rc::downgrade(me);
    i.ambient.start(slint::TimerMode::SingleShot, AMBIENT, move || { if let Some(me) = w.upgrade() { if me.pg.idle.level.get() < 2 { set_level(&me, 2) } } });
}

/// 30 s without a key: the UI steps aside for the art behind it, the wallpaper or else the focused title's backdrop.
/// With neither there is nothing to show, and a peek would be a black screen that looks like a hang: stay as we are.
pub(crate) fn peek(me: &Rc<Inner>) -> bool {
    let art = me.app.get_wallpaper().size().width > 0 || me.app.get_has_backdrop();
    // only the home rows step aside. A page is being read or watched (scores, the guide, a sign-in code for the phone,
    // a story, search results): fading it after 30 s and eating the next key would be in the way. The clock still comes.
    let home = me.pg.page.get() == super::Page::None && !matches!(me.nav.borrow().zone, crate::nav::Zone::Signin | crate::nav::Zone::Sources | crate::nav::Zone::Detail);
    if art && home && me.pg.idle.level.get() == 0 { set_level(me, 1); }
    me.pg.idle.level.get() == 1
}

/// True when the key only woke the screen.
pub(crate) fn wake(me: &Rc<Inner>) -> bool {
    let was = me.pg.idle.level.get();
    if was > 0 { set_level(me, 0); me.sync_pause(); }
    if was == 3 { me.pg.idle.sleep.set(0); }
    touch(me);
    was > 0
}

/// Next sleep timer choice (Off -> 30 -> 60 -> 90 -> Off), started at once. Returns the minutes (0 = off).
pub(crate) fn cycle_sleep(me: &Rc<Inner>) -> u32 {
    let i = (me.pg.idle.sleep.get() + 1) % SLEEP.len();
    me.pg.idle.sleep.set(i);
    let min = SLEEP[i];
    if min == 0 { me.pg.idle.timer.stop(); return 0; }
    let w = Rc::downgrade(me);
    me.pg.idle.timer.start(slint::TimerMode::SingleShot, Duration::from_secs(min as u64 * 60), move || {
        let Some(me) = w.upgrade() else { return };
        // the launcher back in front stops whatever app is playing; then the screen goes dark
        let _ = (me.launch)(OWN, "");
        set_level(&me, 3);
    });
    min
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Item, Link};

    #[test]
    fn rest_art_needs_a_real_offer_or_a_watch_history() {
        let nf = |_: &crate::data::Service| true;
        let none = |_: &crate::data::Service| false;
        let hercules = Item { title: "Hercules".into(), ..Default::default() };
        let search = Item { links: vec![Link { url: "https://www.netflix.com/search?q=x".into(), paid: false, en: None, search: true }], ..Default::default() };
        let offer = Item { links: vec![Link { url: "https://www.netflix.com/title/1".into(), paid: false, en: None, search: false }], ..Default::default() };
        let watching = Item { pos: 0.3, ..Default::default() };
        assert!(!has_known_source(&hercules, &nf) && !has_known_source(&search, &nf));
        assert!(has_known_source(&offer, &nf) && !has_known_source(&offer, &none));
        assert!(has_known_source(&watching, &none));
    }

    #[test]
    fn a_title_our_player_found_rests_while_a_site_of_its_kind_is_on() {
        let none = |_: &crate::data::Service| false;
        let found: std::collections::HashSet<String> = ["hyouka".to_string(), "jury duty".to_string()].into();
        let hyouka = Item { title: "Hyouka".into(), anime: true, ..Default::default() };
        let jury = Item { title: "Jury Duty".into(), ..Default::default() };
        let other = Item { title: "Hercules".into(), ..Default::default() };
        assert!(rest_ok(&hyouka, &none, &found, (true, false)) && !rest_ok(&hyouka, &none, &found, (false, true)));
        assert!(rest_ok(&jury, &none, &found, (false, true)) && !rest_ok(&other, &none, &found, (true, true)));
        assert!(!rest_ok(&Item { site: true, ..hyouka.clone() }, &none, &found, (true, true)), "My Sites tiles never rest");
    }
}

#[cfg(test)]
mod new_day {
    /// A launcher still running the next day builds its rows again while the screen rests, and swaps them in on the
    /// wake, focus kept; on the same day nothing is rebuilt.
    #[test]
    fn rows_are_rebuilt_once_a_new_day_rests() {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let tgz = format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap());
        let tmp = std::env::temp_dir().join(format!("ltv-newday-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir(&tmp).unwrap();
        assert!(std::process::Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
        migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
        let cfg = crate::Config { db: tmp.join("out.db"), cache: tmp.join("cache"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
        let ui = crate::Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
        let me = &ui.0;
        let today = chrono::Local::now().date_naive();
        // same day: resting builds nothing
        super::set_level(me, 2);
        assert!(me.pg.idle.fresh.lock().unwrap().is_none());
        super::set_level(me, 0);
        // the rows were built yesterday; rest, then wake
        ui.press(crate::nav::Key::Down);
        let focus = me.item().map(|i| i.title.clone());
        me.home.borrow_mut().built = today.pred_opt();
        me.home.borrow_mut().sections[1].clear();
        super::set_level(me, 2);
        assert!(me.pg.idle.fresh.lock().unwrap().is_some(), "built while resting");
        assert_eq!(me.home.borrow().built, today.pred_opt(), "not swapped under the resting screen");
        super::set_level(me, 0);
        assert!(me.pg.idle.fresh.lock().unwrap().is_none());
        assert_eq!(me.home.borrow().built, Some(today));
        assert!(!me.home.borrow().sections[1].is_empty(), "the new rows are in");
        assert_eq!(me.item().map(|i| i.title.clone()), focus, "focus stays on the same title");
        // Back out of a video that ran past the idle clocks: home comes back awake, not on the sleep clock
        ui.paused();
        super::set_level(me, 2);
        ui.resumed();
        assert_eq!(me.pg.idle.level.get(), 0, "awake after the resume");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod pool_size {
    /// `LTV_DB=<copy of the box db> cargo test -p launcher --lib pool_size -- --ignored --nocapture`: how many titles the
    /// resting pools hold with the has_known_source rule (every app counted as installed, as on the box).
    #[test]
    #[ignore]
    fn print_rest_pool_sizes() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let db = std::path::PathBuf::from(db);
        let sites = std::env::var("LTV_SITES").ok().and_then(|p| std::fs::read_to_string(p).ok());
        let src = crate::sources::Sources::open(&db, sites.as_deref());
        let home = crate::data::load(&db).unwrap();
        let ok = |s: &crate::data::Service| src.service_on(s.id) && crate::data::playable_app(s.package);
        let kinds = super::site_kinds(&src.sites_on());
        let found = super::site_found(&db);
        eprintln!("site kinds on {kinds:?}, found keys {}", found.len());
        let good: std::collections::HashSet<String> = home.catalog.iter().chain(home.sections.iter().flatten().flat_map(|r| &r.items))
            .filter(|i| super::rest_ok(i, &ok, &found, kinds)).map(|i| i.title.to_uppercase()).collect();
        for (n, art) in home.art.iter().enumerate() {
            let all: std::collections::HashSet<_> = art.iter().map(|a| &a.1).collect();
            let kept: std::collections::HashSet<_> = art.iter().filter(|a| good.contains(&a.1)).map(|a| &a.1).collect();
            eprintln!("section {n}: {} art / {} titles, kept {} art / {} titles", art.len(), all.len(), art.iter().filter(|a| good.contains(&a.1)).count(), kept.len());
        }
    }
}
